pub mod popup;
pub mod tray;

use std::cell::RefCell;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE,
    HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, IDC_ARROW, KillTimer, LoadCursorW, MSG, PBT_APMPOWERSTATUSCHANGE, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SW_HIDE, SW_SHOW, SWP_NOZORDER,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WA_INACTIVE,
    WM_ACTIVATE, WM_COMMAND, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::config::{self, AppConfig};
use crate::hardware::msi_wmi::{FallbackHardware, MsiHardware, running_msi_services};
use crate::hardware::{LaptopHardware, ThermalMode};
use crate::platform::power::CpuBoostMode;
use crate::platform::{battery, display, power, startup};
use crate::profile;

use self::popup::{
    HitRegion, POPUP_WIDTH_DIP, UiAction, UiSnapshot, WorkArea, apply_dwm_style,
    compute_popup_pos, hit_test_region, is_dark_mode, paint_popup, popup_height_dip, scale_dip,
};
use self::tray::{CMD_AUTOSTART, CMD_ELEVATE, CMD_EXIT, CMD_OPEN, TrayIcon, WM_TRAYICON};

const TIMER_POLL: usize = 1;
const POLL_INTERVAL_MS: u32 = 2000;
const WM_CLOSE_SELF: u32 = 0x0010;
const WM_MOUSELEAVE: u32 = 0x02A3;
const VK_ESCAPE: usize = 0x1B;
const DEACTIVATE_GRACE: Duration = Duration::from_millis(150);
const REOPEN_SUPPRESS: Duration = Duration::from_millis(250);

fn should_ignore_deactivate(shown_at: Option<Instant>, now: Instant) -> bool {
    shown_at.is_some_and(|t| now.saturating_duration_since(t) < DEACTIVATE_GRACE)
}

fn should_suppress_reopen(hidden_at: Option<Instant>, now: Instant) -> bool {
    hidden_at.is_some_and(|t| now.saturating_duration_since(t) < REOPEN_SUPPRESS)
}

struct MutexGuard(HANDLE);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn acquire_single_instance() -> Option<MutexGuard> {
    let handle = unsafe { CreateMutexW(None, false, w!("Global\\MsiCenterLiteSingleInstance")) }
        .or_else(|_| {
            if unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
                unsafe { CreateMutexW(None, false, w!("Local\\MsiCenterLiteSingleInstance")) }
            } else {
                Err(windows::core::Error::from_thread())
            }
        })
        .ok()?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }
    Some(MutexGuard(handle))
}

struct AppState {
    owner_hwnd: HWND,
    popup_hwnd: HWND,
    taskbar_created_msg: u32,
    hw: Box<dyn LaptopHardware>,
    hw_error: Option<String>,
    is_elevated: bool,
    cfg: AppConfig,
    prev_on_ac: Option<bool>,
    snapshot: UiSnapshot,
    hit_regions: Vec<HitRegion>,
    hover_action: Option<UiAction>,
    tracking_mouse: bool,
    dropdown_open: bool,
    popup_visible: bool,
    shown_at: Option<Instant>,
    hidden_at: Option<Instant>,
}

thread_local! {
    // NEVER hold an APP_STATE borrow across Win32 calls that can dispatch window messages.
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
    // Keep TrayIcon separate so Shell_NotifyIconW never conflicts with APP_STATE borrows.
    static TRAY_ICON: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

impl AppState {
    fn refresh_snapshot(&mut self, note: Option<String>) -> String {
        let bat = battery::read_battery();
        let on_ac = bat.as_ref().is_none_or(|b| b.on_ac);
        let ec_telemetry = self.hw.read_telemetry().ok();
        let cpu_boost = power::get_cpu_boost(on_ac).ok();
        let (current_hz, supported_hz) = match display::current_and_supported_hz() {
            Ok((c, s)) => (Some(c), s),
            Err(_) => (None, Vec::new()),
        };
        let services = running_msi_services();
        let autostart_enabled = startup::is_autostart_enabled();

        let tip = match (&bat, &ec_telemetry) {
            (Some(b), Some(t)) => {
                let temp = t
                    .cpu_temp_c
                    .map_or_else(|| "n/a".to_string(), |c| format!("{c}°C"));
                format!("MSI Center Lite — {}% | {temp}", b.percent)
            }
            (Some(b), None) => format!("MSI Center Lite — {}%", b.percent),
            _ => "MSI Center Lite".to_string(),
        };

        self.snapshot = UiSnapshot {
            is_elevated: self.is_elevated,
            caps: self.hw.capabilities(),
            hw_error: self.hw_error.clone(),
            running_msi_services: services,
            ec_telemetry,
            battery: bat,
            cpu_boost,
            current_hz,
            supported_hz,
            auto_switch: self.cfg.auto_switch_ac_dc,
            autostart_enabled,
            status_note: note,
        };
        tip
    }
}

fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

fn update_tray_tooltip(tip: &str) {
    TRAY_ICON.with(|cell| {
        if let Ok(mut tray_opt) = cell.try_borrow_mut()
            && let Some(tray) = tray_opt.as_mut()
        {
            tray.set_tooltip(tip);
        }
    });
}

fn refresh_state_and_tooltip(note: Option<String>) -> Option<(HWND, bool)> {
    let info = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        let tip = st.refresh_snapshot(note);
        Some((tip, st.popup_hwnd, st.popup_visible))
    })?;
    update_tray_tooltip(&info.0);
    Some((info.1, info.2))
}

