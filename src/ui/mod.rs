pub mod charts;
pub mod gdi;
pub mod popup;
pub mod setup;
pub mod tray;

use std::cell::RefCell;
use std::mem::size_of;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE,
    HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetProcessWorkingSetSize,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, ICON_BIG, ICON_SMALL, IDC_ARROW, KillTimer, LoadCursorW, MSG,
    PBT_APMPOWERSTATUSCHANGE, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SIZE_MINIMIZED, SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, TranslateMessage,
    WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETICON,
    WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_POPUP, WS_SYSMENU,
};
use windows::core::w;

use crate::config::{self, AppConfig, PowerProfileConfig, default_custom_modes};
use crate::hardware::msi_wmi::{FallbackHardware, MsiHardware, running_msi_services};
use crate::hardware::{ChargeLimit, HardwareCapabilities, LaptopHardware, ThermalMode};
use crate::platform::power::CpuBoostMode;
use crate::platform::{audio, battery, display, power, startup, sysinfo};
use crate::profile::{self, ProfileActions};

use self::charts::TelemetryHistory;
use self::gdi::{
    WM_MOUSELEAVE, apply_dwm_style, compute_centered_pos, ensure_window_on_screen, is_dark_mode,
    scale_dip, work_area_for_cursor,
};
use self::popup::{
    HitRegion, PaintFonts, RightTab, UiAction, UiSnapshot, WINDOW_HEIGHT_DIP, WINDOW_WIDTH_DIP,
    hit_test_region, paint_window,
};
use self::tray::{
    CMD_AUTOSTART, CMD_ELEVATE, CMD_EXIT, CMD_OPEN, IconGuard, TrayIcon, WM_TRAYICON,
};

const TIMER_POLL: usize = 1;
const POLL_INTERVAL_MS: u32 = 1000;
const SERVICES_POLL_EVERY_TICKS: u32 = 15;
const WM_SHOW_DASHBOARD: u32 = WM_APP + 2;
const MAIN_WIN_STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

struct MutexGuard(HANDLE);

impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn find_owner_window() -> Option<HWND> {
    let hwnd = unsafe { FindWindowW(w!("MsiCenterLiteOwner"), None) }.ok()?;
    (!hwnd.is_invalid()).then_some(hwnd)
}

fn acquire_single_instance() -> Option<MutexGuard> {
    match unsafe { CreateMutexW(None, false, w!("Global\\MsiCenterLiteSingleInstance")) } {
        Ok(handle) => {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return None;
            }
            Some(MutexGuard(handle))
        }
        Err(_) => {
            if unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
                // If an elevated instance already owns the Global mutex/window, don't split-brain on Local\.
                if find_owner_window().is_some() {
                    return None;
                }
                let handle =
                    unsafe { CreateMutexW(None, false, w!("Local\\MsiCenterLiteSingleInstance")) }
                        .ok()?;
                if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    return None;
                }
                Some(MutexGuard(handle))
            } else {
                None
            }
        }
    }
}

struct AppState {
    owner_hwnd: HWND,
    main_hwnd: HWND,
    taskbar_created_msg: u32,
    hw_caps: HardwareCapabilities,
    hw_error: Option<String>,
    is_elevated: bool,
    dark_mode: bool,
    autostart_enabled: bool,
    sys_info: sysinfo::SystemInfo,
    install_dir: Option<String>,
    cached_fonts: Option<(u32, PaintFonts)>,
    poll_tick_count: u32,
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
    window_visible: bool,
    placed_once: bool,
}

