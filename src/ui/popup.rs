use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DT_CENTER, DT_LEFT, DT_RIGHT, FW_BOLD,
    FW_NORMAL, FW_SEMIBOLD, HDC, SRCCOPY, SetBkMode, TRANSPARENT,
};

use crate::config::{CustomModeConfig, PowerProfileConfig};
use crate::hardware::{ChargeLimit, HardwareCapabilities, MsiTelemetry, ThermalMode};
use crate::platform::battery::BatteryTelemetry;
use crate::platform::power::CpuBoostMode;
use crate::platform::sysinfo::{SystemInfo, format_memory_summary};
use crate::ui::charts::{
    HISTORY_LEN, TelemetryHistory, compute_rpm_y_max, draw_series, format_rpm_tick,
    map_u8_deque_to_points, map_u16_deque_to_points,
};
use crate::ui::gdi::{
    GdiObjGuard, MemDcGuard, SelectGuard, Theme, draw_line, draw_round_box, draw_text_fmt,
    fill_rect, make_font, rgb, scale_dip, theme_colors,
};

pub const WINDOW_WIDTH_DIP: i32 = 860;
pub const WINDOW_HEIGHT_DIP: i32 = 580;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightTab {
    Monitor,
    CustomModes,
    SystemInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    RelaunchAdmin,
    SetThermal(ThermalMode),
    ToggleCoolerBoost,
    SetChargeLimit(ChargeLimit),
    OpenRefreshDropdown,
    OpenBoostDropdown,
    ToggleAutoSwitch,
    ToggleMicMute,
    ToggleWebcam,
    ToggleAutostart,
    Exit,
    SelectTab(RightTab),
    SelectCustomSlot(usize),
    ApplyActiveCustom,
    OpenCustomThermalDropdown,
    ToggleCustomCoolerBoost,
    OpenCustomBoostDropdown,
    OpenCustomHzDropdown,
    OpenCustomChargeDropdown,
    AssignCustomToAc,
    AssignCustomToDc,
    ResetCustomSlot,
}

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub is_elevated: bool,
    pub caps: HardwareCapabilities,
    pub hw_error: Option<String>,
    pub running_msi_services: Vec<String>,
    pub ec_telemetry: Option<MsiTelemetry>,
    pub battery: Option<BatteryTelemetry>,
    pub cpu_boost: Option<CpuBoostMode>,
    pub current_hz: Option<u32>,
    pub supported_hz: Vec<u32>,
    pub mic_muted: Option<bool>,
    pub sys_info: SystemInfo,
    pub install_dir: Option<String>,
    pub auto_switch: bool,
    pub autostart_enabled: bool,
    pub status_note: Option<String>,
    pub active_tab: RightTab,
    pub custom_modes: [CustomModeConfig; 3],
    pub active_custom_idx: usize,
    pub custom_active: bool,
    pub ac_profile: PowerProfileConfig,
    pub dc_profile: PowerProfileConfig,
}

#[derive(Debug, Clone, Copy)]
pub struct HitRegion {
    pub rect: RECT,
    pub action: UiAction,
    pub enabled: bool,
}

pub struct PaintFonts {
    brand: GdiObjGuard,
    kpi: GdiObjGuard,
    section: GdiObjGuard,
    title: GdiObjGuard,
    body: GdiObjGuard,
    small: GdiObjGuard,
    axis: GdiObjGuard,
}

impl PaintFonts {
    pub fn new(dpi: u32) -> Self {
        let s = |d: i32| scale_dip(d, dpi);
        Self {
            brand: make_font(s(16), FW_BOLD.0 as i32),
            kpi: make_font(s(26), FW_BOLD.0 as i32),
            section: make_font(s(9), FW_BOLD.0 as i32),
            title: make_font(s(12), FW_SEMIBOLD.0 as i32),
            body: make_font(s(11), FW_NORMAL.0 as i32),
            small: make_font(s(10), FW_NORMAL.0 as i32),
            axis: make_font(s(9), FW_NORMAL.0 as i32),
        }
    }
}

struct PaintCtx<'a> {
    hdc: HDC,
    dpi: u32,
    theme: Theme,
    fonts: &'a PaintFonts,
    snap: &'a UiSnapshot,
    hover: Option<UiAction>,
}

impl PaintCtx<'_> {
    fn s(&self, dip: i32) -> i32 {
        scale_dip(dip, self.dpi)
    }

    #[inline(never)]
    fn text(
        &self,
        font: &GdiObjGuard,
        text: &str,
        rect: RECT,
        color: COLORREF,
        align: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        draw_text_fmt(self.hdc, font, text, rect, color, align);
    }
}

#[inline(never)]
fn draw_toggle_switch(
    hdc: HDC,
    rect: RECT,
    on: bool,
    on_color: COLORREF,
    theme: Theme,
    radius: i32,
    pad: i32,
) {
    let fill = if on { on_color } else { theme.track };
    draw_round_box(hdc, rect, radius, fill, fill);
    let knob_d = (rect.bottom - rect.top) - pad * 2;
    let knob_left = if on {
        rect.right - pad - knob_d
    } else {
        rect.left + pad
    };
    let knob = RECT {
        left: knob_left,
        top: rect.top + pad,
        right: knob_left + knob_d,
        bottom: rect.top + pad + knob_d,
    };
    draw_round_box(hdc, knob, knob_d, rgb(255, 255, 255), rgb(255, 255, 255));
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_dropdown_box(
    hdc: HDC,
    rect: RECT,
    label: &str,
    enabled: bool,
    hovered: bool,
    theme: Theme,
    font: &GdiObjGuard,
    s: &dyn Fn(i32) -> i32,
) {
    draw_round_box(
        hdc,
        rect,
        s(5),
        if hovered {
            theme.hover
        } else {
            theme.control_bg
        },
        if hovered {
            theme.accent
        } else {
            theme.border
        },
    );
    draw_text_fmt(
        hdc,
        font,
        label,
        RECT {
            left: rect.left + s(10),
            top: rect.top,
            right: rect.right - s(20),
            bottom: rect.bottom,
        },
        if enabled { theme.text } else { theme.muted },
        DT_LEFT,
    );
    draw_text_fmt(
        hdc,
        font,
        "▾",
        RECT {
            left: rect.right - s(20),
            top: rect.top,
            right: rect.right - s(4),
            bottom: rect.bottom,
        },
        theme.muted,
        DT_CENTER,
    );
}

fn format_boost_short(mode: Option<CpuBoostMode>) -> &'static str {
    match mode {
        Some(CpuBoostMode::Disabled) => "Disabled",
        Some(CpuBoostMode::Aggressive) => "Aggressive",
        Some(CpuBoostMode::EfficientAggressive) => "Efficient Aggr.",
        None => "Keep Current",
    }
}

