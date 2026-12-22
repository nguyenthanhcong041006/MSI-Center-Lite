pub mod popup;
pub mod setup;
pub mod tray;

use std::cell::RefCell;
use std::mem::size_of;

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
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetCursorPos,
    GetMessageW, ICON_BIG, ICON_SMALL, IDC_ARROW, KillTimer, LoadCursorW, MSG,
    PBT_APMPOWERSTATUSCHANGE, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SIZE_MINIMIZED, SW_HIDE, SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOZORDER,
    SendMessageW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage,
    WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_POPUP, WS_SYSMENU,
};
use windows::core::w;

use crate::config::{self, AppConfig, PowerProfileConfig, default_custom_modes};
use crate::hardware::msi_wmi::{FallbackHardware, MsiHardware, running_msi_services};
use crate::hardware::{ChargeLimit, LaptopHardware, ThermalMode};
use crate::platform::power::CpuBoostMode;
use crate::platform::{battery, display, power, startup};
use crate::profile::{self, ProfileActions};

use self::popup::{
    HitRegion, RightTab, TelemetryHistory, UiAction, UiSnapshot, WINDOW_HEIGHT_DIP,
    WINDOW_WIDTH_DIP, WorkArea, apply_dwm_style, compute_centered_pos, hit_test_region,
    is_dark_mode, paint_window, scale_dip,
};
use self::tray::{
    CMD_AUTOSTART, CMD_ELEVATE, CMD_EXIT, CMD_OPEN, IconGuard, TrayIcon, WM_TRAYICON,
};

const TIMER_POLL: usize = 1;
const POLL_INTERVAL_MS: u32 = 1000;
const WM_CLOSE_SELF: u32 = 0x0010;
const WM_MOUSELEAVE: u32 = 0x02A3;
const VK_ESCAPE: usize = 0x1B;
const MAIN_WIN_STYLE: WINDOW_STYLE = WINDOW_STYLE(
    WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0,
);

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
    main_hwnd: HWND,
    taskbar_created_msg: u32,
    hw: Box<dyn LaptopHardware>,
    hw_error: Option<String>,
    is_elevated: bool,
    cfg: AppConfig,
    prev_on_ac: Option<bool>,
    snapshot: UiSnapshot,
    history: TelemetryHistory,
    hit_regions: Vec<HitRegion>,
    hover_action: Option<UiAction>,
    active_tab: RightTab,
    custom_active: bool,
    pre_custom_cooler_boost: Option<bool>,
    tracking_mouse: bool,
    dropdown_open: bool,
    window_visible: bool,
    placed_once: bool,
}

thread_local! {
    // NEVER hold an APP_STATE borrow across Win32 calls that can dispatch window messages.
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
    // Keep TrayIcon & window icon separate so Shell_NotifyIconW never conflicts with APP_STATE borrows.
    static TRAY_ICON: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
    static WINDOW_ICON: RefCell<Option<IconGuard>> = const { RefCell::new(None) };
}

impl AppState {
    fn refresh_snapshot(&mut self, note: Option<String>, record_history: bool) -> String {
        let bat = battery::read_battery();
        let on_ac = bat.as_ref().is_none_or(|b| b.on_ac);
        let ec_telemetry = self.hw.read_telemetry().ok();
        if record_history && let Some(ref t) = ec_telemetry {
            self.history.push(t.cpu_temp_c, &t.fan_rpms);
        }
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
            active_tab: self.active_tab,
            custom_modes: self.cfg.custom_modes.clone(),
            active_custom_idx: self.cfg.active_custom_idx,
            custom_active: self.custom_active,
            ac_profile: self.cfg.ac_profile.clone(),
            dc_profile: self.cfg.dc_profile.clone(),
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

fn refresh_state_and_tooltip(note: Option<String>, record_history: bool) -> Option<(HWND, bool)> {
    let info = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        let tip = st.refresh_snapshot(note, record_history);
        Some((tip, st.main_hwnd, st.window_visible))
    })?;
    update_tray_tooltip(&info.0);
    Some((info.1, info.2))
}

