use std::collections::VecDeque;
use std::mem::size_of;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, Ellipse, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, FillRect,
    GetStockObject, HBRUSH, HDC, HGDIOBJ, HFONT, LineTo, MoveToEx, NULL_PEN, PS_DOT, PS_SOLID,
    Polygon, Polyline, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::w;

use crate::config::{CustomModeConfig, PowerProfileConfig};
use crate::hardware::{ChargeLimit, HardwareCapabilities, MsiTelemetry, ThermalMode};
use crate::platform::battery::BatteryTelemetry;
use crate::platform::power::CpuBoostMode;

pub const WINDOW_WIDTH_DIP: i32 = 860;
pub const WINDOW_HEIGHT_DIP: i32 = 580;
pub const HISTORY_LEN: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightTab {
    Monitor,
    CustomModes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, Default)]
pub struct TelemetryHistory {
    pub cpu_temps: VecDeque<u8>,
    pub fan1_rpms: VecDeque<u16>,
    pub fan2_rpms: VecDeque<u16>,
}

impl TelemetryHistory {
    pub fn push(&mut self, cpu_temp: Option<u8>, fans: &[u16]) {
        if let Some(t) = cpu_temp {
            if self.cpu_temps.len() >= HISTORY_LEN {
                self.cpu_temps.pop_front();
            }
            self.cpu_temps.push_back(t);
        }
        if !fans.is_empty() {
            if self.fan1_rpms.len() >= HISTORY_LEN {
                self.fan1_rpms.pop_front();
            }
            self.fan1_rpms.push_back(fans[0]);
            if self.fan2_rpms.len() >= HISTORY_LEN {
                self.fan2_rpms.pop_front();
            }
            self.fan2_rpms.push_back(fans.get(1).copied().unwrap_or(0));
        }
    }
}

pub fn scale_dip(dip: i32, dpi: u32) -> i32 {
    let dpi = dpi.max(96) as i64;
    (((i64::from(dip) * dpi) + 48) / 96) as i32
}

pub fn compute_centered_pos(work: WorkArea, width: i32, height: i32) -> (i32, i32) {
    let avail_w = (work.right - work.left - width).max(0);
    let avail_h = (work.bottom - work.top - height).max(0);
    (work.left + avail_w / 2, work.top + avail_h / 2)
}

pub fn compute_rpm_y_max(fan1: &[u16], fan2: &[u16]) -> u32 {
    let peak = fan1
        .iter()
        .chain(fan2.iter())
        .copied()
        .max()
        .unwrap_or(0) as u32;
    let min_max = 4000u32;
    if peak <= min_max {
        return min_max;
    }
    peak.div_ceil(2000) * 2000
}

pub fn map_series_to_points(
    values: &[f32],
    max_points: usize,
    y_min: f32,
    y_max: f32,
    plot: RECT,
) -> Vec<POINT> {
    if values.is_empty() || max_points < 2 {
        return Vec::new();
    }
    let w = (plot.right - plot.left).max(1) as f32;
    let h = (plot.bottom - plot.top).max(1) as f32;
    let span = (y_max - y_min).max(1.0);
    let step_x = w / (max_points - 1) as f32;
    let start_idx = max_points.saturating_sub(values.len());

    values
        .iter()
        .enumerate()
        .map(|(i, &val)| {
            let x = plot.left as f32 + (start_idx + i) as f32 * step_x;
            let norm = ((val - y_min) / span).clamp(0.0, 1.0);
            let y = plot.bottom as f32 - norm * h;
            POINT {
                x: (x.round() as i32).clamp(plot.left, plot.right),
                y: (y.round() as i32).clamp(plot.top, plot.bottom),
            }
        })
        .collect()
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

#[derive(Clone, Copy)]
struct Theme {
    bg: COLORREF,
    sidebar: COLORREF,
    control_bg: COLORREF,
    hover: COLORREF,
    active_bg: COLORREF,
    border: COLORREF,
    grid: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    accent_fill: COLORREF,
    accent_text: COLORREF,
    green: COLORREF,
    green_fill: COLORREF,
    amber: COLORREF,
    amber_fill: COLORREF,
    danger: COLORREF,
    danger_fill: COLORREF,
    track: COLORREF,
    warn_bg: COLORREF,
    warn_text: COLORREF,
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

pub fn is_dark_mode() -> bool {
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            None,
            KEY_READ,
            &mut hkey,
        )
    }
    .is_err()
    {
        return true;
    }
    let guard = RegKeyGuard(hkey);
    let mut val: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    if unsafe {
        RegQueryValueExW(
            guard.0,
            w!("AppsUseLightTheme"),
            None,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut size),
        )
    }
    .is_err()
    {
        return true;
    }
    val == 0
}