#[inline(never)]
fn paint_sidebar(ctx: &PaintCtx<'_>, sidebar_w: i32, height: i32, hits: &mut Vec<HitRegion>) {
    let hdc = ctx.hdc;
    let theme = ctx.theme;
    let snap = ctx.snap;
    let hover = ctx.hover;
    let fonts = ctx.fonts;
    let s = |d: i32| ctx.s(d);

    let pad = s(18);
    let col_w = sidebar_w - pad * 2;
    let mut y = s(14);

    fill_rect(
        hdc,
        RECT {
            left: pad,
            top: y + s(2),
            right: pad + s(3),
            bottom: y + s(20),
        },
        theme.accent,
    );
    ctx.text(
        &fonts.brand,
        "MSI Center Lite",
        RECT {
            left: pad + s(10),
            top: y,
            right: sidebar_w - pad - s(56),
            bottom: y + s(22),
        },
        theme.text,
        DT_LEFT,
    );
    let badge_rect = RECT {
        left: sidebar_w - pad - s(54),
        top: y + s(2),
        right: sidebar_w - pad,
        bottom: y + s(20),
    };
    draw_round_box(
        hdc,
        badge_rect,
        s(4),
        if snap.is_elevated {
            theme.active_bg
        } else {
            theme.track
        },
        if snap.is_elevated {
            theme.accent
        } else {
            theme.border
        },
    );
    ctx.text(
        &fonts.section,
        if snap.is_elevated { "ADMIN" } else { "LIMITED" },
        badge_rect,
        if snap.is_elevated {
            theme.accent
        } else {
            theme.muted
        },
        DT_CENTER,
    );
    y += s(22);
    let ec_label = snap
        .ec_telemetry
        .as_ref()
        .map(|t| {
            let short = t.ec_version.chars().take(12).collect::<String>();
            format!("EC {short}")
        })
        .unwrap_or_else(|| "EC unavailable".to_string());
    ctx.text(
        &fonts.axis,
        &ec_label,
        RECT {
            left: pad + s(10),
            top: y,
            right: sidebar_w - pad,
            bottom: y + s(16),
        },
        theme.muted,
        DT_LEFT,
    );
    y += s(22);
    fill_rect(
        hdc,
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad,
            bottom: y + 1,
        },
        theme.border,
    );
    y += s(10);

    ctx.text(
        &fonts.section,
        "USER SCENARIO",
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad,
            bottom: y + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    y += s(16);

    let cur_mode = snap.ec_telemetry.as_ref().and_then(|t| t.thermal_mode);
    let active_custom = &snap.custom_modes[snap.active_custom_idx.min(2)];
    let custom_sub = if snap.custom_active {
        format!("{} · Active", active_custom.name)
    } else {
        format!("{} · Click to customize", active_custom.name)
    };
    let preset_inactive = !snap.custom_active && snap.active_tab != RightTab::CustomModes;

    let scenario_rows = [
        (
            UiAction::SetThermal(ThermalMode::Performance),
            "High Performance".to_string(),
            "Max speed & power".to_string(),
            preset_inactive && cur_mode == Some(ThermalMode::Performance),
            snap.caps.thermal_mode,
            false,
        ),
        (
            UiAction::SetThermal(ThermalMode::Balanced),
            "Balanced".to_string(),
            "Everyday work & study".to_string(),
            preset_inactive && cur_mode == Some(ThermalMode::Balanced),
            snap.caps.thermal_mode,
            false,
        ),
        (
            UiAction::SetThermal(ThermalMode::Silent),
            "Silent".to_string(),
            "Low noise & cool idle".to_string(),
            preset_inactive && cur_mode == Some(ThermalMode::Silent),
            snap.caps.thermal_mode,
            false,
        ),
        (
            UiAction::SetThermal(ThermalMode::SuperBattery),
            "Super Battery".to_string(),
            "Extended battery life".to_string(),
            preset_inactive && cur_mode == Some(ThermalMode::SuperBattery),
            snap.caps.thermal_mode,
            false,
        ),
        (
            UiAction::SelectTab(RightTab::CustomModes),
            "Custom Mode".to_string(),
            custom_sub,
            snap.custom_active || snap.active_tab == RightTab::CustomModes,
            true,
            true,
        ),
    ];

    for (action, title, sub, active, enabled, is_custom) in scenario_rows {
        let rect = RECT {
            left: pad - s(6),
            top: y,
            right: sidebar_w - pad + s(6),
            bottom: y + s(31),
        };
        let (active_bg, active_fg) = if is_custom {
            (theme.amber_fill, theme.amber)
        } else {
            (theme.active_bg, theme.accent)
        };
        if active {
            draw_round_box(hdc, rect, s(6), active_bg, active_bg);
            fill_rect(
                hdc,
                RECT {
                    left: rect.left,
                    top: rect.top + s(6),
                    right: rect.left + s(3),
                    bottom: rect.bottom - s(6),
                },
                active_fg,
            );
        } else if enabled && hover == Some(action) {
            draw_round_box(hdc, rect, s(6), theme.hover, theme.hover);
        }
        ctx.text(
            &fonts.title,
            &title,
            RECT {
                left: pad + s(8),
                top: y + s(1),
                right: sidebar_w - pad,
                bottom: y + s(17),
            },
            if !enabled {
                theme.muted
            } else if active {
                active_fg
            } else {
                theme.text
            },
            DT_LEFT,
        );
        ctx.text(
            &fonts.axis,
            &sub,
            RECT {
                left: pad + s(8),
                top: y + s(16),
                right: sidebar_w - pad,
                bottom: y + s(29),
            },
            theme.muted,
            DT_LEFT,
        );
        hits.push(HitRegion {
            rect,
            action,
            enabled,
        });
        y += s(33);
    }

    y += s(2);
    let cb_on = snap
        .ec_telemetry
        .as_ref()
        .and_then(|t| t.cooler_boost)
        .unwrap_or(false);
    let cb_rect = RECT {
        left: pad - s(6),
        top: y,
        right: sidebar_w - pad + s(6),
        bottom: y + s(29),
    };
    if cb_on {
        draw_round_box(hdc, cb_rect, s(6), theme.danger_fill, theme.danger_fill);
    } else if snap.caps.cooler_boost && hover == Some(UiAction::ToggleCoolerBoost) {
        draw_round_box(hdc, cb_rect, s(6), theme.hover, theme.hover);
    }
    ctx.text(
        &fonts.title,
        if cb_on {
            "Cooler Boost (MAX)"
        } else {
            "Cooler Boost"
        },
        RECT {
            left: pad + s(8),
            top: y,
            right: sidebar_w - pad - s(46),
            bottom: y + s(29),
        },
        if cb_on {
            theme.danger
        } else if snap.caps.cooler_boost {
            theme.text
        } else {
            theme.muted
        },
        DT_LEFT,
    );
    draw_toggle_switch(
        hdc,
        RECT {
            left: sidebar_w - pad - s(36),
            top: y + s(5),
            right: sidebar_w - pad + s(2),
            bottom: y + s(23),
        },
        cb_on,
        theme.danger,
        theme,
        s(9),
        s(3),
    );
    hits.push(HitRegion {
        rect: cb_rect,
        action: UiAction::ToggleCoolerBoost,
        enabled: snap.caps.cooler_boost,
    });
    y += s(38);

    fill_rect(
        hdc,
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad,
            bottom: y + 1,
        },
        theme.border,
    );
    y += s(10);

    ctx.text(
        &fonts.section,
        "BATTERY MASTER",
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad,
            bottom: y + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    y += s(16);
    let seg_h = s(30);
    let seg_w = col_w / 3;
    let cur_limit = snap.ec_telemetry.as_ref().and_then(|t| t.charge_limit);
    let seg_rect = RECT {
        left: pad,
        top: y,
        right: sidebar_w - pad,
        bottom: y + seg_h,
    };
    draw_round_box(hdc, seg_rect, s(6), theme.control_bg, theme.border);
    let limits = [
        (ChargeLimit::BestForBattery60, "60%"),
        (ChargeLimit::Balanced80, "80%"),
        (ChargeLimit::Full100, "100%"),
    ];
    for (idx, (limit, label)) in limits.into_iter().enumerate() {
        let left = pad + idx as i32 * seg_w;
        let right = if idx == 2 {
            sidebar_w - pad
        } else {
            left + seg_w
        };
        let r = RECT {
            left: left + 1,
            top: y + 1,
            right: right - 1,
            bottom: y + seg_h - 1,
        };
        let action = UiAction::SetChargeLimit(limit);
        let enabled = snap.caps.charge_limit;
        let active = cur_limit == Some(limit);
        if active {
            draw_round_box(hdc, r, s(5), theme.accent, theme.accent);
        } else if enabled && hover == Some(action) {
            draw_round_box(hdc, r, s(5), theme.hover, theme.hover);
        }
        if idx > 0 {
            fill_rect(
                hdc,
                RECT {
                    left,
                    top: y + s(6),
                    right: left + 1,
                    bottom: y + seg_h - s(6),
                },
                theme.border,
            );
        }
        ctx.text(
            &fonts.title,
            label,
            r,
            if !enabled {
                theme.muted
            } else if active {
                theme.accent_text
            } else {
                theme.text
            },
            DT_CENTER,
        );
        hits.push(HitRegion {
            rect: r,
            action,
            enabled,
        });
    }
    y += seg_h + s(3);
    let limit_desc = match cur_limit {
        Some(ChargeLimit::BestForBattery60) => "Best for Battery · stops at 60%",
        Some(ChargeLimit::Balanced80) => "Balanced · stops at 80%",
        Some(ChargeLimit::Full100) => "Best for Mobility · charges to 100%",
        None => "Select max charge threshold",
    };
    ctx.text(
        &fonts.axis,
        limit_desc,
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad,
            bottom: y + s(15),
        },
        theme.muted,
        DT_LEFT,
    );
    y += s(22);

    fill_rect(
        hdc,
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad,
            bottom: y + 1,
        },
        theme.border,
    );
    y += s(10);

    ctx.text(
        &fonts.section,
        "SYSTEM & DISPLAY",
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad,
            bottom: y + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    y += s(16);
    let dd_w = s(112);

    ctx.text(
        &fonts.body,
        "Refresh Rate",
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad - dd_w - s(6),
            bottom: y + s(28),
        },
        theme.text,
        DT_LEFT,
    );
    let hz_dd = RECT {
        left: sidebar_w - pad - dd_w,
        top: y + s(2),
        right: sidebar_w - pad,
        bottom: y + s(26),
    };
    let hz_enabled = !snap.supported_hz.is_empty();
    let hz_label = snap
        .current_hz
        .map_or_else(|| "n/a".to_string(), |h| format!("{h} Hz"));
    draw_dropdown_box(
        hdc,
        hz_dd,
        &hz_label,
        hz_enabled,
        hz_enabled && hover == Some(UiAction::OpenRefreshDropdown),
        theme,
        &fonts.small,
        &s,
    );
    hits.push(HitRegion {
        rect: hz_dd,
        action: UiAction::OpenRefreshDropdown,
        enabled: hz_enabled,
    });
    y += s(30);

    ctx.text(
        &fonts.body,
        "CPU Boost",
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad - dd_w - s(6),
            bottom: y + s(28),
        },
        theme.text,
        DT_LEFT,
    );
    let boost_dd = RECT {
        left: sidebar_w - pad - dd_w,
        top: y + s(2),
        right: sidebar_w - pad,
        bottom: y + s(26),
    };
    let boost_enabled = snap.cpu_boost.is_some();
    let boost_label = match snap.cpu_boost {
        Some(CpuBoostMode::Disabled) => "Disabled",
        Some(CpuBoostMode::Aggressive) => "Aggressive",
        Some(CpuBoostMode::EfficientAggressive) => "Efficient",
        None => "n/a",
    };
    draw_dropdown_box(
        hdc,
        boost_dd,
        boost_label,
        boost_enabled,
        boost_enabled && hover == Some(UiAction::OpenBoostDropdown),
        theme,
        &fonts.small,
        &s,
    );
    hits.push(HitRegion {
        rect: boost_dd,
        action: UiAction::OpenBoostDropdown,
        enabled: boost_enabled,
    });
    y += s(30);

    let auto_rect = RECT {
        left: pad - s(6),
        top: y,
        right: sidebar_w - pad + s(6),
        bottom: y + s(28),
    };
    if hover == Some(UiAction::ToggleAutoSwitch) {
        draw_round_box(hdc, auto_rect, s(6), theme.hover, theme.hover);
    }
    ctx.text(
        &fonts.body,
        "Auto AC / Battery",
        RECT {
            left: pad,
            top: y,
            right: sidebar_w - pad - s(46),
            bottom: y + s(28),
        },
        theme.text,
        DT_LEFT,
    );
    draw_toggle_switch(
        hdc,
        RECT {
            left: sidebar_w - pad - s(36),
            top: y + s(5),
            right: sidebar_w - pad + s(2),
            bottom: y + s(23),
        },
        snap.auto_switch,
        theme.accent,
        theme,
        s(9),
        s(3),
    );
    hits.push(HitRegion {
        rect: auto_rect,
        action: UiAction::ToggleAutoSwitch,
        enabled: true,
    });
    y += s(34);

    // Side-by-side hardware privacy toggles: Mic (Core Audio) & Webcam (EC 0x2E lock)
    let gap = s(6);
    let pill_w = (col_w - gap) / 2;
    let pill_h = s(28);
    let mic_enabled = snap.mic_muted.is_some();
    let mic_muted = snap.mic_muted.unwrap_or(false);
    let cam_enabled = snap.caps.webcam && snap.ec_telemetry.as_ref().and_then(|t| t.webcam_enabled).is_some();
    let cam_off = snap
        .ec_telemetry
        .as_ref()
        .and_then(|t| t.webcam_enabled)
        .is_some_and(|on| !on);

    let privacy_pills = [
        (
            RECT {
                left: pad,
                top: y,
                right: pad + pill_w,
                bottom: y + pill_h,
            },
            UiAction::ToggleMicMute,
            mic_enabled,
            mic_muted,
            match snap.mic_muted {
                Some(true) => "Mic: Muted",
                Some(false) => "Mic: On",
                None => "Mic: n/a",
            },
        ),
        (
            RECT {
                left: pad + pill_w + gap,
                top: y,
                right: sidebar_w - pad,
                bottom: y + pill_h,
            },
            UiAction::ToggleWebcam,
            cam_enabled,
            cam_off,
            if !cam_enabled {
                "Cam: n/a"
            } else if cam_off {
                "Cam: Locked"
            } else {
                "Cam: On"
            },
        ),
    ];
    for (r, act, enabled, locked, label) in privacy_pills {
        let is_hover = enabled && hover == Some(act);
        let (fill, stroke, fg) = if !enabled {
            (theme.control_bg, theme.border, theme.muted)
        } else if locked {
            (theme.danger_fill, theme.danger, theme.danger)
        } else if is_hover {
            (theme.hover, theme.accent, theme.text)
        } else {
            (theme.control_bg, theme.border, theme.text)
        };
        draw_round_box(hdc, r, s(5), fill, stroke);
        ctx.text(&fonts.axis, label, r, fg, DT_CENTER);
        hits.push(HitRegion {
            rect: r,
            action: act,
            enabled,
        });
    }

    let foot_y = height - s(44);
    fill_rect(
        hdc,
        RECT {
            left: pad,
            top: foot_y,
            right: sidebar_w - pad,
            bottom: foot_y + 1,
        },
        theme.border,
    );
    let as_rect = RECT {
        left: pad,
        top: foot_y + s(9),
        right: sidebar_w - pad - s(64),
        bottom: foot_y + s(35),
    };
    let as_active = snap.autostart_enabled;
    draw_round_box(
        hdc,
        as_rect,
        s(5),
        if as_active {
            theme.active_bg
        } else if hover == Some(UiAction::ToggleAutostart) {
            theme.hover
        } else {
            theme.control_bg
        },
        if as_active {
            theme.accent
        } else {
            theme.border
        },
    );
    ctx.text(
        &fonts.axis,
        if as_active {
            "✓ Start with Windows"
        } else {
            "Start with Windows"
        },
        as_rect,
        if as_active { theme.accent } else { theme.text },
        DT_CENTER,
    );
    hits.push(HitRegion {
        rect: as_rect,
        action: UiAction::ToggleAutostart,
        enabled: true,
    });

    let exit_rect = RECT {
        left: sidebar_w - pad - s(56),
        top: foot_y + s(9),
        right: sidebar_w - pad,
        bottom: foot_y + s(35),
    };
    let exit_hover = hover == Some(UiAction::Exit);
    draw_round_box(
        hdc,
        exit_rect,
        s(5),
        if exit_hover {
            theme.danger
        } else {
            theme.control_bg
        },
        if exit_hover {
            theme.danger
        } else {
            theme.border
        },
    );
    ctx.text(
        &fonts.axis,
        "Exit",
        exit_rect,
        if exit_hover {
            rgb(255, 255, 255)
        } else {
            theme.text
        },
        DT_CENTER,
    );
    hits.push(HitRegion {
        rect: exit_rect,
        action: UiAction::Exit,
        enabled: true,
    });
}