thread_local! {
    // NEVER hold an APP_STATE borrow across Win32 calls or WMI RPCs that can dispatch messages.
    static APP_STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
    static HARDWARE: RefCell<Option<Box<dyn LaptopHardware>>> = const { RefCell::new(None) };
    static TRAY_ICON: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
    static WINDOW_ICON: RefCell<Option<IconGuard>> = const { RefCell::new(None) };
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

fn build_tooltip(bat: Option<&battery::BatteryTelemetry>, ec: Option<&crate::hardware::MsiTelemetry>) -> String {
    match (bat, ec) {
        (Some(b), Some(t)) => {
            let temp = t
                .cpu_temp_c
                .map_or_else(|| "n/a".to_string(), |c| format!("{c}°C"));
            format!("MSI Center Lite — {}% | {temp}", b.percent)
        }
        (Some(b), None) => format!("MSI Center Lite — {}%", b.percent),
        _ => "MSI Center Lite".to_string(),
    }
}

/// Pure-memory snapshot sync for UI-only changes (tabs, custom slots, config edits).
fn sync_ui_snapshot(note: Option<String>) -> Option<(HWND, bool)> {
    APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        st.snapshot.active_tab = st.active_tab;
        st.snapshot.custom_modes = st.cfg.custom_modes.clone();
        st.snapshot.active_custom_idx = st.cfg.active_custom_idx;
        st.snapshot.custom_active = st.custom_active;
        st.snapshot.auto_switch = st.cfg.auto_switch_ac_dc;
        st.snapshot.autostart_enabled = st.autostart_enabled;
        st.snapshot.sys_info = st.sys_info.clone();
        st.snapshot.ac_profile = st.cfg.ac_profile.clone();
        st.snapshot.dc_profile = st.cfg.dc_profile.clone();
        st.snapshot.status_note = note;
        Some((st.main_hwnd, st.window_visible))
    })
}

fn read_hw_telemetry() -> Option<crate::hardware::MsiTelemetry> {
    HARDWARE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return None;
        };
        opt.as_ref()?.read_telemetry().ok()
    })
}

fn poll_telemetry(
    note: Option<String>,
    record_history: bool,
    refresh_display: bool,
    refresh_services: bool,
    refresh_autostart: bool,
) -> Option<(HWND, bool)> {
    // Perform external Win32 / WMI queries without holding APP_STATE borrow.
    let bat = battery::read_battery();
    let on_ac = bat.as_ref().is_none_or(|b| b.on_ac);
    let ec_telemetry = read_hw_telemetry();
    let cpu_boost = power::get_cpu_boost(on_ac).ok();
    let mic_muted = audio::get_mic_muted();
    let disp = refresh_display.then(|| display::current_and_supported_hz().ok());
    let services = refresh_services.then(running_msi_services);
    let autostart = refresh_autostart.then(startup::is_autostart_enabled);
    let tip = build_tooltip(bat.as_ref(), ec_telemetry.as_ref());

    let info = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        if record_history {
            if let Some(ref t) = ec_telemetry {
                st.history.push(t.cpu_temp_c, &t.fan_rpms, true);
            } else {
                st.history.push(None, &[], false);
            }
        }
        if let Some(a) = autostart {
            st.autostart_enabled = a;
        }
        if refresh_display {
            sysinfo::refresh_display_mode(&mut st.sys_info);
        }
        if st.active_tab == RightTab::SystemInfo {
            sysinfo::refresh_memory(&mut st.sys_info);
        }
        let (current_hz, supported_hz) = match disp {
            Some(Some((c, s))) => (Some(c), s),
            Some(None) => (None, Vec::new()),
            None => (st.snapshot.current_hz, st.snapshot.supported_hz.clone()),
        };
        let running_msi_services = services.unwrap_or_else(|| st.snapshot.running_msi_services.clone());

        st.snapshot = UiSnapshot {
            is_elevated: st.is_elevated,
            caps: st.hw_caps,
            hw_error: st.hw_error.clone(),
            running_msi_services,
            ec_telemetry,
            battery: bat,
            cpu_boost,
            current_hz,
            supported_hz,
            mic_muted,
            sys_info: st.sys_info.clone(),
            install_dir: st.install_dir.clone(),
            auto_switch: st.cfg.auto_switch_ac_dc,
            autostart_enabled: st.autostart_enabled,
            status_note: note,
            active_tab: st.active_tab,
            custom_modes: st.cfg.custom_modes.clone(),
            active_custom_idx: st.cfg.active_custom_idx,
            custom_active: st.custom_active,
            ac_profile: st.cfg.ac_profile.clone(),
            dc_profile: st.cfg.dc_profile.clone(),
        };
        Some((st.main_hwnd, st.window_visible))
    })?;
    update_tray_tooltip(&tip);
    Some(info)
}