fn show_popup_window() {
    let prepared = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        let tip = st.refresh_snapshot(None);
        st.popup_visible = true;
        st.hover_action = None;
        st.shown_at = Some(Instant::now());
        Some((tip, st.popup_hwnd, popup_height_dip(&st.snapshot)))
    });
    let Some((tip, popup_hwnd, height_dip)) = prepared else {
        return;
    };

    update_tray_tooltip(&tip);

    let dpi = unsafe { GetDpiForWindow(popup_hwnd) }.max(96);
    let width = scale_dip(POPUP_WIDTH_DIP, dpi);
    let height = scale_dip(height_dip, dpi);
    let margin = scale_dip(10, dpi);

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

    let (x, y) = compute_popup_pos(work, pt.x, pt.y, width, height, margin);
    apply_dwm_style(popup_hwnd, is_dark_mode());
    let _ = unsafe { SetWindowPos(popup_hwnd, None, x, y, width, height, SWP_NOZORDER) };
    let _ = unsafe { ShowWindow(popup_hwnd, SW_SHOW) };
    let _ = unsafe { SetForegroundWindow(popup_hwnd) };
    let _ = unsafe { InvalidateRect(Some(popup_hwnd), None, false) };
    let _ = unsafe { SetTimer(Some(popup_hwnd), TIMER_POLL, POLL_INTERVAL_MS, None) };
}

fn hide_popup_window(from_deactivate: bool) {
    let hwnd_opt = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        if !st.popup_visible || (from_deactivate && st.dropdown_open) {
            return None;
        }
        if from_deactivate && should_ignore_deactivate(st.shown_at, Instant::now()) {
            return None;
        }
        st.popup_visible = false;
        st.hover_action = None;
        st.tracking_mouse = false;
        st.hidden_at = Some(Instant::now());
        Some(st.popup_hwnd)
    });

    if let Some(popup_hwnd) = hwnd_opt {
        let _ = unsafe { KillTimer(Some(popup_hwnd), TIMER_POLL) };
        let _ = unsafe { ShowWindow(popup_hwnd, SW_HIDE) };
        trim_working_set();
    }
}

fn toggle_popup_window() {
    enum Decision {
        Hide,
        Show,
        Skip,
    }

    let decision = APP_STATE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return Decision::Skip;
        };
        let Some(st) = opt.as_ref() else {
            return Decision::Skip;
        };
        if st.popup_visible {
            Decision::Hide
        } else if should_suppress_reopen(st.hidden_at, Instant::now()) {
            Decision::Skip
        } else {
            Decision::Show
        }
    });

    match decision {
        Decision::Hide => hide_popup_window(false),
        Decision::Show => show_popup_window(),
        Decision::Skip => {}
    }
}

fn handle_power_change() {
    let Some(bat) = battery::read_battery() else {
        return;
    };
    let now_on_ac = bat.on_ac;
    let plan = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        let prev = st.prev_on_ac.replace(now_on_ac);
        let actions = profile::plan_transition(&st.cfg, prev, now_on_ac);
        if let Some(ref a) = actions
            && let Some(mode) = a.thermal_mode
        {
            let _ = st.hw.set_thermal_mode(mode);
        }
        actions
    });

    if let Some(actions) = plan {
        if let Some(boost) = actions.cpu_boost {
            let _ = power::set_cpu_boost(now_on_ac, boost);
        }
        if let Some(hz) = actions.refresh_hz {
            let _ = display::set_refresh_rate(hz);
        }
    }

    if let Some((popup_hwnd, true)) = refresh_state_and_tooltip(None) {
        let _ = unsafe { InvalidateRect(Some(popup_hwnd), None, false) };
    }
}

