use std::mem::size_of;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    HICON, HMENU, ICONINFO, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LoadIconW, LoadImageW,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenu,
    WM_NULL,
};
use windows::core::{HSTRING, PCWSTR, w};

pub const WM_TRAYICON: u32 = 0x8000 + 1;
pub const CMD_OPEN: usize = 1001;
pub const CMD_AUTOSTART: usize = 1002;
pub const CMD_ELEVATE: usize = 1003;
pub const CMD_EXIT: usize = 1004;

pub struct IconGuard {
    pub handle: HICON,
    owned: bool,
}

impl IconGuard {
    fn owned(handle: HICON) -> Self {
        Self {
            handle,
            owned: true,
        }
    }

    fn shared(handle: HICON) -> Self {
        Self {
            handle,
            owned: false,
        }
    }
}

impl Drop for IconGuard {
    fn drop(&mut self) {
        if self.owned && !self.handle.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.handle);
            }
        }
    }
}

struct BitmapGuard(HGDIOBJ);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

struct MenuGuard(HMENU);

impl Drop for MenuGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
}

/// Loads the embedded Win32 icon resource (ID 1 from app.rc), falling back to a procedural badge.
pub fn create_tray_icon() -> IconGuard {
    if let Ok(hmod) = unsafe { GetModuleHandleW(None) }
        && let Ok(handle) = unsafe {
            LoadImageW(
                Some(HINSTANCE(hmod.0)),
                PCWSTR(std::ptr::without_provenance::<u16>(1)),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE,
            )
        }
        && !handle.is_invalid()
    {
        return IconGuard::owned(HICON(handle.0));
    }

    const SIZE: usize = 32;
    let mut pixels = vec![0u32; SIZE * SIZE];
    for y in 0..SIZE {
        for x in 0..SIZE {
            // Rounded square badge
            let in_box = (2..SIZE - 2).contains(&x) && (2..SIZE - 2).contains(&y);
            let corner = (x == 2 || x == SIZE - 3) && (y == 2 || y == SIZE - 3);
            if in_box && !corner {
                // Dark slate background with MSI-style cyan/blue accent bar and simple "M" shape.
                let is_border = x == 2 || x == SIZE - 3 || y == 2 || y == SIZE - 3;
                let is_bar = (24..=26).contains(&y) && (6..26).contains(&x);
                let is_m = (8..21).contains(&y)
                    && ((8..=10).contains(&x)
                        || (21..=23).contains(&x)
                        || ((10..=16).contains(&y)
                            && (x == 11 + (y - 10) / 2 || x == 20 - (y - 10) / 2)));
                pixels[y * SIZE + x] = if is_bar {
                    0xFF60_CDFF
                } else if is_m {
                    0xFFF3_F3F3
                } else if is_border {
                    0xFF55_6070
                } else {
                    0xFF1F_242D
                };
            }
        }
    }
    let mask = [0u8; (SIZE / 8) * SIZE];

    let hbm_color = BitmapGuard(
        unsafe {
            CreateBitmap(
                SIZE as i32,
                SIZE as i32,
                1,
                32,
                Some(pixels.as_ptr().cast()),
            )
        }
        .into(),
    );
    let hbm_mask = BitmapGuard(
        unsafe {
            CreateBitmap(
                SIZE as i32,
                SIZE as i32,
                1,
                1,
                Some(mask.as_ptr().cast()),
            )
        }
        .into(),
    );

    if !hbm_color.0.is_invalid() && !hbm_mask.0.is_invalid() {
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: windows::Win32::Graphics::Gdi::HBITMAP(hbm_mask.0.0),
            hbmColor: windows::Win32::Graphics::Gdi::HBITMAP(hbm_color.0.0),
        };
        if let Ok(icon) = unsafe { CreateIconIndirect(&info) } {
            return IconGuard::owned(icon);
        }
    }

    let fallback = unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default();
    IconGuard::shared(fallback)
}

fn fill_tip(buf: &mut [u16; 128], tip: &str) {
    buf.fill(0);
    for (dst, ch) in buf.iter_mut().take(127).zip(tip.encode_utf16()) {
        *dst = ch;
    }
}

pub struct TrayIcon {
    hwnd: HWND,
    icon: IconGuard,
    tip: String,
}

impl TrayIcon {
    pub fn add(hwnd: HWND, tip: &str) -> Self {
        let icon = create_tray_icon();
        let tray = Self {
            hwnd,
            icon,
            tip: tip.to_string(),
        };
        tray.send(NIM_ADD);
        tray
    }

    pub fn recreate(&self) {
        self.send(NIM_ADD);
    }

    pub fn set_tooltip(&mut self, tip: &str) {
        if self.tip != tip {
            self.tip = tip.to_string();
            self.send(NIM_MODIFY);
        }
    }

    fn send(&self, msg: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: self.icon.handle,
            ..Default::default()
        };
        fill_tip(&mut nid.szTip, &self.tip);
        let _ = unsafe { Shell_NotifyIconW(msg, &nid) };
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        };
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }
}

pub fn show_context_menu(hwnd: HWND, is_elevated: bool, autostart: bool) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let guard = MenuGuard(menu);

    unsafe {
        let _ = AppendMenuW(guard.0, MF_STRING, CMD_OPEN, w!("Open MSI Center Lite"));
        let auto_flags = if autostart {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(guard.0, auto_flags, CMD_AUTOSTART, w!("Start with Windows"));
        if !is_elevated {
            let _ = AppendMenuW(guard.0, MF_STRING, CMD_ELEVATE, w!("Run as Administrator"));
        }
        let _ = AppendMenuW(guard.0, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(guard.0, MF_STRING, CMD_EXIT, w!("Exit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            guard.0,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// Shows a native popup dropdown menu anchored at `(screen_x, screen_y)` and returns
/// the selected item ID, or `None` if canceled.
pub fn show_dropdown_menu(
    hwnd: HWND,
    screen_x: i32,
    screen_y: i32,
    items: &[(usize, String, bool)],
) -> Option<usize> {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return None;
    };
    let guard = MenuGuard(menu);

    for (id, label, checked) in items {
        let flags = if *checked {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let wide = HSTRING::from(label.as_str());
        let _ = unsafe { AppendMenuW(guard.0, flags, *id, &wide) };
    }

    let _ = unsafe { SetForegroundWindow(hwnd) };
    let cmd = unsafe {
        TrackPopupMenu(
            guard.0,
            TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            screen_x,
            screen_y,
            None,
            hwnd,
            None,
        )
    };
    let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    (cmd.0 > 0).then_some(cmd.0 as usize)
}