fn show_main_window() {
    let prepared = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        let tip = st.refresh_snapshot(None, true);
        let first_place = !st.placed_once;
        st.placed_once = true;
        st.window_visible = true;
        st.hover_action = None;
        Some((tip, st.main_hwnd, first_place))
    });
    let Some((tip, main_hwnd, first_place)) = prepared else {
        return;
    };

    update_tray_tooltip(&tip);
    apply_dwm_style(main_hwnd, is_dark_mode());

    let dpi = unsafe { GetDpiForWindow(main_hwnd) }.max(96);
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: scale_dip(WINDOW_WIDTH_DIP, dpi),
        bottom: scale_dip(WINDOW_HEIGHT_DIP, dpi),
    };
    let _ = unsafe { AdjustWindowRectExForDpi(&mut rc, MAIN_WIN_STYLE, false, Default::default(), dpi) };
    let outer_w = rc.right - rc.left;
    let outer_h = rc.bottom - rc.top;

    if first_place {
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
        let _ = unsafe { SetWindowPos(main_hwnd, None, x, y, outer_w, outer_h, SWP_NOZORDER) };
    } else {
        let _ = unsafe {
            SetWindowPos(main_hwnd, None, 0, 0, outer_w, outer_h, SWP_NOMOVE | SWP_NOZORDER)
        };
    }

    let _ = unsafe { ShowWindow(main_hwnd, SW_SHOWNORMAL) };
    let _ = unsafe { SetForegroundWindow(main_hwnd) };
    let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
    let _ = unsafe { SetTimer(Some(main_hwnd), TIMER_POLL, POLL_INTERVAL_MS, None) };
}

fn hide_main_window() {
    let hwnd_opt = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        if !st.window_visible {
            return None;
        }
        st.window_visible = false;
        st.hover_action = None;
        st.tracking_mouse = false;
        Some(st.main_hwnd)
    });

    if let Some(main_hwnd) = hwnd_opt {
        let _ = unsafe { KillTimer(Some(main_hwnd), TIMER_POLL) };
        let _ = unsafe { ShowWindow(main_hwnd, SW_HIDE) };
        trim_working_set();
    }
}

fn toggle_main_window() {
    let visible = APP_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|o| o.as_ref().map(|s| s.window_visible))
            .unwrap_or(false)
    });
    if visible {
        hide_main_window();
    } else {
        show_main_window();
    }
}

fn apply_profile_actions(actions: &ProfileActions, now_on_ac: bool) -> Option<String> {
    let mut first_err: Option<String> = None;
    let ec_err = APP_STATE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return None;
        };
        let st = opt.as_ref()?;
        let mut err_msg = None;
        if let Some(mode) = actions.thermal_mode
            && let Err(e) = st.hw.set_thermal_mode(mode)
        {
            err_msg = Some(e.to_string());
        }
        if let Some(cb) = actions.cooler_boost
            && let Err(e) = st.hw.set_cooler_boost(cb)
            && err_msg.is_none()
        {
            err_msg = Some(e.to_string());
        }
        if let Some(limit) = actions.charge_limit
            && let Err(e) = st.hw.set_charge_limit(limit)
            && err_msg.is_none()
        {
            err_msg = Some(e.to_string());
        }
        err_msg
    });
    if ec_err.is_some() {
        first_err = ec_err;
    }

    if let Some(boost) = actions.cpu_boost
        && let Err(e) = power::set_cpu_boost(now_on_ac, boost)
        && first_err.is_none()
    {
        first_err = Some(e);
    }
    if let Some(hz) = actions.refresh_hz
        && let Err(e) = display::set_refresh_rate(hz)
        && first_err.is_none()
    {
        first_err = Some(e);
    }
    first_err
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
        profile::plan_transition(&st.cfg, prev, now_on_ac)
    });

    if let Some(actions) = plan {
        let _ = apply_profile_actions(&actions, now_on_ac);
    }

    if let Some((main_hwnd, true)) = refresh_state_and_tooltip(None, false) {
        let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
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

fn show_anchor_dropdown(anchor_rect: RECT, items: &[(usize, String, bool)]) -> Option<usize> {
    let main_hwnd = APP_STATE.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|o| o.as_ref().map(|s| s.main_hwnd))
    })?;
    let mut pt = POINT {
        x: anchor_rect.left,
        y: anchor_rect.bottom + 2,
    };
    let _ = unsafe { ClientToScreen(main_hwnd, &mut pt) };

    set_dropdown_open(true);
    let selected = tray::show_dropdown_menu(main_hwnd, pt.x, pt.y, items);
    set_dropdown_open(false);
    let _ = unsafe { SetForegroundWindow(main_hwnd) };
    selected
}