fn set_dropdown_open(open: bool) {
    APP_STATE.with(|cell| {
        if let Ok(mut opt) = cell.try_borrow_mut()
            && let Some(st) = opt.as_mut()
        {
            st.dropdown_open = open;
        }
    });
}

fn open_refresh_dropdown(anchor_rect: RECT) -> Option<String> {
    let (popup_hwnd, current_hz, supported_hz) = APP_STATE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return None;
        };
        let st = opt.as_ref()?;
        Some((
            st.popup_hwnd,
            st.snapshot.current_hz,
            st.snapshot.supported_hz.clone(),
        ))
    })?;
    if supported_hz.is_empty() {
        return None;
    }

    let mut pt = POINT {
        x: anchor_rect.left,
        y: anchor_rect.bottom + 2,
    };
    let _ = unsafe { ClientToScreen(popup_hwnd, &mut pt) };

    let items: Vec<(usize, String, bool)> = supported_hz
        .iter()
        .enumerate()
        .map(|(i, &hz)| (i + 1, format!("{hz} Hz"), current_hz == Some(hz)))
        .collect();

    set_dropdown_open(true);
    let selected = tray::show_dropdown_menu(popup_hwnd, pt.x, pt.y, &items);
    set_dropdown_open(false);
    let _ = unsafe { SetForegroundWindow(popup_hwnd) };

    if let Some(id) = selected
        && let Some(&hz) = supported_hz.get(id - 1)
    {
        return display::set_refresh_rate(hz).err();
    }
    None
}

fn open_boost_dropdown(anchor_rect: RECT) -> Option<String> {
    let (popup_hwnd, current_boost, on_ac) = APP_STATE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return None;
        };
        let st = opt.as_ref()?;
        let on_ac = st.snapshot.battery.as_ref().is_none_or(|b| b.on_ac);
        Some((st.popup_hwnd, st.snapshot.cpu_boost, on_ac))
    })?;

    let mut pt = POINT {
        x: anchor_rect.left,
        y: anchor_rect.bottom + 2,
    };
    let _ = unsafe { ClientToScreen(popup_hwnd, &mut pt) };

    let modes = [
        (CpuBoostMode::Disabled, "Disabled"),
        (CpuBoostMode::Aggressive, "Aggressive"),
        (CpuBoostMode::EfficientAggressive, "Efficient Aggressive"),
    ];
    let items: Vec<(usize, String, bool)> = modes
        .iter()
        .enumerate()
        .map(|(i, (m, label))| (i + 1, (*label).to_string(), current_boost == Some(*m)))
        .collect();

    set_dropdown_open(true);
    let selected = tray::show_dropdown_menu(popup_hwnd, pt.x, pt.y, &items);
    set_dropdown_open(false);
    let _ = unsafe { SetForegroundWindow(popup_hwnd) };

    if let Some(id) = selected
        && let Some(&(mode, _)) = modes.get(id - 1)
    {
        return power::set_cpu_boost(on_ac, mode).err();
    }
    None
}