fn theme_colors(dark: bool) -> Theme {
    if dark {
        Theme {
            bg: rgb(20, 23, 29),
            sidebar: rgb(15, 18, 23),
            control_bg: rgb(27, 31, 39),
            hover: rgb(32, 37, 46),
            active_bg: rgb(23, 44, 62),
            border: rgb(42, 48, 59),
            grid: rgb(33, 38, 47),
            text: rgb(238, 242, 247),
            muted: rgb(138, 149, 166),
            accent: rgb(72, 182, 255),
            accent_fill: rgb(24, 52, 74),
            accent_text: rgb(11, 17, 24),
            green: rgb(62, 207, 142),
            green_fill: rgb(22, 54, 44),
            amber: rgb(246, 185, 62),
            amber_fill: rgb(64, 50, 22),
            danger: rgb(235, 87, 87),
            danger_fill: rgb(66, 28, 32),
            track: rgb(40, 46, 56),
            warn_bg: rgb(56, 44, 18),
            warn_text: rgb(252, 211, 108),
        }
    } else {
        Theme {
            bg: rgb(255, 255, 255),
            sidebar: rgb(244, 246, 250),
            control_bg: rgb(255, 255, 255),
            hover: rgb(233, 238, 246),
            active_bg: rgb(222, 238, 255),
            border: rgb(216, 222, 232),
            grid: rgb(235, 239, 245),
            text: rgb(20, 24, 32),
            muted: rgb(98, 109, 125),
            accent: rgb(0, 103, 192),
            accent_fill: rgb(216, 234, 252),
            accent_text: rgb(255, 255, 255),
            green: rgb(20, 148, 86),
            green_fill: rgb(214, 244, 228),
            amber: rgb(196, 124, 8),
            amber_fill: rgb(254, 238, 204),
            danger: rgb(204, 46, 42),
            danger_fill: rgb(252, 222, 222),
            track: rgb(216, 222, 230),
            warn_bg: rgb(255, 244, 208),
            warn_text: rgb(120, 74, 0),
        }
    }
}

pub fn apply_dwm_style(hwnd: HWND, dark: bool) {
    let dark_val: i32 = i32::from(dark);
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const i32).cast(),
            size_of::<i32>() as u32,
        )
    };
}

struct GdiObjGuard(HGDIOBJ);

impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct MemDcGuard(HDC);

impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct SelectGuard {
    hdc: HDC,
    prev: HGDIOBJ,
}

impl SelectGuard {
    unsafe fn select(hdc: HDC, obj: HGDIOBJ) -> Self {
        let prev = unsafe { SelectObject(hdc, obj) };
        Self { hdc, prev }
    }
}

impl Drop for SelectGuard {
    fn drop(&mut self) {
        if !self.prev.is_invalid() {
            unsafe {
                let _ = SelectObject(self.hdc, self.prev);
            }
        }
    }
}

fn make_font(height_px: i32, weight: i32) -> GdiObjGuard {
    let font: HFONT = unsafe {
        CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            Default::default(),
            Default::default(),
            Default::default(),
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        )
    };
    GdiObjGuard(font.into())
}

#[inline(never)]
fn draw_text(
    hdc: HDC,
    text: &str,
    mut rect: RECT,
    color: COLORREF,
    align: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    unsafe {
        let _ = SetTextColor(hdc, color);
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            align | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
}

#[inline(never)]
fn fill_rect(hdc: HDC, rect: RECT, color: COLORREF) {
    let brush = GdiObjGuard(unsafe { CreateSolidBrush(color) }.into());
    unsafe {
        let _ = FillRect(hdc, &rect, HBRUSH(brush.0.0));
    }
}

#[inline(never)]
fn draw_round_box(hdc: HDC, rect: RECT, radius: i32, fill: COLORREF, stroke: COLORREF) {
    let brush = GdiObjGuard(unsafe { CreateSolidBrush(fill) }.into());
    let pen = GdiObjGuard(unsafe { CreatePen(PS_SOLID, 1, stroke) }.into());
    let _sel_b = unsafe { SelectGuard::select(hdc, brush.0) };
    let _sel_p = unsafe { SelectGuard::select(hdc, pen.0) };
    let _ = unsafe { RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, radius, radius) };
}

