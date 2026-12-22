use std::cell::RefCell;
use std::mem::size_of;
use std::path::PathBuf;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreatePen, CreateSolidBrush, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_PATH_ELLIPSIS,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FW_BOLD, FW_NORMAL,
    FW_SEMIBOLD, FillRect, GetMonitorInfoW, HBRUSH, HDC, HGDIOBJ, HFONT,
    InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MoveToEx,
    PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW,
    ICON_BIG, ICON_SMALL, IDC_ARROW, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW,
    SW_SHOWNORMAL, SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetWindowPos, ShowWindow,
    TranslateMessage, WINDOW_STYLE, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_SETICON, WM_SETTINGCHANGE, WNDCLASSEXW, WS_CAPTION, WS_OVERLAPPED, WS_SYSMENU,
};
use windows::core::w;

use crate::platform::install::{self, APP_EXE_NAME, InstallOptions, StaComGuard};
use crate::ui::popup::{WorkArea, apply_dwm_style, compute_centered_pos, is_dark_mode, scale_dip};
use crate::ui::tray::{self, IconGuard};

const SETUP_WIDTH_DIP: i32 = 540;
const SETUP_HEIGHT_DIP: i32 = 360;
const SETUP_WIN_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0);
const WM_MOUSELEAVE: u32 = 0x02A3;
const VK_ESCAPE: usize = 0x1B;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupOutcome {
    InstalledAndLaunched,
    RunPortable,
    Canceled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupAction {
    Browse,
    ToggleShortcut,
    ToggleAutostart,
    Install,
    RunPortable,
}

#[derive(Debug, Clone, Copy)]
struct SetupHit {
    rect: RECT,
    action: SetupAction,
}

struct SetupState {
    hwnd: HWND,
    install_dir: PathBuf,
    create_desktop_shortcut: bool,
    start_with_windows: bool,
    error_note: Option<String>,
    hits: Vec<SetupHit>,
    hover: Option<SetupAction>,
    tracking_mouse: bool,
    outcome: SetupOutcome,
}

thread_local! {
    static SETUP_STATE: RefCell<Option<SetupState>> = const { RefCell::new(None) };
    static SETUP_ICON: RefCell<Option<IconGuard>> = const { RefCell::new(None) };
    static SETUP_OUTCOME: RefCell<SetupOutcome> = const { RefCell::new(SetupOutcome::Canceled) };
}

#[derive(Clone, Copy)]
struct SetupTheme {
    bg: COLORREF,
    header_bg: COLORREF,
    control_bg: COLORREF,
    hover: COLORREF,
    active_bg: COLORREF,
    border: COLORREF,
    text: COLORREF,
    muted: COLORREF,
    accent: COLORREF,
    accent_text: COLORREF,
    danger_bg: COLORREF,
    danger_text: COLORREF,
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

fn setup_theme(dark: bool) -> SetupTheme {
    if dark {
        SetupTheme {
            bg: rgb(20, 23, 29),
            header_bg: rgb(15, 18, 23),
            control_bg: rgb(27, 31, 39),
            hover: rgb(35, 41, 51),
            active_bg: rgb(23, 44, 62),
            border: rgb(46, 53, 66),
            text: rgb(238, 242, 247),
            muted: rgb(138, 149, 166),
            accent: rgb(72, 182, 255),
            accent_text: rgb(11, 17, 24),
            danger_bg: rgb(66, 28, 32),
            danger_text: rgb(252, 146, 146),
        }
    } else {
        SetupTheme {
            bg: rgb(255, 255, 255),
            header_bg: rgb(244, 246, 250),
            control_bg: rgb(255, 255, 255),
            hover: rgb(233, 238, 246),
            active_bg: rgb(222, 238, 255),
            border: rgb(210, 217, 228),
            text: rgb(20, 24, 32),
            muted: rgb(98, 109, 125),
            accent: rgb(0, 103, 192),
            accent_text: rgb(255, 255, 255),
            danger_bg: rgb(252, 226, 226),
            danger_text: rgb(164, 28, 28),
        }
    }
}

struct GdiGuard(HGDIOBJ);
impl Drop for GdiGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct DcGuard(HDC);
impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct SelGuard {
    hdc: HDC,
    prev: HGDIOBJ,
}

impl SelGuard {
    unsafe fn select(hdc: HDC, obj: HGDIOBJ) -> Self {
        Self {
            hdc,
            prev: unsafe { SelectObject(hdc, obj) },
        }
    }
}

impl Drop for SelGuard {
    fn drop(&mut self) {
        if !self.prev.is_invalid() {
            unsafe {
                let _ = SelectObject(self.hdc, self.prev);
            }
        }
    }
}

#[inline(never)]
fn make_font(height_px: i32, weight: i32) -> GdiGuard {
    let f: HFONT = unsafe {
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
    GdiGuard(f.into())
}

#[inline(never)]
fn fill_rect(hdc: HDC, rect: RECT, color: COLORREF) {
    let brush = GdiGuard(unsafe { CreateSolidBrush(color) }.into());
    unsafe {
        let _ = FillRect(hdc, &rect, HBRUSH(brush.0.0));
    }
}

#[inline(never)]
fn round_box(hdc: HDC, rect: RECT, radius: i32, fill: COLORREF, stroke: COLORREF) {
    let brush = GdiGuard(unsafe { CreateSolidBrush(fill) }.into());
    let pen = GdiGuard(unsafe { CreatePen(PS_SOLID, 1, stroke) }.into());
    let _sb = unsafe { SelGuard::select(hdc, brush.0) };
    let _sp = unsafe { SelGuard::select(hdc, pen.0) };
    let _ = unsafe { RoundRect(hdc, rect.left, rect.top, rect.right, rect.bottom, radius, radius) };
}

#[inline(never)]
fn draw_text_fmt(
    hdc: HDC,
    font: &GdiGuard,
    text: &str,
    mut rect: RECT,
    color: COLORREF,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    let _sf = unsafe { SelGuard::select(hdc, font.0) };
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

#[inline(never)]
fn draw_checkbox(
    hdc: HDC,
    rect: RECT,
    checked: bool,
    hovered: bool,
    theme: SetupTheme,
    radius: i32,
) {
    let fill = if checked {
        theme.accent
    } else if hovered {
        theme.hover
    } else {
        theme.control_bg
    };
    let stroke = if checked || hovered {
        theme.accent
    } else {
        theme.border
    };
    round_box(hdc, rect, radius, fill, stroke);
    if checked {
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let pen = GdiGuard(unsafe { CreatePen(PS_SOLID, 2, theme.accent_text) }.into());
        let _sp = unsafe { SelGuard::select(hdc, pen.0) };
        let x1 = rect.left + w / 4;
        let y1 = rect.top + h / 2;
        let x2 = rect.left + (w * 7) / 16;
        let y2 = rect.top + (h * 3) / 4;
        let x3 = rect.left + (w * 3) / 4;
        let y3 = rect.top + h / 4;
        unsafe {
            let _ = MoveToEx(hdc, x1, y1, None);
            let _ = LineTo(hdc, x2, y2);
            let _ = LineTo(hdc, x3, y3);
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn paint_setup(
    hdc_target: HDC,
    width: i32,
    height: i32,
    dpi: u32,
    install_dir: &str,
    create_shortcut: bool,
    start_with_windows: bool,
    error_note: Option<&str>,
    hover: Option<SetupAction>,
) -> Vec<SetupHit> {
    let s = |d: i32| scale_dip(d, dpi);
    let theme = setup_theme(is_dark_mode());
    let mut hits = Vec::new();

    let mem_dc = DcGuard(unsafe { CreateCompatibleDC(Some(hdc_target)) });
    let bmp = GdiGuard(unsafe { CreateCompatibleBitmap(hdc_target, width, height) }.into());
    let _sel = unsafe { SelGuard::select(mem_dc.0, bmp.0) };
    let hdc = mem_dc.0;
    unsafe {
        let _ = SetBkMode(hdc, TRANSPARENT);
    }

    let font_brand = make_font(s(17), FW_BOLD.0 as i32);
    let font_section = make_font(s(9), FW_BOLD.0 as i32);
    let font_title = make_font(s(12), FW_SEMIBOLD.0 as i32);
    let font_body = make_font(s(11), FW_NORMAL.0 as i32);
    let font_small = make_font(s(10), FW_NORMAL.0 as i32);

    // Background + header band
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
    let header_h = s(76);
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
            top: header_h,
            right: width,
            bottom: header_h + 1,
        },
        theme.border,
    );

    let pad = s(24);
    fill_rect(
        hdc,
        RECT {
            left: pad,
            top: s(20),
            right: pad + s(4),
            bottom: s(54),
        },
        theme.accent,
    );
    draw_text_fmt(
        hdc,
        &font_brand,
        "MSI Center Lite Setup",
        RECT {
            left: pad + s(14),
            top: s(16),
            right: width - pad,
            bottom: s(40),
        },
        theme.text,
        DT_LEFT,
    );
    draw_text_fmt(
        hdc,
        &font_small,
        "Choose any drive or folder to install the app",
        RECT {
            left: pad + s(14),
            top: s(40),
            right: width - pad,
            bottom: s(58),
        },
        theme.muted,
        DT_LEFT,
    );

    let mut y = header_h + s(20);
    draw_text_fmt(
        hdc,
        &font_section,
        "INSTALL LOCATION",
        RECT {
            left: pad,
            top: y,
            right: width - pad,
            bottom: y + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    y += s(20);

    let browse_w = s(96);
    let box_h = s(34);
    let path_rect = RECT {
        left: pad,
        top: y,
        right: width - pad - browse_w - s(8),
        bottom: y + box_h,
    };
    round_box(hdc, path_rect, s(6), theme.control_bg, theme.border);
    draw_text_fmt(
        hdc,
        &font_body,
        install_dir,
        RECT {
            left: path_rect.left + s(10),
            top: path_rect.top,
            right: path_rect.right - s(10),
            bottom: path_rect.bottom,
        },
        theme.text,
        DT_LEFT | DT_PATH_ELLIPSIS,
    );

    let browse_rect = RECT {
        left: path_rect.right + s(8),
        top: y,
        right: width - pad,
        bottom: y + box_h,
    };
    let browse_hover = hover == Some(SetupAction::Browse);
    round_box(
        hdc,
        browse_rect,
        s(6),
        if browse_hover {
            theme.hover
        } else {
            theme.control_bg
        },
        if browse_hover {
            theme.accent
        } else {
            theme.border
        },
    );
    draw_text_fmt(
        hdc,
        &font_small,
        "Browse...",
        browse_rect,
        theme.text,
        DT_CENTER,
    );
    hits.push(SetupHit {
        rect: browse_rect,
        action: SetupAction::Browse,
    });
    y += box_h + s(6);

    let trimmed = install_dir.trim_end_matches('\\');
    let saved_as = format!("Saved as: {trimmed}\\{APP_EXE_NAME}");
    draw_text_fmt(
        hdc,
        &font_small,
        &saved_as,
        RECT {
            left: pad,
            top: y,
            right: width - pad,
            bottom: y + s(16),
        },
        theme.muted,
        DT_LEFT | DT_PATH_ELLIPSIS,
    );
    y += s(30);

    draw_text_fmt(
        hdc,
        &font_section,
        "OPTIONS",
        RECT {
            left: pad,
            top: y,
            right: width - pad,
            bottom: y + s(14),
        },
        theme.muted,
        DT_LEFT,
    );
    y += s(20);

    let options = [
        (
            SetupAction::ToggleShortcut,
            create_shortcut,
            "Create Desktop shortcut",
            "Adds MSI Center Lite.lnk to your Desktop",
        ),
        (
            SetupAction::ToggleAutostart,
            start_with_windows,
            "Start with Windows",
            "Launches minimized to system tray on logon (Admin)",
        ),
    ];
    for (action, checked, title, sub) in options {
        let row_rect = RECT {
            left: pad - s(6),
            top: y,
            right: width - pad + s(6),
            bottom: y + s(38),
        };
        let is_hover = hover == Some(action);
        if is_hover {
            round_box(hdc, row_rect, s(6), theme.hover, theme.hover);
        }
        let cb_rect = RECT {
            left: pad,
            top: y + s(10),
            right: pad + s(18),
            bottom: y + s(28),
        };
        draw_checkbox(hdc, cb_rect, checked, is_hover, theme, s(4));
        draw_text_fmt(
            hdc,
            &font_title,
            title,
            RECT {
                left: cb_rect.right + s(12),
                top: y + s(2),
                right: width - pad,
                bottom: y + s(20),
            },
            theme.text,
            DT_LEFT,
        );
        draw_text_fmt(
            hdc,
            &font_small,
            sub,
            RECT {
                left: cb_rect.right + s(12),
                top: y + s(20),
                right: width - pad,
                bottom: y + s(36),
            },
            theme.muted,
            DT_LEFT,
        );
        hits.push(SetupHit {
            rect: row_rect,
            action,
        });
        y += s(44);
    }

    if let Some(err) = error_note {
        let err_rect = RECT {
            left: pad,
            top: height - s(92),
            right: width - pad,
            bottom: height - s(66),
        };
        round_box(hdc, err_rect, s(5), theme.danger_bg, theme.danger_bg);
        draw_text_fmt(
            hdc,
            &font_small,
            err,
            RECT {
                left: err_rect.left + s(10),
                top: err_rect.top,
                right: err_rect.right - s(10),
                bottom: err_rect.bottom,
            },
            theme.danger_text,
            DT_LEFT | DT_PATH_ELLIPSIS,
        );
    }

    let foot_y = height - s(56);
    fill_rect(
        hdc,
        RECT {
            left: 0,
            top: foot_y,
            right: width,
            bottom: foot_y + 1,
        },
        theme.border,
    );

    let btn_h = s(32);
    let btn_y = foot_y + s(12);
    let install_w = s(148);
    let portable_w = s(118);

    let install_rect = RECT {
        left: width - pad - install_w,
        top: btn_y,
        right: width - pad,
        bottom: btn_y + btn_h,
    };
    let install_hover = hover == Some(SetupAction::Install);
    round_box(
        hdc,
        install_rect,
        s(6),
        if install_hover {
            theme.active_bg
        } else {
            theme.accent
        },
        theme.accent,
    );
    draw_text_fmt(
        hdc,
        &font_title,
        "Install & Launch",
        install_rect,
        if install_hover {
            theme.accent
        } else {
            theme.accent_text
        },
        DT_CENTER,
    );
    hits.push(SetupHit {
        rect: install_rect,
        action: SetupAction::Install,
    });

    let portable_rect = RECT {
        left: install_rect.left - s(10) - portable_w,
        top: btn_y,
        right: install_rect.left - s(10),
        bottom: btn_y + btn_h,
    };
    let portable_hover = hover == Some(SetupAction::RunPortable);
    round_box(
        hdc,
        portable_rect,
        s(6),
        if portable_hover {
            theme.hover
        } else {
            theme.control_bg
        },
        if portable_hover {
            theme.accent
        } else {
            theme.border
        },
    );
    draw_text_fmt(
        hdc,
        &font_small,
        "Run Portable",
        portable_rect,
        theme.text,
        DT_CENTER,
    );
    hits.push(SetupHit {
        rect: portable_rect,
        action: SetupAction::RunPortable,
    });

    draw_text_fmt(
        hdc,
        &font_small,
        &format!("v{}", env!("CARGO_PKG_VERSION")),
        RECT {
            left: pad,
            top: btn_y,
            right: portable_rect.left - s(12),
            bottom: btn_y + btn_h,
        },
        theme.muted,
        DT_LEFT,
    );

    let _ = unsafe { BitBlt(hdc_target, 0, 0, width, height, Some(hdc), 0, 0, SRCCOPY) };
    hits
}

fn hit_test(hits: &[SetupHit], x: i32, y: i32) -> Option<SetupAction> {
    hits.iter()
        .find(|h| x >= h.rect.left && x < h.rect.right && y >= h.rect.top && y < h.rect.bottom)
        .map(|h| h.action)
}

fn handle_setup_action(action: SetupAction) {
    match action {
        SetupAction::Browse => {
            let info = SETUP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().map(|st| (st.hwnd, st.install_dir.clone())))
            });
            let Some((hwnd, current_dir)) = info else {
                return;
            };
            if let Some(new_dir) = install::pick_install_folder(hwnd, &current_dir) {
                SETUP_STATE.with(|cell| {
                    if let Ok(mut opt) = cell.try_borrow_mut()
                        && let Some(st) = opt.as_mut()
                    {
                        st.install_dir = new_dir;
                        st.error_note = None;
                    }
                });
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
        }
        SetupAction::ToggleShortcut => {
            let hwnd = SETUP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                st.create_desktop_shortcut = !st.create_desktop_shortcut;
                Some(st.hwnd)
            });
            if let Some(h) = hwnd {
                let _ = unsafe { InvalidateRect(Some(h), None, false) };
            }
        }
        SetupAction::ToggleAutostart => {
            let hwnd = SETUP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                st.start_with_windows = !st.start_with_windows;
                Some(st.hwnd)
            });
            if let Some(h) = hwnd {
                let _ = unsafe { InvalidateRect(Some(h), None, false) };
            }
        }
        SetupAction::Install => {
            let info = SETUP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref().map(|st| {
                        (
                            st.hwnd,
                            InstallOptions {
                                install_dir: st.install_dir.clone(),
                                create_desktop_shortcut: st.create_desktop_shortcut,
                                start_with_windows: st.start_with_windows,
                            },
                        )
                    })
                })
            });
            let Some((hwnd, opts)) = info else {
                return;
            };
            let result =
                install::perform_install(&opts).and_then(|exe| install::launch_installed_exe(&exe));
            match result {
                Ok(()) => {
                    SETUP_STATE.with(|cell| {
                        if let Ok(mut opt) = cell.try_borrow_mut()
                            && let Some(st) = opt.as_mut()
                        {
                            st.outcome = SetupOutcome::InstalledAndLaunched;
                        }
                    });
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                Err(msg) => {
                    SETUP_STATE.with(|cell| {
                        if let Ok(mut opt) = cell.try_borrow_mut()
                            && let Some(st) = opt.as_mut()
                        {
                            st.error_note = Some(msg);
                        }
                    });
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
            }
        }
        SetupAction::RunPortable => {
            let hwnd = SETUP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                st.outcome = SetupOutcome::RunPortable;
                Some(st.hwnd)
            });
            if let Some(h) = hwnd {
                let _ = unsafe { DestroyWindow(h) };
            }
        }
    }
}