fn dispatch_action(action: UiAction, rect: RECT) {
    let mut note = None;
    match action {
        UiAction::CloseToTray => {
            hide_popup_window(false);
            return;
        }
        UiAction::RelaunchAdmin => {
            if let Ok(()) = startup::relaunch_elevated() {
                let owner = APP_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|o| o.as_ref().map(|s| s.owner_hwnd))
                });
                if let Some(hwnd) = owner {
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE_SELF, WPARAM(0), LPARAM(0)) };
                }
                return;
            }
            note = Some("Elevation canceled".to_string());
        }
        UiAction::SetThermal(mode) => {
            note = APP_STATE.with(|cell| {
                let Ok(opt) = cell.try_borrow() else {
                    return None;
                };
                let st = opt.as_ref()?;
                st.hw.set_thermal_mode(mode).err().map(|e| e.to_string())
            });
        }
        UiAction::ToggleCoolerBoost => {
            note = APP_STATE.with(|cell| {
                let Ok(opt) = cell.try_borrow() else {
                    return None;
                };
                let st = opt.as_ref()?;
                let cur = st
                    .snapshot
                    .ec_telemetry
                    .as_ref()
                    .and_then(|t| t.cooler_boost)
                    .unwrap_or(false);
                st.hw.set_cooler_boost(!cur).err().map(|e| e.to_string())
            });
        }
        UiAction::SetChargeLimit(limit) => {
            note = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                match st.hw.set_charge_limit(limit) {
                    Ok(()) => {
                        st.cfg.charge_limit = Some(limit);
                        config::save(&st.cfg).err()
                    }
                    Err(e) => Some(e.to_string()),
                }
            });
        }
        UiAction::OpenRefreshDropdown => {
            note = open_refresh_dropdown(rect);
        }
        UiAction::OpenBoostDropdown => {
            note = open_boost_dropdown(rect);
        }
        UiAction::ToggleAutoSwitch => {
            note = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                st.cfg.auto_switch_ac_dc = !st.cfg.auto_switch_ac_dc;
                if st.cfg.auto_switch_ac_dc {
                    if st.cfg.ac_profile.thermal_mode.is_none() {
                        st.cfg.ac_profile.thermal_mode = Some(ThermalMode::Performance);
                    }
                    if st.cfg.ac_profile.cpu_boost.is_none() {
                        st.cfg.ac_profile.cpu_boost = Some(CpuBoostMode::Aggressive);
                    }
                    if st.cfg.dc_profile.thermal_mode.is_none() {
                        st.cfg.dc_profile.thermal_mode = Some(ThermalMode::SuperBattery);
                    }
                    if st.cfg.dc_profile.cpu_boost.is_none() {
                        st.cfg.dc_profile.cpu_boost = Some(CpuBoostMode::Disabled);
                    }
                }
                config::save(&st.cfg).err()
            });
        }
        UiAction::ToggleAutostart => {
            let target = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().map(|s| !s.snapshot.autostart_enabled))
            });
            if let Some(enable) = target {
                note = startup::set_autostart(enable).err();
            }
        }
        UiAction::Exit => {
            hide_popup_window(false);
            let owner = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().map(|s| s.owner_hwnd))
            });
            if let Some(hwnd) = owner {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE_SELF, WPARAM(0), LPARAM(0)) };
            }
            return;
        }
    }

    if let Some((popup_hwnd, true)) = refresh_state_and_tooltip(note) {
        let _ = unsafe { InvalidateRect(Some(popup_hwnd), None, false) };
    }
}