fn open_refresh_dropdown(anchor_rect: RECT) -> Option<String> {
    let (current_hz, supported_hz) = APP_STATE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return None;
        };
        let st = opt.as_ref()?;
        Some((st.snapshot.current_hz, st.snapshot.supported_hz.clone()))
    })?;
    if supported_hz.is_empty() {
        return None;
    }

    let items: Vec<(usize, String, bool)> = supported_hz
        .iter()
        .enumerate()
        .map(|(i, &hz)| (i + 1, format!("{hz} Hz"), current_hz == Some(hz)))
        .collect();

    if let Some(id) = show_anchor_dropdown(anchor_rect, &items)
        && let Some(&hz) = supported_hz.get(id - 1)
    {
        return display::set_refresh_rate(hz).err();
    }
    None
}

fn open_boost_dropdown(anchor_rect: RECT) -> Option<String> {
    let (current_boost, on_ac) = APP_STATE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return None;
        };
        let st = opt.as_ref()?;
        let on_ac = st.snapshot.battery.as_ref().is_none_or(|b| b.on_ac);
        Some((st.snapshot.cpu_boost, on_ac))
    })?;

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

    if let Some(id) = show_anchor_dropdown(anchor_rect, &items)
        && let Some(&(mode, _)) = modes.get(id - 1)
    {
        return power::set_cpu_boost(on_ac, mode).err();
    }
    None
}

fn mutate_active_custom<F: FnOnce(&mut config::CustomModeConfig)>(f: F) -> Option<String> {
    APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        let idx = st.cfg.active_custom_idx.min(2);
        f(&mut st.cfg.custom_modes[idx]);
        config::save(&st.cfg).err()
    })
}

