use std::mem::size_of;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, FillRect, HBRUSH, HDC,
    HGDIOBJ, HFONT, PS_SOLID, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::w;

use crate::hardware::{ChargeLimit, HardwareCapabilities, MsiTelemetry, ThermalMode};
use crate::platform::battery::BatteryTelemetry;
use crate::platform::power::CpuBoostMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub fn scale_dip(dip: i32, dpi: u32) -> i32 {
    let dpi = dpi.max(96) as i64;
    (((i64::from(dip) * dpi) + 48) / 96) as i32
}

/// Clamps CPU temperature bar fill ratio (`30°C..=95°C`) into `0.0..=1.0`.
pub fn temp_bar_ratio(temp_c: u8) -> f32 {
    let clamped = f32::from(temp_c.clamp(30, 95));
    (clamped - 30.0) / 65.0
}

/// Positions the window anchored near `(anchor_x, anchor_y)` and clamped inside `work`
/// so it works cleanly regardless of bottom, top, left, or right taskbar placement.
pub fn compute_popup_pos(
    work: WorkArea,
    anchor_x: i32,
    anchor_y: i32,
    width: i32,
    height: i32,
    margin: i32,
) -> (i32, i32) {
    let min_x = work.left + margin;
    let max_x = (work.right - width - margin).max(min_x);
    let min_y = work.top + margin;
    let max_y = (work.bottom - height - margin).max(min_y);

    let preferred_x = anchor_x - width / 2;
    let mid_y = (work.top + work.bottom) / 2;
    let preferred_y = if anchor_y >= mid_y {
        work.bottom - height - margin
    } else {
        work.top + margin
    };

    let x = preferred_x.clamp(min_x, max_x);
    let y = preferred_y.clamp(min_y, max_y);
    (x, y)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    CloseToTray,
    RelaunchAdmin,
    SetThermal(ThermalMode),
    ToggleCoolerBoost,
    SetChargeLimit(ChargeLimit),
    OpenRefreshDropdown,
    OpenBoostDropdown,
    ToggleAutoSwitch,
    ToggleAutostart,
    Exit,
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
    header_bg: COLORREF,
    card: COLORREF,
    card_hover: COLORREF,
    card_active: COLORREF,
    border: COLORREF,
    border_active: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    accent_text: COLORREF,
    green: COLORREF,
    amber: COLORREF,
    danger: COLORREF,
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
            bg: rgb(22, 25, 31),
            header_bg: rgb(16, 19, 24),
            card: rgb(32, 36, 44),
            card_hover: rgb(42, 48, 59),
            card_active: rgb(25, 51, 74),
            border: rgb(52, 58, 70),
            border_active: rgb(76, 185, 255),
            text: rgb(242, 245, 249),
            muted: rgb(150, 160, 176),
            accent: rgb(76, 185, 255),
            accent_text: rgb(12, 18, 26),
            green: rgb(74, 210, 130),
            amber: rgb(250, 190, 68),
            danger: rgb(232, 74, 68),
            track: rgb(46, 52, 62),
            warn_bg: rgb(66, 50, 20),
            warn_text: rgb(255, 214, 108),
        }
    } else {
        Theme {
            bg: rgb(242, 244, 248),
            header_bg: rgb(255, 255, 255),
            card: rgb(255, 255, 255),
            card_hover: rgb(238, 243, 250),
            card_active: rgb(226, 241, 255),
            border: rgb(214, 220, 229),
            border_active: rgb(0, 103, 192),
            text: rgb(22, 26, 34),
            muted: rgb(96, 106, 122),
            accent: rgb(0, 103, 192),
            accent_text: rgb(255, 255, 255),
            green: rgb(26, 150, 78),
            amber: rgb(196, 130, 10),
            danger: rgb(206, 46, 36),
            track: rgb(220, 226, 234),
            warn_bg: rgb(255, 244, 208),
            warn_text: rgb(122, 78, 0),
        }
    }
}