#[inline(never)]
fn draw_line(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF, dotted: bool) {
    let style = if dotted { PS_DOT } else { PS_SOLID };
    let pen = GdiObjGuard(unsafe { CreatePen(style, 1, color) }.into());
    let _sel = unsafe { SelectGuard::select(hdc, pen.0) };
    let _ = unsafe { MoveToEx(hdc, x1, y1, None) };
    let _ = unsafe { LineTo(hdc, x2, y2) };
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
    let _f = unsafe { SelectGuard::select(hdc, font.0) };
    draw_text(
        hdc,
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
    draw_text(
        hdc,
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

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_series(
    hdc: HDC,
    plot: RECT,
    pts: &[POINT],
    stroke: COLORREF,
    area_fill: Option<COLORREF>,
    line_width: i32,
    dot_r: i32,
) {
    if pts.is_empty() {
        return;
    }
    if pts.len() >= 2 {
        if let Some(fill_col) = area_fill {
            let mut poly = Vec::with_capacity(pts.len() + 2);
            poly.push(POINT {
                x: pts[0].x,
                y: plot.bottom,
            });
            poly.extend_from_slice(pts);
            poly.push(POINT {
                x: pts[pts.len() - 1].x,
                y: plot.bottom,
            });
            let brush = GdiObjGuard(unsafe { CreateSolidBrush(fill_col) }.into());
            let null_pen = unsafe { GetStockObject(NULL_PEN) };
            let _sb = unsafe { SelectGuard::select(hdc, brush.0) };
            let _sp = unsafe { SelectGuard::select(hdc, null_pen) };
            let _ = unsafe { Polygon(hdc, &poly) };
        }
        let pen = GdiObjGuard(unsafe { CreatePen(PS_SOLID, line_width, stroke) }.into());
        let _sp = unsafe { SelectGuard::select(hdc, pen.0) };
        let _ = unsafe { Polyline(hdc, pts) };
    }

    let last = pts[pts.len() - 1];
    let brush = GdiObjGuard(unsafe { CreateSolidBrush(stroke) }.into());
    let null_pen = unsafe { GetStockObject(NULL_PEN) };
    let _sb = unsafe { SelectGuard::select(hdc, brush.0) };
    let _sp = unsafe { SelectGuard::select(hdc, null_pen) };
    let _ = unsafe {
        Ellipse(
            hdc,
            last.x - dot_r,
            last.y - dot_r,
            last.x + dot_r,
            last.y + dot_r,
        )
    };
}

fn format_boost_short(mode: Option<CpuBoostMode>) -> &'static str {
    match mode {
        Some(CpuBoostMode::Disabled) => "Disabled",
        Some(CpuBoostMode::Aggressive) => "Aggressive",
        Some(CpuBoostMode::EfficientAggressive) => "Efficient Aggr.",
        None => "Keep Current",
    }
}

struct PaintFonts {
    brand: GdiObjGuard,
    kpi: GdiObjGuard,
    section: GdiObjGuard,
    title: GdiObjGuard,
    body: GdiObjGuard,
    small: GdiObjGuard,
    axis: GdiObjGuard,
}

impl PaintFonts {
    fn new(dpi: u32) -> Self {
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
        let _f = unsafe { SelectGuard::select(self.hdc, font.0) };
        draw_text(self.hdc, text, rect, color, align);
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

    // USER SCENARIO (4 built-in + 1 Custom Mode row)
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
            bottom: y + s(33),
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
                top: y + s(2),
                right: sidebar_w - pad,
                bottom: y + s(18),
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
                top: y + s(17),
                right: sidebar_w - pad,
                bottom: y + s(30),
            },
            theme.muted,
            DT_LEFT,
        );
        hits.push(HitRegion {
            rect,
            action,
            enabled,
        });
        y += s(35);
    }

    y += s(4);
    // Cooler Boost flat toggle row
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

    // BATTERY MASTER (single flat segmented bar)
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

    // SYSTEM & DISPLAY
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
    y += s(32);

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
    y += s(32);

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

    // Sidebar footer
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

    // Contextual header: Monitor telemetry by default, Custom Modes editor when selected
    let header_h = s(32);
    match snap.active_tab {
        RightTab::Monitor => {
            ctx.text(
                &fonts.title,
                "System Monitor",
                RECT {
                    left: rx,
                    top: ry,
                    right: rx + rw / 2,
                    bottom: ry + header_h,
                },
                theme.text,
                DT_LEFT,
            );
            ctx.text(
                &fonts.axis,
                "Live EC & Battery Telemetry",
                RECT {
                    left: rx + rw / 2,
                    top: ry,
                    right: rx + rw,
                    bottom: ry + header_h,
                },
                theme.muted,
                DT_RIGHT,
            );
        }
        RightTab::CustomModes => {
            ctx.text(
                &fonts.title,
                "Custom Modes",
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

    // Optional flat alert strip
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

    // Open KPI Strip (3 borderless columns separated by hairlines)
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
        None => "EC locked",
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
    let fan_main = snap
        .ec_telemetry
        .as_ref()
        .and_then(|t| t.fan_rpms.first())
        .map_or_else(|| "--".to_string(), |r| format!("{r}"));
    let fan_sub = match snap.ec_telemetry.as_ref() {
        Some(t) if t.fan_rpms.len() > 1 => format!("RPM · Fan 2: {}", t.fan_rpms[1]),
        Some(_) if cb_on => "RPM · Cooler Boost".to_string(),
        Some(_) => "RPM · Auto".to_string(),
        None => "EC locked".to_string(),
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
    let temp_vals: Vec<f32> = history.cpu_temps.iter().map(|&v| f32::from(v)).collect();
    let temp_pts = map_series_to_points(&temp_vals, HISTORY_LEN, 25.0, 100.0, plot1);
    draw_series(hdc, plot1, &temp_pts, cpu_col, Some(cpu_fill), 2, s(3));

    ry += chart_h + chart_gap;

    // Chart 2: Fan Speed
    let f1_slice: Vec<u16> = history.fan1_rpms.iter().copied().collect();
    let f2_slice: Vec<u16> = history.fan2_rpms.iter().copied().collect();
    let has_fan2 = f2_slice.iter().any(|&v| v > 0);
    let rpm_max = compute_rpm_y_max(&f1_slice, &f2_slice);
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
    let meta = match (f1_slice.last(), f2_slice.last()) {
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
        let label = if val == 0 {
            "0".to_string()
        } else {
            format!("{}k", val / 1000)
        };
        ctx.text(
            &fonts.axis,
            &label,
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
    let f1_vals: Vec<f32> = f1_slice.iter().map(|&v| f32::from(v)).collect();
    let f1_pts = map_series_to_points(&f1_vals, HISTORY_LEN, 0.0, rpm_max as f32, plot2);
    let f1_col = if cb_on { theme.danger } else { theme.accent };
    let f1_fill = if cb_on {
        theme.danger_fill
    } else {
        theme.accent_fill
    };
    draw_series(hdc, plot2, &f1_pts, f1_col, Some(f1_fill), 2, s(3));
    if has_fan2 {
        let f2_vals: Vec<f32> = f2_slice.iter().map(|&v| f32::from(v)).collect();
        let f2_pts = map_series_to_points(&f2_vals, HISTORY_LEN, 0.0, rpm_max as f32, plot2);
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

    // Flat 3-slot segmented switcher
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

    // Row 1: EC Thermal Base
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

    // Row 2: Cooler Boost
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

    // Row 3: CPU Turbo Boost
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

    // Row 4: Display Refresh Rate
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

    // Row 5: Battery Charge Limit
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

    // Action button row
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
    ctx.text(
        &fonts.small,
        "Set as Auto AC",
        ac_rect,
        theme.text,
        DT_CENTER,
    );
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

    // Auto-switch summary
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

#[allow(clippy::too_many_arguments)]
pub fn paint_window(
    hdc_target: HDC,
    width: i32,
    height: i32,
    dpi: u32,
    snap: &UiSnapshot,
    history: &TelemetryHistory,
    hover: Option<UiAction>,
) -> Vec<HitRegion> {
    let s = |d: i32| scale_dip(d, dpi);
    let theme = theme_colors(is_dark_mode());
    let mut hits = Vec::new();

    let mem_dc = MemDcGuard(unsafe { CreateCompatibleDC(Some(hdc_target)) });
    let bitmap = GdiObjGuard(unsafe { CreateCompatibleBitmap(hdc_target, width, height) }.into());
    let _sel_bmp = unsafe { SelectGuard::select(mem_dc.0, bitmap.0) };
    let hdc = mem_dc.0;

    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
    }

    let fonts = PaintFonts::new(dpi);
    let ctx = PaintCtx {
        hdc,
        dpi,
        theme,
        fonts: &fonts,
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
    fn auto_scales_rpm_chart_axis_cleanly() {
        assert_eq!(compute_rpm_y_max(&[], &[]), 4000);
        assert_eq!(compute_rpm_y_max(&[2900], &[3000]), 4000);
        assert_eq!(compute_rpm_y_max(&[4500], &[2000]), 6000);
        assert_eq!(compute_rpm_y_max(&[7619], &[6956]), 8000);
    }

    #[test]
    fn maps_history_series_to_right_aligned_plot_points() {
        let plot = RECT {
            left: 100,
            top: 20,
            right: 500,
            bottom: 120,
        };
        let pts = map_series_to_points(&[25.0, 100.0], 5, 25.0, 100.0, plot);
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[0], POINT { x: 400, y: 120 });
        assert_eq!(pts[1], POINT { x: 500, y: 20 });
    }

    #[test]
    fn history_caps_at_sixty_samples() {
        let mut h = TelemetryHistory::default();
        for i in 0..80u16 {
            h.push(Some((i % 90) as u8), &[2000 + i, 2100 + i]);
        }
        assert_eq!(h.cpu_temps.len(), HISTORY_LEN);
        assert_eq!(h.fan1_rpms.len(), HISTORY_LEN);
        assert_eq!(h.fan2_rpms.len(), HISTORY_LEN);
        assert_eq!(*h.fan1_rpms.front().unwrap(), 2020);
        assert_eq!(*h.fan1_rpms.back().unwrap(), 2079);
    }
}
