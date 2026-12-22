use std::mem::size_of;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreatePen, DC_BRUSH, DC_PEN, DRAW_TEXT_FORMAT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FillRect, GetMonitorInfoW,
    GetStockObject, HBRUSH, HDC, HGDIOBJ, HFONT, LineTo, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MonitorFromRect, MoveToEx, PS_DOT, RoundRect, SelectObject, SetDCBrushColor,
    SetDCPenColor, SetTextColor,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
};
use windows::core::w;

pub const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: COLORREF,
    pub sidebar: COLORREF,
    pub control_bg: COLORREF,
    pub hover: COLORREF,
    pub active_bg: COLORREF,
    pub border: COLORREF,
    pub grid: COLORREF,
    pub text: COLORREF,
    pub muted: COLORREF,
    pub accent: COLORREF,
    pub accent_fill: COLORREF,
    pub accent_text: COLORREF,
    pub green: COLORREF,
    pub green_fill: COLORREF,
    pub amber: COLORREF,
    pub amber_fill: COLORREF,
    pub danger: COLORREF,
    pub danger_fill: COLORREF,
    pub track: COLORREF,
    pub warn_bg: COLORREF,
    pub warn_text: COLORREF,
}

pub fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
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

pub fn work_area_for_cursor() -> WorkArea {
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        WorkArea {
            left: mi.rcWork.left,
            top: mi.rcWork.top,
            right: mi.rcWork.right,
            bottom: mi.rcWork.bottom,
        }
    } else {
        WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        }
    }
}

pub fn ensure_window_on_screen(hwnd: HWND, outer_w: i32, outer_h: i32) {
    let mut cur = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut cur) }.is_err() {
        let work = work_area_for_cursor();
        let (x, y) = compute_centered_pos(work, outer_w, outer_h);
        let _ = unsafe { SetWindowPos(hwnd, None, x, y, outer_w, outer_h, SWP_NOZORDER) };
        return;
    }
    let mon = unsafe { MonitorFromRect(&cur, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        let w = mi.rcWork;
        let visible = cur.right > w.left && cur.left < w.right && cur.bottom > w.top && cur.top < w.bottom;
        if visible {
            let _ = unsafe {
                SetWindowPos(hwnd, None, 0, 0, outer_w, outer_h, SWP_NOMOVE | SWP_NOZORDER)
            };
        } else {
            let work = WorkArea {
                left: w.left,
                top: w.top,
                right: w.right,
                bottom: w.bottom,
            };
            let (x, y) = compute_centered_pos(work, outer_w, outer_h);
            let _ = unsafe { SetWindowPos(hwnd, None, x, y, outer_w, outer_h, SWP_NOZORDER) };
        }
    } else {
        let _ = unsafe {
            SetWindowPos(hwnd, None, 0, 0, outer_w, outer_h, SWP_NOMOVE | SWP_NOZORDER)
        };
    }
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

pub fn theme_colors(dark: bool) -> Theme {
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

pub struct GdiObjGuard(pub HGDIOBJ);

impl Drop for GdiObjGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

pub struct MemDcGuard(pub HDC);

impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

pub struct SelectGuard {
    hdc: HDC,
    prev: HGDIOBJ,
}

impl SelectGuard {
    /// # Safety
    /// Caller must pass a valid `hdc` and a GDI object `obj` not currently selected into another DC.
    pub unsafe fn select(hdc: HDC, obj: HGDIOBJ) -> Self {
        Self {
            hdc,
            prev: unsafe { SelectObject(hdc, obj) },
        }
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

#[inline(never)]
pub fn make_font(height_px: i32, weight: i32) -> GdiObjGuard {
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
pub fn fill_rect(hdc: HDC, rect: RECT, color: COLORREF) {
    let brush = unsafe { GetStockObject(DC_BRUSH) };
    unsafe {
        let _ = SetDCBrushColor(hdc, color);
        let _ = FillRect(hdc, &rect, HBRUSH(brush.0));
    }
}

#[inline(never)]
pub fn draw_round_box(hdc: HDC, rect: RECT, radius: i32, fill: COLORREF, stroke: COLORREF) {
    let brush = unsafe { GetStockObject(DC_BRUSH) };
    let pen = unsafe { GetStockObject(DC_PEN) };
    let _sb = unsafe { SelectGuard::select(hdc, brush) };
    let _sp = unsafe { SelectGuard::select(hdc, pen) };
    unsafe {
        let _ = SetDCBrushColor(hdc, fill);
        let _ = SetDCPenColor(hdc, stroke);
        let _ = RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, radius, radius);
    }
}

#[inline(never)]
pub fn draw_line(hdc: HDC, x1: i32, y1: i32, x2: i32, y2: i32, color: COLORREF, dotted: bool) {
    if dotted {
        let pen = GdiObjGuard(unsafe { CreatePen(PS_DOT, 1, color) }.into());
        let _sel = unsafe { SelectGuard::select(hdc, pen.0) };
        unsafe {
            let _ = MoveToEx(hdc, x1, y1, None);
            let _ = LineTo(hdc, x2, y2);
        }
    } else {
        let pen = unsafe { GetStockObject(DC_PEN) };
        let _sel = unsafe { SelectGuard::select(hdc, pen) };
        unsafe {
            let _ = SetDCPenColor(hdc, color);
            let _ = MoveToEx(hdc, x1, y1, None);
            let _ = LineTo(hdc, x2, y2);
        }
    }
}

#[inline(never)]
pub fn draw_text_fmt(
    hdc: HDC,
    font: &GdiObjGuard,
    text: &str,
    mut rect: RECT,
    color: COLORREF,
    flags: DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    let _f = unsafe { SelectGuard::select(hdc, font.0) };
    unsafe {
        let _ = SetTextColor(hdc, color);
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
        );
    }
}