unsafe extern "system" fn setup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut rc) };
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);

            let snapshot = SETUP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref().map(|st| {
                        (
                            st.install_dir.to_string_lossy().into_owned(),
                            st.create_desktop_shortcut,
                            st.start_with_windows,
                            st.error_note.clone(),
                            st.hover,
                        )
                    })
                })
            });
            if let Some((dir, shortcut, autostart, err, hover)) = snapshot {
                let hits = paint_setup(
                    hdc,
                    rc.right,
                    rc.bottom,
                    dpi,
                    &dir,
                    shortcut,
                    autostart,
                    err.as_deref(),
                    hover,
                );
                SETUP_STATE.with(|cell| {
                    if let Ok(mut opt) = cell.try_borrow_mut()
                        && let Some(st) = opt.as_mut()
                    {
                        st.hits = hits;
                    }
                });
            }
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let (changed, need_track) = SETUP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return (false, false);
                };
                let Some(st) = opt.as_mut() else {
                    return (false, false);
                };
                let next = hit_test(&st.hits, x, y);
                let changed = next != st.hover;
                st.hover = next;
                let need_track = !st.tracking_mouse;
                st.tracking_mouse = true;
                (changed, need_track)
            });
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = unsafe { TrackMouseEvent(&mut tme) };
            }
            if changed {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let changed = SETUP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = opt.as_mut() else {
                    return false;
                };
                st.tracking_mouse = false;
                st.hover.take().is_some()
            });
            if changed {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let action = SETUP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().and_then(|st| hit_test(&st.hits, x, y)))
            });
            if let Some(act) = action {
                handle_setup_action(act);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            apply_dwm_style(hwnd, is_dark_mode());
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let outcome = SETUP_STATE
                .with(|cell| cell.borrow_mut().take().map(|st| st.outcome))
                .unwrap_or(SetupOutcome::Canceled);
            SETUP_OUTCOME.with(|cell| *cell.borrow_mut() = outcome);
            let _icon = SETUP_ICON.with(|cell| cell.borrow_mut().take());
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub fn run_setup_wizard(saved_install_dir: Option<&str>) -> Result<SetupOutcome, String> {
    let _com = StaComGuard::init();
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let hmod = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinst = HINSTANCE(hmod.0);
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.ok();

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(setup_wnd_proc),
        hInstance: hinst,
        hCursor: cursor.unwrap_or_default(),
        lpszClassName: w!("MsiCenterLiteSetup"),
        ..Default::default()
    };
    unsafe {
        RegisterClassExW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("MsiCenterLiteSetup"),
            w!("MSI Center Lite Setup"),
            SETUP_WIN_STYLE,
            0,
            0,
            SETUP_WIDTH_DIP,
            SETUP_HEIGHT_DIP,
            None,
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(setup): {e}"))?;

    let icon = tray::create_tray_icon();
    unsafe {
        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(icon.0.0 as isize)),
        );
        let _ = SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(icon.0.0 as isize)),
        );
    }
    SETUP_ICON.with(|cell| *cell.borrow_mut() = Some(icon));
    SETUP_OUTCOME.with(|cell| *cell.borrow_mut() = SetupOutcome::Canceled);

    let initial_dir = install::default_install_dir(saved_install_dir);
    SETUP_STATE.with(|cell| {
        *cell.borrow_mut() = Some(SetupState {
            hwnd,
            install_dir: initial_dir,
            create_desktop_shortcut: true,
            start_with_windows: true,
            error_note: None,
            hits: Vec::new(),
            hover: None,
            tracking_mouse: false,
            outcome: SetupOutcome::Canceled,
        });
    });

    apply_dwm_style(hwnd, is_dark_mode());

    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: scale_dip(SETUP_WIDTH_DIP, dpi),
        bottom: scale_dip(SETUP_HEIGHT_DIP, dpi),
    };
    let _ = unsafe { AdjustWindowRectExForDpi(&mut rc, SETUP_WIN_STYLE, false, Default::default(), dpi) };
    let outer_w = rc.right - rc.left;
    let outer_h = rc.bottom - rc.top;

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let mon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let work = if unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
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
    };
    let (x, y) = compute_centered_pos(work, outer_w, outer_h);
    let _ = unsafe { SetWindowPos(hwnd, None, x, y, outer_w, outer_h, SWP_NOZORDER) };
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNORMAL) };
    let _ = unsafe { SetForegroundWindow(hwnd) };
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }

    Ok(SETUP_OUTCOME.with(|cell| *cell.borrow()))
}