#[inline(never)]
fn paint_right_header(ctx: &PaintCtx<'_>, rx: i32, rw: i32, hits: &mut Vec<HitRegion>) -> i32 {
    let hdc = ctx.hdc;
    let theme = ctx.theme;
    let snap = ctx.snap;
    let hover = ctx.hover;
    let fonts = ctx.fonts;
    let s = |d: i32| ctx.s(d);

    let mut ry = s(12);
    let header_h = s(32);
    match snap.active_tab {
        RightTab::Monitor => {
            ctx.text(
                &fonts.title,
                "System Monitor",
                RECT {
                    left: rx,
                    top: ry,
                    right: rx + rw - s(130),
                    bottom: ry + header_h,
                },
                theme.text,
                DT_LEFT,
            );
            let action = UiAction::SelectTab(RightTab::SystemInfo);
            let info_rect = RECT {
                left: rx + rw - s(112),
                top: ry + s(3),
                right: rx + rw,
                bottom: ry + header_h - s(3),
            };
            let is_hover = hover == Some(action);
            draw_round_box(
                hdc,
                info_rect,
                s(5),
                if is_hover {
                    theme.hover
                } else {
                    theme.control_bg
                },
                if is_hover {
                    theme.accent
                } else {
                    theme.border
                },
            );
            ctx.text(
                &fonts.small,
                "System Info",
                info_rect,
                if is_hover { theme.accent } else { theme.text },
                DT_CENTER,
            );
            hits.push(HitRegion {
                rect: info_rect,
                action,
                enabled: true,
            });
        }
        RightTab::CustomModes | RightTab::SystemInfo => {
            let title = if snap.active_tab == RightTab::CustomModes {
                "Custom Modes"
            } else {
                "System Information"
            };
            ctx.text(
                &fonts.title,
                title,
                RECT {
                    left: rx,
                    top: ry,
                    right: rx + rw - s(160),
                    bottom: ry + header_h,
                },
                theme.text,
                DT_LEFT,
            );
            let action = UiAction::SelectTab(RightTab::Monitor);
            let back_rect = RECT {
                left: rx + rw - s(144),
                top: ry + s(3),
                right: rx + rw,
                bottom: ry + header_h - s(3),
            };
            let is_hover = hover == Some(action);
            draw_round_box(
                hdc,
                back_rect,
                s(5),
                if is_hover {
                    theme.hover
                } else {
                    theme.control_bg
                },
                if is_hover {
                    theme.accent
                } else {
                    theme.border
                },
            );
            ctx.text(
                &fonts.small,
                "← Back to Monitor",
                back_rect,
                if is_hover { theme.accent } else { theme.text },
                DT_CENTER,
            );
            hits.push(HitRegion {
                rect: back_rect,
                action,
                enabled: true,
            });
        }
    }
    ry += header_h;
    fill_rect(
        hdc,
        RECT {
            left: rx,
            top: ry,
            right: rx + rw,
            bottom: ry + 1,
        },
        theme.border,
    );
    ry += s(14);

    if !snap.is_elevated {
        let banner = RECT {
            left: rx,
            top: ry,
            right: rx + rw,
            bottom: ry + s(26),
        };
        draw_round_box(hdc, banner, s(6), theme.active_bg, theme.accent);
        ctx.text(
            &fonts.small,
            "Running without Administrator privileges — click here to unlock EC control",
            banner,
            theme.accent,
            DT_CENTER,
        );
        hits.push(HitRegion {
            rect: banner,
            action: UiAction::RelaunchAdmin,
            enabled: true,
        });
        ry += s(34);
    } else if !snap.running_msi_services.is_empty() {
        let banner = RECT {
            left: rx,
            top: ry,
            right: rx + rw,
            bottom: ry + s(24),
        };
        draw_round_box(hdc, banner, s(6), theme.warn_bg, theme.warn_bg);
        ctx.text(
            &fonts.small,
            &format!(
                "Warning: {} MSI service(s) running — stop them to avoid EC conflicts",
                snap.running_msi_services.len()
            ),
            banner,
            theme.warn_text,
            DT_CENTER,
        );
        ry += s(32);
    } else if let Some(err) = &snap.hw_error {
        let banner = RECT {
            left: rx,
            top: ry,
            right: rx + rw,
            bottom: ry + s(24),
        };
        draw_round_box(hdc, banner, s(6), theme.warn_bg, theme.warn_bg);
        ctx.text(
            &fonts.small,
            &format!("Hardware unavailable: {err}"),
            banner,
            theme.warn_text,
            DT_CENTER,
        );
        ry += s(32);
    }

    ry
}