fn dispatch_action(action: UiAction, rect: RECT) {
    let mut note = None;
    match action {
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
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                let was_custom = st.custom_active;
                let pre_cb = st.pre_custom_cooler_boost.take();
                let cur_cb = st
                    .snapshot
                    .ec_telemetry
                    .as_ref()
                    .and_then(|t| t.cooler_boost)
                    .unwrap_or(false);
                st.custom_active = false;
                st.active_tab = RightTab::Monitor;
                let mut err_msg = None;
                if profile::should_disable_cooler_boost_on_leave_custom(was_custom, pre_cb, cur_cb)
                    && st.hw.capabilities().cooler_boost
                    && let Err(e) = st.hw.set_cooler_boost(false)
                {
                    err_msg = Some(e.to_string());
                }
                if let Err(e) = st.hw.set_thermal_mode(mode)
                    && err_msg.is_none()
                {
                    err_msg = Some(e.to_string());
                }
                err_msg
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
        UiAction::SelectTab(tab) => {
            APP_STATE.with(|cell| {
                if let Ok(mut opt) = cell.try_borrow_mut()
                    && let Some(st) = opt.as_mut()
                {
                    st.active_tab = tab;
                    st.hover_action = None;
                }
            });
        }
        UiAction::SelectCustomSlot(idx) => {
            note = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                st.cfg.active_custom_idx = idx.min(2);
                config::save(&st.cfg).err()
            });
        }
        UiAction::ApplyActiveCustom => {
            let prepared = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                let mode = st.cfg.custom_modes[st.cfg.active_custom_idx.min(2)].clone();
                let on_ac = st.snapshot.battery.as_ref().is_none_or(|b| b.on_ac);
                if !st.custom_active {
                    st.pre_custom_cooler_boost = st
                        .snapshot
                        .ec_telemetry
                        .as_ref()
                        .and_then(|t| t.cooler_boost);
                }
                st.custom_active = true;
                Some((mode.name.clone(), ProfileActions::from_custom_mode(&mode), on_ac))
            });
            if let Some((name, actions, on_ac)) = prepared {
                note = apply_profile_actions(&actions, on_ac)
                    .or_else(|| Some(format!("Applied {name}")));
            }
        }
        UiAction::OpenCustomThermalDropdown => {
            let cur = APP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref()
                        .map(|s| s.cfg.custom_modes[s.cfg.active_custom_idx.min(2)].thermal_mode)
                })
            });
            let choices = [
                (ThermalMode::Performance, "High Performance"),
                (ThermalMode::Balanced, "Balanced"),
                (ThermalMode::Silent, "Silent"),
                (ThermalMode::SuperBattery, "Super Battery"),
            ];
            let items: Vec<(usize, String, bool)> = choices
                .iter()
                .enumerate()
                .map(|(i, (m, label))| (i + 1, (*label).to_string(), cur == Some(*m)))
                .collect();
            if let Some(id) = show_anchor_dropdown(rect, &items)
                && let Some(&(mode, _)) = choices.get(id - 1)
            {
                note = mutate_active_custom(|slot| slot.thermal_mode = mode);
            }
        }
        UiAction::ToggleCustomCoolerBoost => {
            note = mutate_active_custom(|slot| slot.cooler_boost = !slot.cooler_boost);
        }
        UiAction::OpenCustomBoostDropdown => {
            let cur = APP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref()
                        .map(|s| s.cfg.custom_modes[s.cfg.active_custom_idx.min(2)].cpu_boost)
                })
            });
            let choices = [
                (None, "Keep Current"),
                (Some(CpuBoostMode::Disabled), "Disabled"),
                (Some(CpuBoostMode::Aggressive), "Aggressive"),
                (Some(CpuBoostMode::EfficientAggressive), "Efficient Aggressive"),
            ];
            let items: Vec<(usize, String, bool)> = choices
                .iter()
                .enumerate()
                .map(|(i, (b, label))| (i + 1, (*label).to_string(), cur == Some(*b)))
                .collect();
            if let Some(id) = show_anchor_dropdown(rect, &items)
                && let Some(&(boost, _)) = choices.get(id - 1)
            {
                note = mutate_active_custom(|slot| slot.cpu_boost = boost);
            }
        }
        UiAction::OpenCustomHzDropdown => {
            let info = APP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref().map(|s| {
                        (
                            s.cfg.custom_modes[s.cfg.active_custom_idx.min(2)].refresh_hz,
                            s.snapshot.supported_hz.clone(),
                        )
                    })
                })
            });
            if let Some((cur_hz, supported)) = info {
                let mut items = vec![(1usize, "Keep Current".to_string(), cur_hz.is_none())];
                for (i, &hz) in supported.iter().enumerate() {
                    items.push((i + 2, format!("{hz} Hz"), cur_hz == Some(hz)));
                }
                if let Some(id) = show_anchor_dropdown(rect, &items) {
                    let next_hz = if id == 1 {
                        None
                    } else {
                        supported.get(id - 2).copied()
                    };
                    note = mutate_active_custom(|slot| slot.refresh_hz = next_hz);
                }
            }
        }
        UiAction::OpenCustomChargeDropdown => {
            let cur = APP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref()
                        .map(|s| s.cfg.custom_modes[s.cfg.active_custom_idx.min(2)].charge_limit)
                })
            });
            let choices = [
                (None, "Keep Current"),
                (Some(ChargeLimit::BestForBattery60), "Limit 60%"),
                (Some(ChargeLimit::Balanced80), "Limit 80%"),
                (Some(ChargeLimit::Full100), "Limit 100%"),
            ];
            let items: Vec<(usize, String, bool)> = choices
                .iter()
                .enumerate()
                .map(|(i, (l, label))| (i + 1, (*label).to_string(), cur == Some(*l)))
                .collect();
            if let Some(id) = show_anchor_dropdown(rect, &items)
                && let Some(&(limit, _)) = choices.get(id - 1)
            {
                note = mutate_active_custom(|slot| slot.charge_limit = limit);
            }
        }
        UiAction::AssignCustomToAc => {
            note = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                let mode = &st.cfg.custom_modes[st.cfg.active_custom_idx.min(2)];
                st.cfg.ac_profile = PowerProfileConfig::from_custom_mode(mode);
                st.cfg.auto_switch_ac_dc = true;
                let msg = format!("Assigned {} to Auto AC", mode.name);
                config::save(&st.cfg).err().or(Some(msg))
            });
        }
        UiAction::AssignCustomToDc => {
            note = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                let mode = &st.cfg.custom_modes[st.cfg.active_custom_idx.min(2)];
                st.cfg.dc_profile = PowerProfileConfig::from_custom_mode(mode);
                st.cfg.auto_switch_ac_dc = true;
                let msg = format!("Assigned {} to Auto Battery", mode.name);
                config::save(&st.cfg).err().or(Some(msg))
            });
        }
        UiAction::ResetCustomSlot => {
            note = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                let idx = st.cfg.active_custom_idx.min(2);
                st.cfg.custom_modes[idx] = default_custom_modes()[idx].clone();
                let name = st.cfg.custom_modes[idx].name.clone();
                config::save(&st.cfg)
                    .err()
                    .or_else(|| Some(format!("Reset {name} to default")))
            });
        }
        UiAction::Exit => {
            hide_main_window();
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

    if let Some((main_hwnd, true)) = refresh_state_and_tooltip(note, false) {
        let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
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
                toggle_main_window();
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
                CMD_OPEN => show_main_window(),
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
            let main_info = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().map(|s| (s.main_hwnd, s.window_visible)))
            });
            if let Some((main_hwnd, visible)) = main_info {
                apply_dwm_style(main_hwnd, is_dark_mode());
                if visible {
                    let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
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
            let _icon = WINDOW_ICON.with(|cell| cell.borrow_mut().take());
            if let Some(st) = taken {
                if st.window_visible {
                    let _ = unsafe { KillTimer(Some(st.main_hwnd), TIMER_POLL) };
                }
                let _ = unsafe { DestroyWindow(st.main_hwnd) };
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn main_wnd_proc(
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
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref()
                        .map(|s| (s.snapshot.clone(), s.history.clone(), s.hover_action))
                })
            });
            if let Some((snap, history, hover)) = data {
                let regions = paint_window(hdc, rc.right, rc.bottom, dpi, &snap, &history, hover);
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
                && let Some((main_hwnd, true)) = refresh_state_and_tooltip(None, true)
            {
                let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            hide_main_window();
            LRESULT(0)
        }
        WM_SIZE => {
            if wparam.0 == SIZE_MINIMIZED as usize {
                hide_main_window();
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE {
                hide_main_window();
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
    let main_class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(main_wnd_proc),
        hInstance: hinst,
        hCursor: cursor.unwrap_or_default(),
        lpszClassName: w!("MsiCenterLiteDashboard"),
        ..Default::default()
    };
    unsafe {
        RegisterClassExW(&owner_class);
        RegisterClassExW(&main_class);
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

    let main_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("MsiCenterLiteDashboard"),
            w!("MSI Center Lite"),
            MAIN_WIN_STYLE,
            0,
            0,
            WINDOW_WIDTH_DIP,
            WINDOW_HEIGHT_DIP,
            None,
            None,
            Some(hinst),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW(dashboard): {e}"))?;

    let win_icon = tray::create_tray_icon();
    unsafe {
        let _ = SendMessageW(
            main_hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(win_icon.0.0 as isize)),
        );
        let _ = SendMessageW(
            main_hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(win_icon.0.0 as isize)),
        );
    }
    WINDOW_ICON.with(|cell| {
        *cell.borrow_mut() = Some(win_icon);
    });

    apply_dwm_style(main_hwnd, is_dark_mode());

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
        active_tab: RightTab::Monitor,
        custom_modes: cfg.custom_modes.clone(),
        active_custom_idx: cfg.active_custom_idx,
        custom_active: false,
        ac_profile: cfg.ac_profile.clone(),
        dc_profile: cfg.dc_profile.clone(),
    };

    let initial_tip = APP_STATE.with(|cell| {
        let mut st = AppState {
            owner_hwnd,
            main_hwnd,
            taskbar_created_msg,
            hw,
            hw_error,
            is_elevated: elevated,
            cfg,
            prev_on_ac,
            snapshot: initial_snapshot,
            history: TelemetryHistory::default(),
            hit_regions: Vec::new(),
            hover_action: None,
            active_tab: RightTab::Monitor,
            custom_active: false,
            pre_custom_cooler_boost: None,
            tracking_mouse: false,
            dropdown_open: false,
            window_visible: false,
            placed_once: false,
        };
        let tip = st.refresh_snapshot(None, true);
        *cell.borrow_mut() = Some(st);
        tip
    });
    update_tray_tooltip(&initial_tip);

    if start_minimized {
        trim_working_set();
    } else {
        show_main_window();
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }
    Ok(())
}