pub fn apply_dwm_style(hwnd: HWND, dark: bool) {
    let corner = DWMWCP_ROUND;
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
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

fn fill_rect(hdc: HDC, rect: RECT, color: COLORREF) {
    let brush = GdiObjGuard(unsafe { CreateSolidBrush(color) }.into());
    unsafe {
        let _ = FillRect(hdc, &rect, HBRUSH(brush.0.0));
    }
}

fn draw_round_box(hdc: HDC, rect: RECT, radius: i32, fill: COLORREF, stroke: COLORREF) {
    let brush = GdiObjGuard(unsafe { CreateSolidBrush(fill) }.into());
    let pen = GdiObjGuard(unsafe { CreatePen(PS_SOLID, 1, stroke) }.into());
    let _sel_b = unsafe { SelectGuard::select(hdc, brush.0) };
    let _sel_p = unsafe { SelectGuard::select(hdc, pen.0) };
    let _ = unsafe { RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, radius, radius) };
}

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
    let stroke = if on { on_color } else { theme.border };
    draw_round_box(hdc, rect, radius, fill, stroke);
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

pub const POPUP_WIDTH_DIP: i32 = 420;

pub fn popup_height_dip(snap: &UiSnapshot) -> i32 {
    let mut h = 568;
    if !snap.is_elevated {
        h += 36;
    }
    if !snap.running_msi_services.is_empty() {
        h += 32;
    }
    if snap.status_note.is_some() {
        h += 20;
    }
    h
}