#[inline(never)]
fn paint_monitor_tab(
    ctx: &PaintCtx<'_>,
    history: &TelemetryHistory,
    rx: i32,
    mut ry: i32,
    rw: i32,
    bot_y: i32,
) {
    let hdc = ctx.hdc;
    let theme = ctx.theme;
    let snap = ctx.snap;
    let fonts = ctx.fonts;
    let s = |d: i32| ctx.s(d);
    let cb_on = snap
        .ec_telemetry
        .as_ref()
        .and_then(|t| t.cooler_boost)
        .unwrap_or(false);
    let ec_missing_label = if snap.is_elevated && snap.hw_error.is_some() {
        "Unsupported"
    } else {
        "EC locked"
    };

    let kpi_h = s(68);
    let kpi_w = rw / 3;
    let cpu_temp = snap.ec_telemetry.as_ref().and_then(|t| t.cpu_temp_c);
    let cpu_col = match cpu_temp {
        Some(c) if c >= 82 => theme.danger,
        Some(c) if c >= 65 => theme.amber,
        Some(_) => theme.green,
        None => theme.muted,
    };
    let cpu_fill = match cpu_temp {
        Some(c) if c >= 82 => theme.danger_fill,
        Some(c) if c >= 65 => theme.amber_fill,
        _ => theme.green_fill,
    };
    let cpu_state = match cpu_temp {
        Some(c) if c >= 82 => "High load",
        Some(c) if c >= 65 => "Warm",
        Some(_) => "Normal",
        None => ec_missing_label,
    };

    ctx.text(
        &fonts.section,
        "CPU TEMPERATURE",
        RECT {
            left: rx,
            top: ry,
            right: rx + kpi_w - s(8),
            bottom: ry + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    let val = cpu_temp.map_or_else(|| "--".to_string(), |c| format!("{c}°C"));
    ctx.text(
        &fonts.kpi,
        &val,
        RECT {
            left: rx,
            top: ry + s(15),
            right: rx + kpi_w - s(8),
            bottom: ry + s(46),
        },
        cpu_col,
        DT_LEFT,
    );
    ctx.text(
        &fonts.small,
        cpu_state,
        RECT {
            left: rx,
            top: ry + s(48),
            right: rx + kpi_w - s(8),
            bottom: ry + s(64),
        },
        theme.muted,
        DT_LEFT,
    );

    let d1 = rx + kpi_w;
    fill_rect(
        hdc,
        RECT {
            left: d1,
            top: ry + s(6),
            right: d1 + 1,
            bottom: ry + kpi_h - s(6),
        },
        theme.border,
    );

    let k2 = d1 + s(18);
    ctx.text(
        &fonts.section,
        "FAN SPEED",
        RECT {
            left: k2,
            top: ry,
            right: d1 + kpi_w - s(8),
            bottom: ry + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    let fan_main = match snap.ec_telemetry.as_ref() {
        Some(t) => format!("{}", t.fan_rpms.first().copied().unwrap_or(0)),
        None => "--".to_string(),
    };
    let fan_sub = match snap.ec_telemetry.as_ref() {
        Some(t) if t.fan_rpms.len() > 1 => format!("RPM · Fan 2: {}", t.fan_rpms[1]),
        Some(t) if t.fan_rpms.is_empty() => "RPM · Idle (0)".to_string(),
        Some(_) if cb_on => "RPM · Cooler Boost".to_string(),
        Some(_) => "RPM · Auto".to_string(),
        None => ec_missing_label.to_string(),
    };
    ctx.text(
        &fonts.kpi,
        &fan_main,
        RECT {
            left: k2,
            top: ry + s(15),
            right: d1 + kpi_w - s(8),
            bottom: ry + s(46),
        },
        if cb_on { theme.danger } else { theme.text },
        DT_LEFT,
    );
    ctx.text(
        &fonts.small,
        &fan_sub,
        RECT {
            left: k2,
            top: ry + s(48),
            right: d1 + kpi_w - s(8),
            bottom: ry + s(64),
        },
        if cb_on { theme.danger } else { theme.muted },
        DT_LEFT,
    );

    let d2 = rx + kpi_w * 2;
    fill_rect(
        hdc,
        RECT {
            left: d2,
            top: ry + s(6),
            right: d2 + 1,
            bottom: ry + kpi_h - s(6),
        },
        theme.border,
    );

    let k3 = d2 + s(18);
    let label = match &snap.battery {
        Some(b) if b.on_ac && b.charging => "BATTERY · CHARGING",
        Some(b) if b.on_ac => "BATTERY · AC",
        Some(_) => "BATTERY · DC",
        None => "BATTERY",
    };
    ctx.text(
        &fonts.section,
        label,
        RECT {
            left: k3,
            top: ry,
            right: rx + rw,
            bottom: ry + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    let (bat_main, bat_sub) = match &snap.battery {
        Some(b) => {
            let main = format!("{}%", b.percent);
            let w_str = b
                .rate_watts
                .map(|w| format!("{w:+.1} W"))
                .unwrap_or_default();
            let wear_str = b
                .wear_percent
                .map(|p| format!("Wear {p:.0}%"))
                .unwrap_or_default();
            let sub = [w_str, wear_str]
                .into_iter()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            (main, if sub.is_empty() { "OK".to_string() } else { sub })
        }
        None => ("n/a".to_string(), "No battery".to_string()),
    };
    ctx.text(
        &fonts.kpi,
        &bat_main,
        RECT {
            left: k3,
            top: ry + s(15),
            right: rx + rw,
            bottom: ry + s(46),
        },
        theme.accent,
        DT_LEFT,
    );
    ctx.text(
        &fonts.small,
        &bat_sub,
        RECT {
            left: k3,
            top: ry + s(48),
            right: rx + rw,
            bottom: ry + s(64),
        },
        theme.muted,
        DT_LEFT,
    );

    ry += kpi_h + s(8);
    fill_rect(
        hdc,
        RECT {
            left: rx,
            top: ry,
            right: rx + rw,
            bottom: ry + 1,
        },
        theme.border,
    );
    ry += s(14);

    let chart_gap = s(18);
    let avail_charts = (bot_y - ry - chart_gap - s(8)).max(s(200));
    let chart_h = avail_charts / 2;
    let axis_w = s(38);

    // Chart 1: CPU Temperature
    let peak_temp = history.cpu_temps.iter().copied().max();
    ctx.text(
        &fonts.title,
        "CPU Temperature",
        RECT {
            left: rx,
            top: ry,
            right: rx + s(180),
            bottom: ry + s(18),
        },
        theme.text,
        DT_LEFT,
    );
    let meta = match (cpu_temp, peak_temp) {
        (Some(now), Some(pk)) => format!("Now {now}°C  ·  Peak {pk}°C  ·  60s"),
        _ => "Waiting for EC telemetry".to_string(),
    };
    ctx.text(
        &fonts.axis,
        &meta,
        RECT {
            left: rx + s(180),
            top: ry,
            right: rx + rw,
            bottom: ry + s(18),
        },
        theme.muted,
        DT_RIGHT,
    );
    let plot1 = RECT {
        left: rx + axis_w,
        top: ry + s(24),
        right: rx + rw,
        bottom: ry + chart_h - s(4),
    };
    for &tick in &[25u8, 50, 75, 100] {
        let ratio = (f32::from(tick) - 25.0) / 75.0;
        let gy = plot1.bottom - (((plot1.bottom - plot1.top) as f32) * ratio).round() as i32;
        draw_line(
            hdc,
            plot1.left,
            gy,
            plot1.right,
            gy,
            if tick == 25 { theme.border } else { theme.grid },
            tick != 25,
        );
        ctx.text(
            &fonts.axis,
            &format!("{tick}°"),
            RECT {
                left: rx,
                top: gy - s(7),
                right: plot1.left - s(6),
                bottom: gy + s(7),
            },
            theme.muted,
            DT_RIGHT,
        );
    }
    draw_line(
        hdc,
        plot1.left,
        plot1.top,
        plot1.left,
        plot1.bottom,
        theme.border,
        false,
    );
    let temp_pts = map_u8_deque_to_points(&history.cpu_temps, HISTORY_LEN, 25.0, 100.0, plot1);
    draw_series(hdc, plot1, &temp_pts, cpu_col, Some(cpu_fill), 2, s(3));

    ry += chart_h + chart_gap;

    // Chart 2: Fan Speed
    let has_fan2 = history.fan2_rpms.iter().any(|&v| v > 0);
    let rpm_max = compute_rpm_y_max(&history.fan1_rpms, &history.fan2_rpms);
    ctx.text(
        &fonts.title,
        "Fan Speed",
        RECT {
            left: rx,
            top: ry,
            right: rx + s(160),
            bottom: ry + s(18),
        },
        theme.text,
        DT_LEFT,
    );
    let meta = match (history.fan1_rpms.back(), history.fan2_rpms.back()) {
        (Some(&r1), Some(&r2)) if has_fan2 => {
            format!("Fan 1: {r1}  ·  Fan 2: {r2} RPM  ·  60s")
        }
        (Some(&r1), _) => format!("Fan 1: {r1} RPM  ·  60s"),
        _ => "Waiting for EC telemetry".to_string(),
    };
    ctx.text(
        &fonts.axis,
        &meta,
        RECT {
            left: rx + s(160),
            top: ry,
            right: rx + rw,
            bottom: ry + s(18),
        },
        theme.muted,
        DT_RIGHT,
    );
    let plot2 = RECT {
        left: rx + axis_w,
        top: ry + s(24),
        right: rx + rw,
        bottom: ry + chart_h - s(4),
    };
    for step in 0..=4u32 {
        let val = (rpm_max * step) / 4;
        let ratio = step as f32 / 4.0;
        let gy = plot2.bottom - (((plot2.bottom - plot2.top) as f32) * ratio).round() as i32;
        draw_line(
            hdc,
            plot2.left,
            gy,
            plot2.right,
            gy,
            if step == 0 { theme.border } else { theme.grid },
            step != 0,
        );
        ctx.text(
            &fonts.axis,
            &format_rpm_tick(val),
            RECT {
                left: rx,
                top: gy - s(7),
                right: plot2.left - s(6),
                bottom: gy + s(7),
            },
            theme.muted,
            DT_RIGHT,
        );
    }
    draw_line(
        hdc,
        plot2.left,
        plot2.top,
        plot2.left,
        plot2.bottom,
        theme.border,
        false,
    );
    let f1_pts = map_u16_deque_to_points(&history.fan1_rpms, HISTORY_LEN, 0.0, rpm_max as f32, plot2);
    let f1_col = if cb_on { theme.danger } else { theme.accent };
    let f1_fill = if cb_on {
        theme.danger_fill
    } else {
        theme.accent_fill
    };
    draw_series(hdc, plot2, &f1_pts, f1_col, Some(f1_fill), 2, s(3));
    if has_fan2 {
        let f2_pts =
            map_u16_deque_to_points(&history.fan2_rpms, HISTORY_LEN, 0.0, rpm_max as f32, plot2);
        draw_series(hdc, plot2, &f2_pts, theme.green, None, 2, s(3));
    }
}

#[inline(never)]
fn paint_custom_modes_tab(
    ctx: &PaintCtx<'_>,
    rx: i32,
    mut ry: i32,
    rw: i32,
    hits: &mut Vec<HitRegion>,
) {
    let hdc = ctx.hdc;
    let theme = ctx.theme;
    let snap = ctx.snap;
    let hover = ctx.hover;
    let fonts = ctx.fonts;
    let s = |d: i32| ctx.s(d);

    let slot_h = s(34);
    let slot_w = rw / 3;
    let bar_rect = RECT {
        left: rx,
        top: ry,
        right: rx + rw,
        bottom: ry + slot_h,
    };
    draw_round_box(hdc, bar_rect, s(6), theme.control_bg, theme.border);
    for idx in 0..3usize {
        let left = rx + idx as i32 * slot_w;
        let right = if idx == 2 { rx + rw } else { left + slot_w };
        let r = RECT {
            left: left + 1,
            top: ry + 1,
            right: right - 1,
            bottom: ry + slot_h - 1,
        };
        let action = UiAction::SelectCustomSlot(idx);
        let active = snap.active_custom_idx == idx;
        if active {
            draw_round_box(hdc, r, s(5), theme.amber_fill, theme.amber);
        } else if hover == Some(action) {
            draw_round_box(hdc, r, s(5), theme.hover, theme.hover);
        }
        if idx > 0 {
            fill_rect(
                hdc,
                RECT {
                    left,
                    top: ry + s(7),
                    right: left + 1,
                    bottom: ry + slot_h - s(7),
                },
                theme.border,
            );
        }
        ctx.text(
            &fonts.title,
            &snap.custom_modes[idx].name,
            r,
            if active { theme.amber } else { theme.text },
            DT_CENTER,
        );
        hits.push(HitRegion {
            rect: r,
            action,
            enabled: true,
        });
    }
    ry += slot_h + s(12);

    let slot = &snap.custom_modes[snap.active_custom_idx.min(2)];
    let row_h = s(46);
    let ctrl_w = s(172);

    let draw_setting_row =
        |top: i32, title: &str, subtitle: &str, draw_ctrl: &mut dyn FnMut(RECT)| {
            ctx.text(
                &fonts.title,
                title,
                RECT {
                    left: rx,
                    top: top + s(5),
                    right: rx + rw - ctrl_w - s(16),
                    bottom: top + s(24),
                },
                theme.text,
                DT_LEFT,
            );
            ctx.text(
                &fonts.axis,
                subtitle,
                RECT {
                    left: rx,
                    top: top + s(23),
                    right: rx + rw - ctrl_w - s(16),
                    bottom: top + s(40),
                },
                theme.muted,
                DT_LEFT,
            );
            draw_ctrl(RECT {
                left: rx + rw - ctrl_w,
                top: top + s(9),
                right: rx + rw,
                bottom: top + s(37),
            });
            fill_rect(
                hdc,
                RECT {
                    left: rx,
                    top: top + row_h - 1,
                    right: rx + rw,
                    bottom: top + row_h,
                },
                theme.border,
            );
        };

    let t_label = slot.thermal_mode.to_string();
    draw_setting_row(
        ry,
        "EC Thermal Base",
        "Firmware power & fan curve profile",
        &mut |r| {
            let act = UiAction::OpenCustomThermalDropdown;
            draw_dropdown_box(
                hdc,
                r,
                &t_label,
                snap.caps.thermal_mode,
                snap.caps.thermal_mode && hover == Some(act),
                theme,
                &fonts.small,
                &s,
            );
            hits.push(HitRegion {
                rect: r,
                action: act,
                enabled: snap.caps.thermal_mode,
            });
        },
    );
    ry += row_h;

    draw_setting_row(
        ry,
        "Cooler Boost (Max Fan)",
        "Force fans to maximum speed in this mode",
        &mut |r| {
            let sw = RECT {
                left: r.right - s(40),
                top: r.top + s(5),
                right: r.right,
                bottom: r.bottom - s(5),
            };
            draw_toggle_switch(hdc, sw, slot.cooler_boost, theme.danger, theme, s(9), s(3));
            ctx.text(
                &fonts.small,
                if slot.cooler_boost { "MAX ON" } else { "OFF" },
                RECT {
                    left: r.left,
                    top: r.top,
                    right: sw.left - s(10),
                    bottom: r.bottom,
                },
                if slot.cooler_boost {
                    theme.danger
                } else {
                    theme.muted
                },
                DT_RIGHT,
            );
            hits.push(HitRegion {
                rect: r,
                action: UiAction::ToggleCustomCoolerBoost,
                enabled: snap.caps.cooler_boost,
            });
        },
    );
    ry += row_h;

    let b_label = format_boost_short(slot.cpu_boost);
    draw_setting_row(
        ry,
        "CPU Turbo Boost",
        "Controls Windows PERFBOOSTMODE policy",
        &mut |r| {
            let act = UiAction::OpenCustomBoostDropdown;
            draw_dropdown_box(
                hdc,
                r,
                b_label,
                true,
                hover == Some(act),
                theme,
                &fonts.small,
                &s,
            );
            hits.push(HitRegion {
                rect: r,
                action: act,
                enabled: true,
            });
        },
    );
    ry += row_h;

    let hz_label = slot
        .refresh_hz
        .map_or_else(|| "Keep Current".to_string(), |h| format!("{h} Hz"));
    draw_setting_row(
        ry,
        "Display Refresh Rate",
        "Switches screen Hz safely via CDS_TEST",
        &mut |r| {
            let act = UiAction::OpenCustomHzDropdown;
            let enabled = !snap.supported_hz.is_empty();
            draw_dropdown_box(
                hdc,
                r,
                &hz_label,
                enabled,
                enabled && hover == Some(act),
                theme,
                &fonts.small,
                &s,
            );
            hits.push(HitRegion {
                rect: r,
                action: act,
                enabled,
            });
        },
    );
    ry += row_h;

    let cl_label = slot
        .charge_limit
        .map_or_else(|| "Keep Current".to_string(), |l| format!("Limit {l}"));
    draw_setting_row(
        ry,
        "Battery Charge Limit",
        "Caps maximum battery charge percentage",
        &mut |r| {
            let act = UiAction::OpenCustomChargeDropdown;
            draw_dropdown_box(
                hdc,
                r,
                &cl_label,
                snap.caps.charge_limit,
                snap.caps.charge_limit && hover == Some(act),
                theme,
                &fonts.small,
                &s,
            );
            hits.push(HitRegion {
                rect: r,
                action: act,
                enabled: snap.caps.charge_limit,
            });
        },
    );
    ry += row_h + s(16);

    let btn_h = s(32);
    let gap = s(8);
    let apply_w = s(142);
    let ac_w = s(124);
    let dc_w = s(134);

    let apply_rect = RECT {
        left: rx,
        top: ry,
        right: rx + apply_w,
        bottom: ry + btn_h,
    };
    let apply_hover = hover == Some(UiAction::ApplyActiveCustom);
    draw_round_box(
        hdc,
        apply_rect,
        s(6),
        if apply_hover {
            theme.amber_fill
        } else {
            theme.amber
        },
        theme.amber,
    );
    ctx.text(
        &fonts.title,
        "Apply Mode Now",
        apply_rect,
        if apply_hover {
            theme.amber
        } else {
            rgb(20, 24, 32)
        },
        DT_CENTER,
    );
    hits.push(HitRegion {
        rect: apply_rect,
        action: UiAction::ApplyActiveCustom,
        enabled: true,
    });

    let ac_rect = RECT {
        left: apply_rect.right + gap,
        top: ry,
        right: apply_rect.right + gap + ac_w,
        bottom: ry + btn_h,
    };
    draw_round_box(
        hdc,
        ac_rect,
        s(6),
        if hover == Some(UiAction::AssignCustomToAc) {
            theme.hover
        } else {
            theme.control_bg
        },
        theme.border,
    );
    ctx.text(&fonts.small, "Set as Auto AC", ac_rect, theme.text, DT_CENTER);
    hits.push(HitRegion {
        rect: ac_rect,
        action: UiAction::AssignCustomToAc,
        enabled: true,
    });

    let dc_rect = RECT {
        left: ac_rect.right + gap,
        top: ry,
        right: ac_rect.right + gap + dc_w,
        bottom: ry + btn_h,
    };
    draw_round_box(
        hdc,
        dc_rect,
        s(6),
        if hover == Some(UiAction::AssignCustomToDc) {
            theme.hover
        } else {
            theme.control_bg
        },
        theme.border,
    );
    ctx.text(
        &fonts.small,
        "Set as Auto Battery",
        dc_rect,
        theme.text,
        DT_CENTER,
    );
    hits.push(HitRegion {
        rect: dc_rect,
        action: UiAction::AssignCustomToDc,
        enabled: true,
    });

    let reset_rect = RECT {
        left: dc_rect.right + gap,
        top: ry,
        right: rx + rw,
        bottom: ry + btn_h,
    };
    draw_round_box(
        hdc,
        reset_rect,
        s(6),
        if hover == Some(UiAction::ResetCustomSlot) {
            theme.hover
        } else {
            theme.control_bg
        },
        theme.border,
    );
    ctx.text(&fonts.small, "Reset", reset_rect, theme.muted, DT_CENTER);
    hits.push(HitRegion {
        rect: reset_rect,
        action: UiAction::ResetCustomSlot,
        enabled: true,
    });

    ry += btn_h + s(20);
    ctx.text(
        &fonts.section,
        "ACTIVE AUTO-SWITCH BINDINGS",
        RECT {
            left: rx,
            top: ry,
            right: rx + rw,
            bottom: ry + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    ry += s(20);
    ctx.text(
        &fonts.small,
        &format!("Auto AC:  {}", snap.ac_profile.summary()),
        RECT {
            left: rx,
            top: ry,
            right: rx + rw,
            bottom: ry + s(18),
        },
        theme.text,
        DT_LEFT,
    );
    ctx.text(
        &fonts.small,
        &format!("Auto Battery:  {}", snap.dc_profile.summary()),
        RECT {
            left: rx,
            top: ry + s(20),
            right: rx + rw,
            bottom: ry + s(38),
        },
        theme.text,
        DT_LEFT,
    );
}

#[inline(never)]
fn paint_bottom_strip(ctx: &PaintCtx<'_>, rx: i32, rw: i32, bot_y: i32) {
    let hdc = ctx.hdc;
    let theme = ctx.theme;
    let snap = ctx.snap;
    let fonts = ctx.fonts;
    let s = |d: i32| ctx.s(d);

    fill_rect(
        hdc,
        RECT {
            left: rx,
            top: bot_y,
            right: rx + rw,
            bottom: bot_y + 1,
        },
        theme.border,
    );
    let left_status = if let Some(note) = &snap.status_note {
        (note.clone(), theme.warn_text)
    } else if let Some(b) = &snap.battery
        && let (Some(full), Some(design)) = (b.full_mwh, b.design_mwh)
    {
        (
            format!(
                "Battery capacity: {:.1} / {:.1} Wh  ·  Wear {:.1}%",
                full as f32 / 1000.0,
                design as f32 / 1000.0,
                b.wear_percent.unwrap_or(0.0)
            ),
            theme.muted,
        )
    } else {
        (
            "Close or minimize to hide in system tray".to_string(),
            theme.muted,
        )
    };
    ctx.text(
        &fonts.axis,
        &left_status.0,
        RECT {
            left: rx,
            top: bot_y + s(8),
            right: rx + rw - s(170),
            bottom: bot_y + s(28),
        },
        left_status.1,
        DT_LEFT,
    );
    let right_status = if snap.running_msi_services.is_empty() {
        ("No MSI service conflicts", theme.green)
    } else {
        ("MSI services active", theme.amber)
    };
    ctx.text(
        &fonts.axis,
        right_status.0,
        RECT {
            left: rx + rw - s(170),
            top: bot_y + s(8),
            right: rx + rw,
            bottom: bot_y + s(28),
        },
        right_status.1,
        DT_RIGHT,
    );
}

#[inline(never)]
fn paint_system_info_tab(ctx: &PaintCtx<'_>, rx: i32, mut ry: i32, rw: i32) {
    let hdc = ctx.hdc;
    let theme = ctx.theme;
    let snap = ctx.snap;
    let fonts = ctx.fonts;
    let s = |d: i32| ctx.s(d);
    let info = &snap.sys_info;
    let label_w = s(144);
    let row_h = s(30);

    let draw_kv_section = |top: &mut i32, heading: &str, rows: &[(&str, String)]| {
        ctx.text(
            &fonts.section,
            heading,
            RECT {
                left: rx,
                top: *top,
                right: rx + rw,
                bottom: *top + s(16),
            },
            theme.accent,
            DT_LEFT,
        );
        *top += s(20);
        for (k, v) in rows {
            ctx.text(
                &fonts.small,
                k,
                RECT {
                    left: rx,
                    top: *top,
                    right: rx + label_w,
                    bottom: *top + row_h - 1,
                },
                theme.muted,
                DT_LEFT,
            );
            ctx.text(
                &fonts.small,
                v,
                RECT {
                    left: rx + label_w,
                    top: *top,
                    right: rx + rw,
                    bottom: *top + row_h - 1,
                },
                theme.text,
                DT_LEFT,
            );
            fill_rect(
                hdc,
                RECT {
                    left: rx,
                    top: *top + row_h - 1,
                    right: rx + rw,
                    bottom: *top + row_h,
                },
                theme.border,
            );
            *top += row_h;
        }
        *top += s(18);
    };

    let bios_val = if info.bios_date.is_empty() {
        info.bios_version.clone()
    } else {
        format!("{} ({})", info.bios_version, info.bios_date)
    };
    let ec_val = snap
        .ec_telemetry
        .as_ref()
        .map(|t| t.ec_version.clone())
        .unwrap_or_else(|| {
            if snap.is_elevated {
                "Unavailable".to_string()
            } else {
                "Requires Admin".to_string()
            }
        });
    let webcam_val = match snap.ec_telemetry.as_ref().and_then(|t| t.webcam_enabled) {
        Some(true) => "Enabled (EC unlocked)".to_string(),
        Some(false) => "Disabled (EC hardware lock)".to_string(),
        None => "n/a".to_string(),
    };
    let mic_val = match snap.mic_muted {
        Some(true) => "Muted (Core Audio)".to_string(),
        Some(false) => "Active".to_string(),
        None => "No capture device".to_string(),
    };
    let install_val = match &snap.install_dir {
        Some(d) => d.clone(),
        None => "Portable mode".to_string(),
    };

    let device_rows = [
        ("Model", format!("{} · {}", info.manufacturer, info.model)),
        ("Motherboard", info.motherboard.clone()),
        ("BIOS Version", bios_val),
        ("EC Firmware", ec_val),
        ("Webcam (EC 0x2E)", webcam_val),
        ("Microphone", mic_val),
    ];
    draw_kv_section(&mut ry, "DEVICE & FIRMWARE", &device_rows);

    let cpu_val = if info.logical_cores > 0 {
        format!("{} ({} threads)", info.cpu_name, info.logical_cores)
    } else {
        info.cpu_name.clone()
    };
    let gpu_val = if info.gpus.is_empty() {
        "n/a".to_string()
    } else {
        info.gpus.join(" · ")
    };
    let bat_val = match &snap.battery {
        Some(b) => {
            let cap = match (b.full_mwh, b.design_mwh) {
                (Some(f), Some(d)) => format!("{:.1} / {:.1} Wh", f as f32 / 1000.0, d as f32 / 1000.0),
                _ => format!("{}%", b.percent),
            };
            let wear = b
                .wear_percent
                .map(|w| format!(" · Wear {w:.1}%"))
                .unwrap_or_default();
            let lim = snap
                .ec_telemetry
                .as_ref()
                .and_then(|t| t.charge_limit)
                .map(|l| format!(" · Limit {l}"))
                .unwrap_or_default();
            format!("{cap}{wear}{lim}")
        }
        None => "No battery detected".to_string(),
    };
    let hw_rows = [
        ("Processor", cpu_val),
        ("Graphics", gpu_val),
        (
            "Memory",
            format_memory_summary(info.ram_used_mb, info.ram_total_mb, info.ram_load_pct),
        ),
        ("Display", info.display_mode.clone()),
        ("Operating System", info.os_display.clone()),
        ("Battery Health", bat_val),
        ("Install Path", install_val),
    ];
    draw_kv_section(&mut ry, "HARDWARE & SYSTEM", &hw_rows);
}

#[allow(clippy::too_many_arguments)]
pub fn paint_window(
    hdc_target: HDC,
    width: i32,
    height: i32,
    dpi: u32,
    dark_mode: bool,
    fonts: &PaintFonts,
    snap: &UiSnapshot,
    history: &TelemetryHistory,
    hover: Option<UiAction>,
) -> Vec<HitRegion> {
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    let s = |d: i32| scale_dip(d, dpi);
    let theme = theme_colors(dark_mode);
    let mut hits = Vec::new();

    let mem_dc = MemDcGuard(unsafe { CreateCompatibleDC(Some(hdc_target)) });
    let bitmap = GdiObjGuard(unsafe { CreateCompatibleBitmap(hdc_target, width, height) }.into());
    let _sel_bmp = unsafe { SelectGuard::select(mem_dc.0, bitmap.0) };
    let hdc = mem_dc.0;

    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
    }

    let ctx = PaintCtx {
        hdc,
        dpi,
        theme,
        fonts,
        snap,
        hover,
    };

    let sidebar_w = s(268);
    fill_rect(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: sidebar_w,
            bottom: height,
        },
        theme.sidebar,
    );
    fill_rect(
        hdc,
        RECT {
            left: sidebar_w,
            top: 0,
            right: width,
            bottom: height,
        },
        theme.bg,
    );
    fill_rect(
        hdc,
        RECT {
            left: sidebar_w,
            top: 0,
            right: sidebar_w + 1,
            bottom: height,
        },
        theme.border,
    );

    paint_sidebar(&ctx, sidebar_w, height, &mut hits);

    let rpad = s(24);
    let rx = sidebar_w + rpad;
    let rw = width - sidebar_w - rpad * 2;
    let ry = paint_right_header(&ctx, rx, rw, &mut hits);
    let bot_y = height - s(36) - s(4);

    match snap.active_tab {
        RightTab::Monitor => paint_monitor_tab(&ctx, history, rx, ry, rw, bot_y),
        RightTab::CustomModes => paint_custom_modes_tab(&ctx, rx, ry, rw, &mut hits),
        RightTab::SystemInfo => paint_system_info_tab(&ctx, rx, ry, rw),
    }

    paint_bottom_strip(&ctx, rx, rw, bot_y);

    let _ = unsafe { BitBlt(hdc_target, 0, 0, width, height, Some(hdc), 0, 0, SRCCOPY) };
    hits
}

pub fn hit_test_region(regions: &[HitRegion], x: i32, y: i32) -> Option<HitRegion> {
    regions.iter().copied().find(|r| {
        r.enabled && x >= r.rect.left && x < r.rect.right && y >= r.rect.top && y < r.rect.bottom
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::gdi::{WorkArea, compute_centered_pos};

    #[test]
    fn centers_window_inside_work_area() {
        let work = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        assert_eq!(compute_centered_pos(work, 860, 580), (530, 226));
        let tiny = WorkArea {
            left: 10,
            top: 20,
            right: 600,
            bottom: 500,
        };
        assert_eq!(compute_centered_pos(tiny, 860, 580), (10, 20));
    }

    #[test]
    fn scales_dip_to_px_at_100_125_150_200_dpi() {
        assert_eq!(scale_dip(100, 96), 100);
        assert_eq!(scale_dip(100, 120), 125);
        assert_eq!(scale_dip(100, 144), 150);
        assert_eq!(scale_dip(100, 192), 200);
        assert_eq!(scale_dip(WINDOW_WIDTH_DIP, 120), 1075);
    }

    #[test]
    fn hit_test_respects_enabled_flag_and_half_open_bounds() {
        let regions = [
            HitRegion {
                rect: RECT {
                    left: 10,
                    top: 20,
                    right: 50,
                    bottom: 40,
                },
                action: UiAction::Exit,
                enabled: false,
            },
            HitRegion {
                rect: RECT {
                    left: 60,
                    top: 20,
                    right: 100,
                    bottom: 40,
                },
                action: UiAction::ToggleCoolerBoost,
                enabled: true,
            },
        ];
        assert!(hit_test_region(&regions, 20, 30).is_none());
        assert_eq!(
            hit_test_region(&regions, 60, 20).map(|r| r.action),
            Some(UiAction::ToggleCoolerBoost)
        );
        assert!(hit_test_region(&regions, 100, 30).is_none());
        assert!(hit_test_region(&regions, 80, 40).is_none());
    }
}