fn show_main_window() {
    let prepared = APP_STATE.with(|cell| {
        let Ok(mut opt) = cell.try_borrow_mut() else {
            return None;
        };
        let st = opt.as_mut()?;
        let first_place = !st.placed_once;
        st.placed_once = true;
        st.window_visible = true;
        st.hover_action = None;
        st.poll_tick_count = 0;
        let dark = is_dark_mode();
        st.dark_mode = dark;
        Some((st.main_hwnd, first_place, dark))
    });
    let Some((main_hwnd, first_place, dark)) = prepared else {
        return;
    };

    let _ = poll_telemetry(None, true, true, true, true);
    apply_dwm_style(main_hwnd, dark);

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
        let (x, y) = compute_centered_pos(work_area_for_cursor(), outer_w, outer_h);
        let _ = unsafe { SetWindowPos(main_hwnd, None, x, y, outer_w, outer_h, SWP_NOZORDER) };
    } else {
        ensure_window_on_screen(main_hwnd, outer_w, outer_h);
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
        st.cached_fonts = None;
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
    let mut first_err: Option<String> = HARDWARE.with(|cell| {
        let Ok(opt) = cell.try_borrow() else {
            return None;
        };
        let hw = opt.as_ref()?;
        let caps = hw.capabilities();
        let mut err_msg = None;
        if let Some(mode) = actions.thermal_mode
            && caps.thermal_mode
            && let Err(e) = hw.set_thermal_mode(mode)
        {
            err_msg = Some(e.to_string());
        }
        if let Some(cb) = actions.cooler_boost
            && caps.cooler_boost
            && let Err(e) = hw.set_cooler_boost(cb)
            && err_msg.is_none()
        {
            err_msg = Some(e.to_string());
        }
        if let Some(limit) = actions.charge_limit
            && caps.charge_limit
            && let Err(e) = hw.set_charge_limit(limit)
            && err_msg.is_none()
        {
            err_msg = Some(e.to_string());
        }
        err_msg
    });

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
        let transition = profile::plan_transition(&st.cfg, prev, now_on_ac);
        if transition.is_some() {
            st.custom_active = false;
            st.pre_custom_cooler_boost = None;
        }
        transition
    });

    let mut refresh_disp = false;
    if let Some(actions) = plan {
        refresh_disp = actions.refresh_hz.is_some();
        let _ = apply_profile_actions(&actions, now_on_ac);
    }

    if let Some((main_hwnd, visible)) = poll_telemetry(None, false, refresh_disp, false, false) {
        if visible {
            let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
        } else {
            trim_working_set();
        }
    }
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

    let selected = tray::show_dropdown_menu(main_hwnd, pt.x, pt.y, items);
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
    let mut need_poll = false;
    let mut need_display = false;
    let mut need_autostart = false;

    match action {
        UiAction::RelaunchAdmin => {
            if let Ok(()) = startup::relaunch_elevated() {
                let owner = APP_STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|o| o.as_ref().map(|s| s.owner_hwnd))
                });
                if let Some(hwnd) = owner {
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
                return;
            }
            note = Some("Elevation canceled".to_string());
        }
        UiAction::SetThermal(mode) => {
            let prev = APP_STATE.with(|cell| {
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
                Some((was_custom, pre_cb, cur_cb))
            });
            if let Some((was_custom, pre_cb, cur_cb)) = prev {
                note = HARDWARE.with(|cell| {
                    let Ok(opt) = cell.try_borrow() else {
                        return None;
                    };
                    let hw = opt.as_ref()?;
                    let mut err_msg = None;
                    if profile::should_disable_cooler_boost_on_leave_custom(
                        was_custom, pre_cb, cur_cb,
                    ) && hw.capabilities().cooler_boost
                        && let Err(e) = hw.set_cooler_boost(false)
                    {
                        err_msg = Some(e.to_string());
                    }
                    if let Err(e) = hw.set_thermal_mode(mode)
                        && err_msg.is_none()
                    {
                        err_msg = Some(e.to_string());
                    }
                    err_msg
                });
            }
            need_poll = true;
        }
        UiAction::ToggleCoolerBoost => {
            let cur = APP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref()
                        .and_then(|s| s.snapshot.ec_telemetry.as_ref().and_then(|t| t.cooler_boost))
                })
            })
            .unwrap_or(false);
            note = HARDWARE.with(|cell| {
                let Ok(opt) = cell.try_borrow() else {
                    return None;
                };
                opt.as_ref()?.set_cooler_boost(!cur).err().map(|e| e.to_string())
            });
            if note.is_none() {
                // Respect user's explicit Cooler Boost toggle when later leaving Custom Mode.
                APP_STATE.with(|cell| {
                    if let Ok(mut opt) = cell.try_borrow_mut()
                        && let Some(st) = opt.as_mut()
                    {
                        st.pre_custom_cooler_boost = None;
                    }
                });
            }
            need_poll = true;
        }
        UiAction::SetChargeLimit(limit) => {
            note = HARDWARE.with(|cell| {
                let Ok(opt) = cell.try_borrow() else {
                    return None;
                };
                opt.as_ref()?.set_charge_limit(limit).err().map(|e| e.to_string())
            });
            need_poll = true;
        }
        UiAction::OpenRefreshDropdown => {
            note = open_refresh_dropdown(rect);
            need_poll = true;
            need_display = true;
        }
        UiAction::OpenBoostDropdown => {
            note = open_boost_dropdown(rect);
            need_poll = true;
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
        UiAction::ToggleMicMute => {
            let cur = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().and_then(|s| s.snapshot.mic_muted))
            });
            if let Some(muted) = cur {
                note = audio::set_mic_muted(!muted).err().or_else(|| {
                    Some(
                        if !muted {
                            "Microphone muted"
                        } else {
                            "Microphone unmuted"
                        }
                        .to_string(),
                    )
                });
                need_poll = true;
            }
        }
        UiAction::ToggleWebcam => {
            let cur = APP_STATE.with(|cell| {
                cell.try_borrow().ok().and_then(|o| {
                    o.as_ref().and_then(|s| {
                        s.snapshot
                            .ec_telemetry
                            .as_ref()
                            .and_then(|t| t.webcam_enabled)
                    })
                })
            });
            if let Some(enabled) = cur {
                note = HARDWARE
                    .with(|cell| {
                        let Ok(opt) = cell.try_borrow() else {
                            return None;
                        };
                        opt.as_ref()?
                            .set_webcam(!enabled)
                            .err()
                            .map(|e| e.to_string())
                    })
                    .or_else(|| {
                        Some(
                            if !enabled {
                                "Webcam enabled (EC)"
                            } else {
                                "Webcam locked (EC hardware off)"
                            }
                            .to_string(),
                        )
                    });
                need_poll = true;
            }
        }
        UiAction::ToggleAutostart => {
            let target = APP_STATE.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|o| o.as_ref().map(|s| !s.autostart_enabled))
            });
            if let Some(enable) = target {
                note = startup::set_autostart(enable).err();
                need_autostart = true;
            }
        }
        UiAction::SelectTab(tab) => {
            APP_STATE.with(|cell| {
                if let Ok(mut opt) = cell.try_borrow_mut()
                    && let Some(st) = opt.as_mut()
                {
                    st.active_tab = tab;
                    st.hover_action = None;
                    if tab == RightTab::SystemInfo {
                        sysinfo::refresh_memory(&mut st.sys_info);
                        sysinfo::refresh_display_mode(&mut st.sys_info);
                    }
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
                let Ok(opt) = cell.try_borrow() else {
                    return None;
                };
                let st = opt.as_ref()?;
                let mode = st.cfg.custom_modes[st.cfg.active_custom_idx.min(2)].clone();
                let on_ac = st.snapshot.battery.as_ref().is_none_or(|b| b.on_ac);
                let cur_cb = st
                    .snapshot
                    .ec_telemetry
                    .as_ref()
                    .and_then(|t| t.cooler_boost);
                Some((
                    mode.name.clone(),
                    ProfileActions::from_custom_mode(&mode),
                    on_ac,
                    st.custom_active,
                    cur_cb,
                ))
            });
            if let Some((name, actions, on_ac, was_custom, cur_cb)) = prepared {
                need_display = actions.refresh_hz.is_some();
                let err = apply_profile_actions(&actions, on_ac);
                if err.is_none() {
                    APP_STATE.with(|cell| {
                        if let Ok(mut opt) = cell.try_borrow_mut()
                            && let Some(st) = opt.as_mut()
                        {
                            if !was_custom {
                                st.pre_custom_cooler_boost = cur_cb;
                            }
                            st.custom_active = true;
                        }
                    });
                }
                note = err.or_else(|| Some(format!("Applied {name}")));
                need_poll = true;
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
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
            return;
        }
    }

    let updated = if need_poll || need_autostart || need_display {
        poll_telemetry(note, false, need_display, false, need_autostart)
    } else {
        sync_ui_snapshot(note)
    };
    if let Some((main_hwnd, true)) = updated {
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
        WM_SHOW_DASHBOARD => {
            show_main_window();
            LRESULT(0)
        }
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                toggle_main_window();
            } else if ev == WM_RBUTTONUP {
                let autostart = startup::is_autostart_enabled();
                let elevated = APP_STATE.with(|cell| {
                    let Ok(mut opt) = cell.try_borrow_mut() else {
                        return false;
                    };
                    if let Some(st) = opt.as_mut() {
                        st.autostart_enabled = autostart;
                        st.snapshot.autostart_enabled = autostart;
                        return st.is_elevated;
                    }
                    false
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
        WM_DISPLAYCHANGE => {
            if let Some((main_hwnd, true)) = poll_telemetry(None, false, true, false, false) {
                let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let dark = is_dark_mode();
            let main_info = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                st.dark_mode = dark;
                Some((st.main_hwnd, st.window_visible))
            });
            if let Some((main_hwnd, visible)) = main_info {
                apply_dwm_style(main_hwnd, dark);
                if visible {
                    let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let taken = APP_STATE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut o| o.take()));
            let _tray = TRAY_ICON.with(|cell| cell.try_borrow_mut().ok().and_then(|mut o| o.take()));
            let _icon = WINDOW_ICON.with(|cell| cell.try_borrow_mut().ok().and_then(|mut o| o.take()));
            let _hw = HARDWARE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut o| o.take()));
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

            let regions = APP_STATE.with(|cell| {
                let Ok(mut opt) = cell.try_borrow_mut() else {
                    return None;
                };
                let st = opt.as_mut()?;
                if st.cached_fonts.as_ref().is_none_or(|(d, _)| *d != dpi) {
                    st.cached_fonts = Some((dpi, PaintFonts::new(dpi)));
                }
                let fonts = &st.cached_fonts.as_ref()?.1;
                Some(paint_window(
                    hdc,
                    rc.right,
                    rc.bottom,
                    dpi,
                    st.dark_mode,
                    fonts,
                    &st.snapshot,
                    &st.history,
                    st.hover_action,
                ))
            });
            if let Some(regs) = regions {
                APP_STATE.with(|cell| {
                    if let Ok(mut opt) = cell.try_borrow_mut()
                        && let Some(st) = opt.as_mut()
                    {
                        st.hit_regions = regs;
                    }
                });
            }
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            APP_STATE.with(|cell| {
                if let Ok(mut opt) = cell.try_borrow_mut()
                    && let Some(st) = opt.as_mut()
                {
                    st.cached_fonts = None;
                }
            });
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    suggested.left,
                    suggested.top,
                    suggested.right - suggested.left,
                    suggested.bottom - suggested.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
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
            if wparam.0 == TIMER_POLL {
                let refresh_services = APP_STATE.with(|cell| {
                    let Ok(mut opt) = cell.try_borrow_mut() else {
                        return false;
                    };
                    let Some(st) = opt.as_mut() else {
                        return false;
                    };
                    st.poll_tick_count = st.poll_tick_count.wrapping_add(1);
                    st.poll_tick_count.is_multiple_of(SERVICES_POLL_EVERY_TICKS)
                });
                if let Some((main_hwnd, true)) =
                    poll_telemetry(None, true, false, refresh_services, false)
                {
                    let _ = unsafe { InvalidateRect(Some(main_hwnd), None, false) };
                }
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
            if wparam.0 == usize::from(VK_ESCAPE.0) {
                hide_main_window();
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub fn run(start_minimized: bool) -> Result<(), String> {
    let Some(_mutex) = acquire_single_instance() else {
        if !start_minimized
            && let Some(owner) = find_owner_window()
        {
            let _ = unsafe { PostMessageW(Some(owner), WM_SHOW_DASHBOARD, WPARAM(0), LPARAM(0)) };
        }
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
            Some(LPARAM(win_icon.handle.0 as isize)),
        );
        let _ = SendMessageW(
            main_hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(win_icon.handle.0 as isize)),
        );
    }
    WINDOW_ICON.with(|cell| {
        *cell.borrow_mut() = Some(win_icon);
    });

    let dark = is_dark_mode();
    apply_dwm_style(main_hwnd, dark);

    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let elevated = startup::is_elevated();
    let (hw, hw_error): (Box<dyn LaptopHardware>, Option<String>) = match MsiHardware::connect() {
        Ok(h) => (Box::new(h), None),
        Err(err) => {
            let msg = err.to_string();
            (Box::new(FallbackHardware::new(err)), Some(msg))
        }
    };
    let hw_caps = hw.capabilities();
    HARDWARE.with(|cell| {
        *cell.borrow_mut() = Some(hw);
    });

    let cfg = config::load();
    let install_dir = config::load_install_dir();
    let sys_info = sysinfo::read_system_info();
    let prev_on_ac = battery::read_battery().map(|b| b.on_ac);
    let tray = TrayIcon::add(owner_hwnd, "MSI Center Lite");
    TRAY_ICON.with(|cell| {
        *cell.borrow_mut() = Some(tray);
    });

    let initial_snapshot = UiSnapshot {
        is_elevated: elevated,
        caps: hw_caps,
        hw_error: hw_error.clone(),
        running_msi_services: Vec::new(),
        ec_telemetry: None,
        battery: None,
        cpu_boost: None,
        current_hz: None,
        supported_hz: Vec::new(),
        mic_muted: None,
        sys_info: sys_info.clone(),
        install_dir: install_dir.clone(),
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

    APP_STATE.with(|cell| {
        *cell.borrow_mut() = Some(AppState {
            owner_hwnd,
            main_hwnd,
            taskbar_created_msg,
            hw_caps,
            hw_error,
            is_elevated: elevated,
            dark_mode: dark,
            autostart_enabled: false,
            sys_info,
            install_dir,
            cached_fonts: None,
            poll_tick_count: 0,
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
            window_visible: false,
            placed_once: false,
        });
    });

    let _ = poll_telemetry(None, true, true, true, true);

    if start_minimized {
        trim_working_set();
    } else {
        show_main_window();
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }
    Ok(())
}