pub fn paint_popup(
    hdc_target: HDC,
    width: i32,
    height: i32,
    dpi: u32,
    snap: &UiSnapshot,
    hover: Option<UiAction>,
) -> Vec<HitRegion> {
    let s = |d: i32| scale_dip(d, dpi);
    let theme = theme_colors(is_dark_mode());
    let mut hits = Vec::new();

    let mem_dc = MemDcGuard(unsafe { CreateCompatibleDC(Some(hdc_target)) });
    let bitmap = GdiObjGuard(unsafe { CreateCompatibleBitmap(hdc_target, width, height) }.into());
    let _sel_bmp = unsafe { SelectGuard::select(mem_dc.0, bitmap.0) };
    let hdc = mem_dc.0;

    fill_rect(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        theme.bg,
    );
    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
    }

    let font_title = make_font(s(14), FW_BOLD.0 as i32);
    let font_section = make_font(s(9), FW_BOLD.0 as i32);
    let font_metric = make_font(s(17), FW_BOLD.0 as i32);
    let font_card_title = make_font(s(11), FW_SEMIBOLD.0 as i32);
    let font_body = make_font(s(10), FW_NORMAL.0 as i32);
    let font_small = make_font(s(9), FW_NORMAL.0 as i32);

    let pad = s(14);
    let inner_w = width - pad * 2;
    let gap = s(6);

    // Header bar
    let header_h = s(40);
    fill_rect(
        hdc,
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: header_h,
        },
        theme.header_bg,
    );
    fill_rect(
        hdc,
        RECT {
            left: 0,
            top: header_h - 1,
            right: width,
            bottom: header_h,
        },
        theme.border,
    );
    // Accent bar on left of title
    draw_round_box(
        hdc,
        RECT {
            left: pad,
            top: s(12),
            right: pad + s(4),
            bottom: s(28),
        },
        s(2),
        theme.accent,
        theme.accent,
    );
    {
        let _f = unsafe { SelectGuard::select(hdc, font_title.0) };
        draw_text(
            hdc,
            "MSI Center Lite",
            RECT {
                left: pad + s(11),
                top: 0,
                right: width - s(160),
                bottom: header_h,
            },
            theme.text,
            DT_LEFT,
        );
    }
    let badge_text = if snap.is_elevated {
        "ADMIN"
    } else {
        "READ-ONLY"
    };
    let badge_rect = RECT {
        left: width - pad - s(106),
        top: s(10),
        right: width - pad - s(32),
        bottom: s(30),
    };
    draw_round_box(
        hdc,
        badge_rect,
        s(6),
        if snap.is_elevated {
            theme.card_active
        } else {
            theme.card
        },
        if snap.is_elevated {
            theme.border_active
        } else {
            theme.border
        },
    );
    {
        let _f = unsafe { SelectGuard::select(hdc, font_section.0) };
        draw_text(
            hdc,
            badge_text,
            badge_rect,
            if snap.is_elevated {
                theme.accent
            } else {
                theme.muted
            },
            DT_CENTER,
        );
    }
    let close_rect = RECT {
        left: width - pad - s(24),
        top: s(8),
        right: width - pad,
        bottom: s(32),
    };
    if hover == Some(UiAction::CloseToTray) {
        draw_round_box(hdc, close_rect, s(6), theme.card_hover, theme.border);
    }
    {
        let _f = unsafe { SelectGuard::select(hdc, font_card_title.0) };
        draw_text(hdc, "×", close_rect, theme.muted, DT_CENTER);
    }
    hits.push(HitRegion {
        rect: close_rect,
        action: UiAction::CloseToTray,
        enabled: true,
    });

    let mut y = header_h + s(8);

    // Optional Admin Banner
    if !snap.is_elevated {
        let rect = RECT {
            left: pad,
            top: y,
            right: width - pad,
            bottom: y + s(28),
        };
        let fill = if hover == Some(UiAction::RelaunchAdmin) {
            theme.border_active
        } else {
            theme.accent
        };
        draw_round_box(hdc, rect, s(7), fill, fill);
        let _f = unsafe { SelectGuard::select(hdc, font_card_title.0) };
        draw_text(
            hdc,
            "Run as Administrator to unlock EC control",
            rect,
            theme.accent_text,
            DT_CENTER,
        );
        hits.push(HitRegion {
            rect,
            action: UiAction::RelaunchAdmin,
            enabled: true,
        });
        y += s(36);
    }

    // Optional MSI service conflict warning
    if !snap.running_msi_services.is_empty() {
        let rect = RECT {
            left: pad,
            top: y,
            right: width - pad,
            bottom: y + s(24),
        };
        draw_round_box(hdc, rect, s(6), theme.warn_bg, theme.warn_bg);
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            &format!(
                "Warning: {} MSI service(s) running — stop to prevent EC overwrite",
                snap.running_msi_services.len()
            ),
            RECT {
                left: rect.left + s(8),
                top: rect.top,
                right: rect.right - s(8),
                bottom: rect.bottom,
            },
            theme.warn_text,
            DT_CENTER,
        );
        y += s(32);
    }

    let draw_section = |y_pos: i32, title: &str| {
        let _f = unsafe { SelectGuard::select(hdc, font_section.0) };
        draw_text(
            hdc,
            title,
            RECT {
                left: pad + s(2),
                top: y_pos,
                right: width - pad,
                bottom: y_pos + s(15),
            },
            theme.muted,
            DT_LEFT,
        );
    };

    // === HARDWARE MONITOR (3 metric tiles) ===
    draw_section(y, "HARDWARE MONITOR");
    y += s(18);
    let tile_w = (inner_w - gap * 2) / 3;
    let tile_h = s(66);

    // Tile 1: CPU Temp
    let t1 = RECT {
        left: pad,
        top: y,
        right: pad + tile_w,
        bottom: y + tile_h,
    };
    draw_round_box(hdc, t1, s(8), theme.card, theme.border);
    let cpu_temp = snap.ec_telemetry.as_ref().and_then(|t| t.cpu_temp_c);
    {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            "CPU Temp",
            RECT { left: t1.left + s(10), top: t1.top + s(7), right: t1.right - s(8), bottom: t1.top + s(20) },
            theme.muted,
            DT_LEFT,
        );
    }
    {
        let _f = unsafe { SelectGuard::select(hdc, font_metric.0) };
        let val = cpu_temp.map_or_else(|| "--".to_string(), |c| format!("{c}°C"));
        let col = match cpu_temp {
            Some(c) if c >= 82 => theme.danger,
            Some(c) if c >= 65 => theme.amber,
            Some(_) => theme.green,
            None => theme.muted,
        };
        draw_text(
            hdc,
            &val,
            RECT { left: t1.left + s(10), top: t1.top + s(21), right: t1.right - s(8), bottom: t1.top + s(46) },
            col,
            DT_LEFT,
        );
    }
    let bar_rect = RECT {
        left: t1.left + s(10),
        top: t1.bottom - s(12),
        right: t1.right - s(10),
        bottom: t1.bottom - s(7),
    };
    draw_round_box(hdc, bar_rect, s(3), theme.track, theme.track);
    if let Some(c) = cpu_temp {
        let fill_w = (((bar_rect.right - bar_rect.left) as f32) * temp_bar_ratio(c)).round() as i32;
        if fill_w > s(2) {
            let col = if c >= 82 {
                theme.danger
            } else if c >= 65 {
                theme.amber
            } else {
                theme.green
            };
            draw_round_box(
                hdc,
                RECT {
                    left: bar_rect.left,
                    top: bar_rect.top,
                    right: (bar_rect.left + fill_w).min(bar_rect.right),
                    bottom: bar_rect.bottom,
                },
                s(3),
                col,
                col,
            );
        }
    }

    // Tile 2: Fan Speed
    let t2 = RECT {
        left: t1.right + gap,
        top: y,
        right: t1.right + gap + tile_w,
        bottom: y + tile_h,
    };
    draw_round_box(hdc, t2, s(8), theme.card, theme.border);
    let cb_on = snap
        .ec_telemetry
        .as_ref()
        .and_then(|t| t.cooler_boost)
        .unwrap_or(false);
    {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            "Fan Speed",
            RECT { left: t2.left + s(10), top: t2.top + s(7), right: t2.right - s(8), bottom: t2.top + s(20) },
            theme.muted,
            DT_LEFT,
        );
    }
    let fan_main = match snap.ec_telemetry.as_ref() {
        Some(t) if !t.fan_rpms.is_empty() => format!("{}", t.fan_rpms[0]),
        Some(_) => "0".to_string(),
        None => "--".to_string(),
    };
    let fan_sub = match snap.ec_telemetry.as_ref() {
        Some(t) if t.fan_rpms.len() > 1 => format!("RPM · F2 {}", t.fan_rpms[1]),
        Some(_) if cb_on => "RPM · MAX".to_string(),
        Some(_) => "RPM · Auto".to_string(),
        None => "EC locked".to_string(),
    };
    {
        let _f = unsafe { SelectGuard::select(hdc, font_metric.0) };
        draw_text(
            hdc,
            &fan_main,
            RECT { left: t2.left + s(10), top: t2.top + s(21), right: t2.right - s(8), bottom: t2.top + s(46) },
            if cb_on { theme.danger } else { theme.text },
            DT_LEFT,
        );
    }
    {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            &fan_sub,
            RECT { left: t2.left + s(10), top: t2.bottom - s(19), right: t2.right - s(8), bottom: t2.bottom - s(5) },
            if cb_on { theme.danger } else { theme.muted },
            DT_LEFT,
        );
    }

    // Tile 3: Battery
    let t3 = RECT {
        left: t2.right + gap,
        top: y,
        right: width - pad,
        bottom: y + tile_h,
    };
    draw_round_box(hdc, t3, s(8), theme.card, theme.border);
    {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        let src = match &snap.battery {
            Some(b) if b.on_ac && b.charging => "Battery · AC+",
            Some(b) if b.on_ac => "Battery · AC",
            Some(_) => "Battery · DC",
            None => "Battery",
        };
        draw_text(
            hdc,
            src,
            RECT { left: t3.left + s(10), top: t3.top + s(7), right: t3.right - s(8), bottom: t3.top + s(20) },
            theme.muted,
            DT_LEFT,
        );
    }
    let (bat_main, bat_sub) = match &snap.battery {
        Some(b) => {
            let main = format!("{}%", b.percent);
            let w_part = b
                .rate_watts
                .map(|w| format!("{w:+.1}W"))
                .unwrap_or_default();
            let wear_part = b
                .wear_percent
                .map(|p| format!("W:{p:.0}%"))
                .unwrap_or_default();
            let sub = [w_part, wear_part]
                .into_iter()
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            (main, if sub.is_empty() { "OK".to_string() } else { sub })
        }
        None => ("n/a".to_string(), "No battery".to_string()),
    };
    {
        let _f = unsafe { SelectGuard::select(hdc, font_metric.0) };
        draw_text(
            hdc,
            &bat_main,
            RECT { left: t3.left + s(10), top: t3.top + s(21), right: t3.right - s(8), bottom: t3.top + s(46) },
            theme.accent,
            DT_LEFT,
        );
    }
    {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            &bat_sub,
            RECT { left: t3.left + s(10), top: t3.bottom - s(19), right: t3.right - s(8), bottom: t3.bottom - s(5) },
            theme.muted,
            DT_LEFT,
        );
    }
    y += tile_h + s(12);

    // === USER SCENARIO (2x2 cards) ===
    draw_section(y, "USER SCENARIO");
    y += s(18);
    let col_w = (inner_w - gap) / 2;
    let card_h = s(46);
    let cur_mode = snap.ec_telemetry.as_ref().and_then(|t| t.thermal_mode);
    let scenarios = [
        (
            ThermalMode::Performance,
            "High Performance",
            "Max speed & power",
        ),
        (ThermalMode::Balanced, "Balanced", "Everyday work & study"),
        (ThermalMode::Silent, "Silent", "Quiet fan & low noise"),
        (
            ThermalMode::SuperBattery,
            "Super Battery",
            "Maximum battery life",
        ),
    ];
    for (idx, (mode, title, sub)) in scenarios.into_iter().enumerate() {
        let col = (idx % 2) as i32;
        let row = (idx / 2) as i32;
        let left = pad + col * (col_w + gap);
        let top = y + row * (card_h + gap);
        let rect = RECT {
            left,
            top,
            right: left + col_w,
            bottom: top + card_h,
        };
        let action = UiAction::SetThermal(mode);
        let enabled = snap.caps.thermal_mode;
        let active = cur_mode == Some(mode);
        let is_hover = enabled && hover == Some(action);
        let (fill, stroke) = if active {
            (theme.card_active, theme.border_active)
        } else if is_hover {
            (theme.card_hover, theme.border)
        } else {
            (theme.card, theme.border)
        };
        draw_round_box(hdc, rect, s(8), fill, stroke);
        {
            let _f = unsafe { SelectGuard::select(hdc, font_card_title.0) };
            let txt_col = if !enabled {
                theme.muted
            } else if active {
                theme.accent
            } else {
                theme.text
            };
            draw_text(
                hdc,
                title,
                RECT {
                    left: rect.left + s(12),
                    top: rect.top + s(7),
                    right: rect.right - s(10),
                    bottom: rect.top + s(25),
                },
                txt_col,
                DT_LEFT,
            );
        }
        {
            let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
            draw_text(
                hdc,
                sub,
                RECT {
                    left: rect.left + s(12),
                    top: rect.top + s(24),
                    right: rect.right - s(10),
                    bottom: rect.bottom - s(6),
                },
                theme.muted,
                DT_LEFT,
            );
        }
        hits.push(HitRegion {
            rect,
            action,
            enabled,
        });
    }
    y += card_h * 2 + gap * 2;

    // Cooler Boost row
    let cb_rect = RECT {
        left: pad,
        top: y,
        right: width - pad,
        bottom: y + s(34),
    };
    let cb_hover = snap.caps.cooler_boost && hover == Some(UiAction::ToggleCoolerBoost);
    let (cb_fill, cb_stroke) = if cb_on {
        (theme.card_active, theme.danger)
    } else if cb_hover {
        (theme.card_hover, theme.border)
    } else {
        (theme.card, theme.border)
    };
    draw_round_box(hdc, cb_rect, s(8), cb_fill, cb_stroke);
    {
        let _f = unsafe { SelectGuard::select(hdc, font_card_title.0) };
        draw_text(
            hdc,
            if cb_on {
                "Cooler Boost — MAX FAN ON"
            } else {
                "Cooler Boost"
            },
            RECT {
                left: cb_rect.left + s(12),
                top: cb_rect.top,
                right: cb_rect.right - s(60),
                bottom: cb_rect.bottom,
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
    }
    draw_toggle_switch(
        hdc,
        RECT {
            left: cb_rect.right - s(48),
            top: cb_rect.top + s(7),
            right: cb_rect.right - s(10),
            bottom: cb_rect.bottom - s(7),
        },
        cb_on,
        theme.danger,
        theme,
        s(10),
        s(3),
    );
    hits.push(HitRegion {
        rect: cb_rect,
        action: UiAction::ToggleCoolerBoost,
        enabled: snap.caps.cooler_boost,
    });
    y += s(34) + s(12);

    // === BATTERY MASTER (3 cards) ===
    draw_section(y, "BATTERY MASTER");
    y += s(18);
    let b_w = (inner_w - gap * 2) / 3;
    let b_h = s(50);
    let cur_limit = snap.ec_telemetry.as_ref().and_then(|t| t.charge_limit);
    let battery_modes = [
        (ChargeLimit::Full100, "100%", "Best for Mobility"),
        (ChargeLimit::Balanced80, "80%", "Balanced"),
        (ChargeLimit::BestForBattery60, "60%", "Best for Battery"),
    ];
    for (idx, (limit, pct, label)) in battery_modes.into_iter().enumerate() {
        let left = pad + idx as i32 * (b_w + gap);
        let rect = RECT {
            left,
            top: y,
            right: if idx == 2 { width - pad } else { left + b_w },
            bottom: y + b_h,
        };
        let action = UiAction::SetChargeLimit(limit);
        let enabled = snap.caps.charge_limit;
        let active = cur_limit == Some(limit);
        let is_hover = enabled && hover == Some(action);
        let (fill, stroke) = if active {
            (theme.card_active, theme.border_active)
        } else if is_hover {
            (theme.card_hover, theme.border)
        } else {
            (theme.card, theme.border)
        };
        draw_round_box(hdc, rect, s(8), fill, stroke);
        {
            let _f = unsafe { SelectGuard::select(hdc, font_card_title.0) };
            draw_text(
                hdc,
                pct,
                RECT {
                    left: rect.left + s(6),
                    top: rect.top + s(7),
                    right: rect.right - s(6),
                    bottom: rect.top + s(27),
                },
                if !enabled {
                    theme.muted
                } else if active {
                    theme.accent
                } else {
                    theme.text
                },
                DT_CENTER,
            );
        }
        {
            let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
            draw_text(
                hdc,
                label,
                RECT {
                    left: rect.left + s(4),
                    top: rect.top + s(26),
                    right: rect.right - s(4),
                    bottom: rect.bottom - s(5),
                },
                theme.muted,
                DT_CENTER,
            );
        }
        hits.push(HitRegion {
            rect,
            action,
            enabled,
        });
    }
    y += b_h + s(12);

    // === SYSTEM & DISPLAY (dropdown rows) ===
    draw_section(y, "SYSTEM & DISPLAY");
    y += s(18);
    let row_h = s(30);
    let dd_w = s(154);

    // Row 1: Display Refresh Rate dropdown
    let hz_row = RECT {
        left: pad,
        top: y,
        right: width - pad,
        bottom: y + row_h,
    };
    draw_round_box(hdc, hz_row, s(7), theme.card, theme.border);
    {
        let _f = unsafe { SelectGuard::select(hdc, font_body.0) };
        draw_text(
            hdc,
            "Display Refresh Rate",
            RECT { left: hz_row.left + s(12), top: hz_row.top, right: hz_row.right - dd_w - s(14), bottom: hz_row.bottom },
            theme.text,
            DT_LEFT,
        );
    }
    let hz_dd = RECT {
        left: hz_row.right - dd_w - s(5),
        top: hz_row.top + s(4),
        right: hz_row.right - s(5),
        bottom: hz_row.bottom - s(4),
    };
    let hz_enabled = !snap.supported_hz.is_empty();
    let hz_fill = if hz_enabled && hover == Some(UiAction::OpenRefreshDropdown) {
        theme.card_hover
    } else {
        theme.bg
    };
    draw_round_box(
        hdc,
        hz_dd,
        s(6),
        hz_fill,
        if hz_enabled && hover == Some(UiAction::OpenRefreshDropdown) {
            theme.border_active
        } else {
            theme.border
        },
    );
    let hz_label = snap
        .current_hz
        .map_or_else(|| "n/a".to_string(), |h| format!("{h} Hz"));
    {
        let _f = unsafe { SelectGuard::select(hdc, font_body.0) };
        draw_text(
            hdc,
            &hz_label,
            RECT { left: hz_dd.left + s(10), top: hz_dd.top, right: hz_dd.right - s(22), bottom: hz_dd.bottom },
            if hz_enabled { theme.text } else { theme.muted },
            DT_LEFT,
        );
        draw_text(
            hdc,
            "▾",
            RECT { left: hz_dd.right - s(22), top: hz_dd.top, right: hz_dd.right - s(6), bottom: hz_dd.bottom },
            theme.muted,
            DT_CENTER,
        );
    }
    hits.push(HitRegion {
        rect: hz_dd,
        action: UiAction::OpenRefreshDropdown,
        enabled: hz_enabled,
    });
    y += row_h + s(5);

    // Row 2: CPU Turbo Boost dropdown
    let boost_row = RECT {
        left: pad,
        top: y,
        right: width - pad,
        bottom: y + row_h,
    };
    draw_round_box(hdc, boost_row, s(7), theme.card, theme.border);
    {
        let _f = unsafe { SelectGuard::select(hdc, font_body.0) };
        draw_text(
            hdc,
            "CPU Turbo Boost",
            RECT { left: boost_row.left + s(12), top: boost_row.top, right: boost_row.right - dd_w - s(14), bottom: boost_row.bottom },
            theme.text,
            DT_LEFT,
        );
    }
    let boost_dd = RECT {
        left: boost_row.right - dd_w - s(5),
        top: boost_row.top + s(4),
        right: boost_row.right - s(5),
        bottom: boost_row.bottom - s(4),
    };
    let boost_enabled = snap.cpu_boost.is_some();
    let boost_hover = boost_enabled && hover == Some(UiAction::OpenBoostDropdown);
    draw_round_box(
        hdc,
        boost_dd,
        s(6),
        if boost_hover { theme.card_hover } else { theme.bg },
        if boost_hover { theme.border_active } else { theme.border },
    );
    let boost_label = match snap.cpu_boost {
        Some(CpuBoostMode::Disabled) => "Disabled",
        Some(CpuBoostMode::Aggressive) => "Aggressive",
        Some(CpuBoostMode::EfficientAggressive) => "Efficient Aggr.",
        None => "n/a",
    };
    {
        let _f = unsafe { SelectGuard::select(hdc, font_body.0) };
        draw_text(
            hdc,
            boost_label,
            RECT { left: boost_dd.left + s(10), top: boost_dd.top, right: boost_dd.right - s(22), bottom: boost_dd.bottom },
            if boost_enabled { theme.text } else { theme.muted },
            DT_LEFT,
        );
        draw_text(
            hdc,
            "▾",
            RECT { left: boost_dd.right - s(22), top: boost_dd.top, right: boost_dd.right - s(6), bottom: boost_dd.bottom },
            theme.muted,
            DT_CENTER,
        );
    }
    hits.push(HitRegion {
        rect: boost_dd,
        action: UiAction::OpenBoostDropdown,
        enabled: boost_enabled,
    });
    y += row_h + s(5);

    // Row 3: Auto AC / Battery Switch
    let auto_row = RECT {
        left: pad,
        top: y,
        right: width - pad,
        bottom: y + row_h,
    };
    let auto_hover = hover == Some(UiAction::ToggleAutoSwitch);
    draw_round_box(
        hdc,
        auto_row,
        s(7),
        if auto_hover { theme.card_hover } else { theme.card },
        theme.border,
    );
    {
        let _f = unsafe { SelectGuard::select(hdc, font_body.0) };
        draw_text(
            hdc,
            "Auto AC / Battery Profile",
            RECT { left: auto_row.left + s(12), top: auto_row.top, right: auto_row.right - s(56), bottom: auto_row.bottom },
            theme.text,
            DT_LEFT,
        );
    }
    draw_toggle_switch(
        hdc,
        RECT {
            left: auto_row.right - s(48),
            top: auto_row.top + s(6),
            right: auto_row.right - s(10),
            bottom: auto_row.bottom - s(6),
        },
        snap.auto_switch,
        theme.accent,
        theme,
        s(9),
        s(3),
    );
    hits.push(HitRegion {
        rect: auto_row,
        action: UiAction::ToggleAutoSwitch,
        enabled: true,
    });
    y += row_h + s(10);

    // Optional status note
    if let Some(note) = &snap.status_note {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            note,
            RECT {
                left: pad + s(2),
                top: y,
                right: width - pad,
                bottom: y + s(16),
            },
            theme.warn_text,
            DT_LEFT,
        );
        y += s(20);
    }

    // Footer separator + buttons
    fill_rect(
        hdc,
        RECT {
            left: pad,
            top: y,
            right: width - pad,
            bottom: y + 1,
        },
        theme.border,
    );
    y += s(8);
    let foot_h = s(28);
    let auto_start_rect = RECT {
        left: pad,
        top: y,
        right: pad + s(188),
        bottom: y + foot_h,
    };
    let as_active = snap.autostart_enabled;
    let as_hover = hover == Some(UiAction::ToggleAutostart);
    draw_round_box(
        hdc,
        auto_start_rect,
        s(7),
        if as_active {
            theme.card_active
        } else if as_hover {
            theme.card_hover
        } else {
            theme.card
        },
        if as_active {
            theme.border_active
        } else {
            theme.border
        },
    );
    {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            if as_active {
                "✓ Start with Windows (No UAC)"
            } else {
                "Start with Windows (No UAC)"
            },
            auto_start_rect,
            if as_active { theme.accent } else { theme.text },
            DT_CENTER,
        );
    }
    hits.push(HitRegion {
        rect: auto_start_rect,
        action: UiAction::ToggleAutostart,
        enabled: true,
    });

    let exit_rect = RECT {
        left: width - pad - s(72),
        top: y,
        right: width - pad,
        bottom: y + foot_h,
    };
    let exit_hover = hover == Some(UiAction::Exit);
    draw_round_box(
        hdc,
        exit_rect,
        s(7),
        if exit_hover {
            theme.danger
        } else {
            theme.card
        },
        if exit_hover {
            theme.danger
        } else {
            theme.border
        },
    );
    {
        let _f = unsafe { SelectGuard::select(hdc, font_small.0) };
        draw_text(
            hdc,
            "Exit",
            exit_rect,
            if exit_hover {
                rgb(255, 255, 255)
            } else {
                theme.text
            },
            DT_CENTER,
        );
    }
    hits.push(HitRegion {
        rect: exit_rect,
        action: UiAction::Exit,
        enabled: true,
    });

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
    fn positions_popup_inside_work_area_for_bottom_top_left_right_taskbars() {
        let w = 420;
        let h = 568;
        let margin = 12;

        let bottom_work = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let (x, y) = compute_popup_pos(bottom_work, 1800, 1056, w, h, margin);
        assert!(x >= margin && x + w <= 1920 - margin);
        assert_eq!(y, 1032 - h - margin);

        let top_work = WorkArea {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        let (_, y_top) = compute_popup_pos(top_work, 1800, 20, w, h, margin);
        assert_eq!(y_top, 48 + margin);

        let left_work = WorkArea {
            left: 64,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let (x_left, _) = compute_popup_pos(left_work, 30, 1000, w, h, margin);
        assert_eq!(x_left, 64 + margin);

        let right_work = WorkArea {
            left: 0,
            top: 0,
            right: 1856,
            bottom: 1080,
        };
        let (x_right, _) = compute_popup_pos(right_work, 1890, 1000, w, h, margin);
        assert_eq!(x_right, 1856 - w - margin);
    }

    #[test]
    fn scales_dip_to_px_at_100_125_150_200_dpi() {
        assert_eq!(scale_dip(100, 96), 100);
        assert_eq!(scale_dip(100, 120), 125);
        assert_eq!(scale_dip(100, 144), 150);
        assert_eq!(scale_dip(100, 192), 200);
        assert_eq!(scale_dip(420, 120), 525);
    }

    #[test]
    fn temp_bar_ratio_clamps_between_zero_and_one() {
        assert_eq!(temp_bar_ratio(20), 0.0);
        assert_eq!(temp_bar_ratio(30), 0.0);
        assert!((temp_bar_ratio(62) - (32.0 / 65.0)).abs() < 0.001);
        assert_eq!(temp_bar_ratio(95), 1.0);
        assert_eq!(temp_bar_ratio(110), 1.0);
    }
}