unsafe extern "system" fn owner_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let taskbar_created = APP_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|o| {
                o.as_ref()
                    .map(|s| s.taskbar_created_msg != 0 && msg == s.taskbar_created_msg)
            })
            .unwrap_or(false)
    });
    if taskbar_created {
        TRAY_ICON.with(|cell| {
            if let Ok(opt) = cell.try_borrow()
                && let Some(tray) = opt.as_ref()
            {
                tray.recreate();
            }
        });
        return LRESULT(0);
    }

    match msg {
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                toggle_popup_window();
            } else if ev == WM_RBUTTONUP {
                let (elevated, autostart) = APP_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|o| {
                            o.as_ref()
                                .map(|s| (s.is_elevated, s.snapshot.autostart_enabled))
                        })
                        .unwrap_or((false, false))
                });
                tray::show_context_menu(hwnd, elevated, autostart);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            let empty = RECT::default();
            match cmd {
                CMD_OPEN => show_popup_window(),
                CMD_AUTOSTART => dispatch_action(UiAction::ToggleAutostart, empty),
                CMD_ELEVATE => dispatch_action(UiAction::RelaunchAdmin, empty),
                CMD_EXIT => dispatch_action(UiAction::Exit, empty),
                _ => {}
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMPOWERSTATUSCHANGE as usize {
                handle_power_change();
            }
            LRESULT(1)
        }
        WM_SETTINGCHANGE => {
            let popup_info = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().map(|s| (s.popup_hwnd, s.popup_visible)))
            });
            if let Some((popup_hwnd, visible)) = popup_info {
                apply_dwm_style(popup_hwnd, is_dark_mode());
                if visible {
                    let _ = unsafe { InvalidateRect(Some(popup_hwnd), None, false) };
                }
            }
            LRESULT(0)
        }
        WM_CLOSE_SELF => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let taken = APP_STATE.with(|cell| cell.borrow_mut().take());
            let _tray = TRAY_ICON.with(|cell| cell.borrow_mut().take());
            if let Some(st) = taken {
                if st.popup_visible {
                    let _ = unsafe { KillTimer(Some(st.popup_hwnd), TIMER_POLL) };
                }
                let _ = unsafe { DestroyWindow(st.popup_hwnd) };
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn popup_wnd_proc(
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

            let data = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().map(|s| (s.snapshot.clone(), s.hover_action)))
            });
            if let Some((snap, hover)) = data {
                let regions = paint_popup(hdc, rc.right, rc.bottom, dpi, &snap, hover);
                APP_STATE.with(|cell| {
                    if let Ok(mut opt) = cell.try_borrow_mut()
                        && let Some(st) = opt.as_mut()
                    {
                        st.hit_regions = regions;
                    }
                });
            }
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let (changed, need_track) = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return (false, false);
                };
                let Some(st) = opt.as_mut() else {
                    return (false, false);
                };
                let new_hover = hit_test_region(&st.hit_regions, x, y).map(|r| r.action);
                let changed = new_hover != st.hover_action;
                st.hover_action = new_hover;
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
            let changed = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return false;
                };
                let Some(st) = opt.as_mut() else {
                    return false;
                };
                st.tracking_mouse = false;
                st.hover_action.take().is_some()
            });
            if changed {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let hit = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().and_then(|s| hit_test_region(&s.hit_regions, x, y)))
            });
            if let Some(region) = hit {
                dispatch_action(region.action, region.rect);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_POLL
                && let Some((popup_hwnd, true)) = refresh_state_and_tooltip(None)
            {
                let _ = unsafe { InvalidateRect(Some(popup_hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == WA_INACTIVE as usize {
                hide_popup_window(true);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE {
                hide_popup_window(false);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub fn run(start_minimized: bool) -> Result<(), String> {
    let Some(_mutex) = acquire_single_instance() else {
        return Ok(());
    };

    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let hmod = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinst = HINSTANCE(hmod.0);
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.ok();

    let owner_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(owner_wnd_proc),
        hInstance: hinst,
        hCursor: cursor.unwrap_or_default(),
        lpszClassName: w!("MsiCenterLiteOwner"),
        ..Default::default()
    };
    let popup_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(popup_wnd_proc),
        hInstance: hinst,
        hCursor: cursor.unwrap_or_default(),
        lpszClassName: w!("MsiCenterLitePopup"),
        ..Default::default()
    };
    unsafe {
        RegisterClassExW(&owner_class);
        RegisterClassExW(&popup_class);
    }

    let owner_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("MsiCenterLiteOwner"),
            w!("MSI Center Lite"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(owner): {e}"))?;

    let popup_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("MsiCenterLitePopup"),
            w!("MSI Center Lite"),
            WS_POPUP,
            0,
            0,
            POPUP_WIDTH_DIP,
            568,
            Some(owner_hwnd),
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(popup): {e}"))?;

    apply_dwm_style(popup_hwnd, is_dark_mode());

    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let elevated = startup::is_elevated();
    let (hw, hw_error): (Box<dyn LaptopHardware>, Option<String>) = match MsiHardware::connect() {
        Ok(h) => (Box::new(h), None),
        Err(err) => {
            let msg = err.to_string();
            (Box::new(FallbackHardware::new(err)), Some(msg))
        }
    };

    let cfg = config::load();
    let prev_on_ac = battery::read_battery().map(|b| b.on_ac);
    let tray = TrayIcon::add(owner_hwnd, "MSI Center Lite");
    TRAY_ICON.with(|cell| {
        *cell.borrow_mut() = Some(tray);
    });

    let initial_snapshot = UiSnapshot {
        is_elevated: elevated,
        caps: hw.capabilities(),
        hw_error: hw_error.clone(),
        running_msi_services: Vec::new(),
        ec_telemetry: None,
        battery: None,
        cpu_boost: None,
        current_hz: None,
        supported_hz: Vec::new(),
        auto_switch: cfg.auto_switch_ac_dc,
        autostart_enabled: false,
        status_note: None,
    };

    let initial_tip = APP_STATE.with(|cell| {
        let mut st = AppState {
            owner_hwnd,
            popup_hwnd,
            taskbar_created_msg,
            hw,
            hw_error,
            is_elevated: elevated,
            cfg,
            prev_on_ac,
            snapshot: initial_snapshot,
            hit_regions: Vec::new(),
            hover_action: None,
            tracking_mouse: false,
            dropdown_open: false,
            popup_visible: false,
            shown_at: None,
            hidden_at: None,
        };
        let tip = st.refresh_snapshot(None);
        *cell.borrow_mut() = Some(st);
        tip
    });
    update_tray_tooltip(&initial_tip);

    if start_minimized {
        trim_working_set();
    } else {
        show_popup_window();
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_deactivate_right_after_opening_and_suppresses_immediate_reopen() {
        let t0 = Instant::now();
        assert!(should_ignore_deactivate(
            Some(t0),
            t0 + Duration::from_millis(50)
        ));
        assert!(!should_ignore_deactivate(
            Some(t0),
            t0 + Duration::from_millis(200)
        ));
        assert!(!should_ignore_deactivate(None, t0));

        assert!(should_suppress_reopen(
            Some(t0),
            t0 + Duration::from_millis(100)
        ));
        assert!(!should_suppress_reopen(
            Some(t0),
            t0 + Duration::from_millis(300)
        ));
        assert!(!should_suppress_reopen(None, t0));
    }
}
