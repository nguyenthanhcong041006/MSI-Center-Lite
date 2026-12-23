#![cfg(windows)]
#![windows_subsystem = "windows"]

use std::process::ExitCode;

use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories, SetDllDirectoryW,
};
use windows::core::w;

use msi_center_lite::hardware::msi_wmi::{MsiHardware, MsiWmiClient, running_msi_services};
use msi_center_lite::hardware::{
    ChargeLimit, HardwareError, LaptopHardware, ThermalMode, format_services,
};
use msi_center_lite::platform::{audio, battery, display, power, startup};

fn print_hw_error(err: &HardwareError) {
    let services = running_msi_services();
    match err {
        HardwareError::AccessDenied => {
            eprintln!(
                "Error: Access denied querying root\\wmi\\MSI_ACPI.\n\
                 Please re-run from an Administrator prompt."
            );
        }
        other => eprintln!("Error: {other}"),
    }
    eprintln!("Running MSI services: {}", format_services(&services));
}

fn warn_if_msi_services_running() -> Vec<String> {
    let services = running_msi_services();
    if !services.is_empty() {
        eprintln!(
            "Warning: MSI services running ({}) may overwrite EC settings.",
            format_services(&services)
        );
    }
    services
}

fn run_probe_cli() -> ExitCode {
    match MsiWmiClient::connect() {
        Ok(client) => {
            let report = client.run_probe();
            print!("{}", report.format_report());
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_hw_error(&err);
            ExitCode::FAILURE
        }
    }
}

fn print_platform_status() -> bool {
    let mut on_ac = true;
    println!("=== Platform (Win32) ===");
    if let Some(bat) = battery::read_battery() {
        on_ac = bat.on_ac;
        let state = if bat.on_ac {
            if bat.charging {
                "AC (charging)"
            } else {
                "AC (idle/limit)"
            }
        } else {
            "Battery"
        };
        println!("Battery:      {}% [{state}]", bat.percent);
        if let Some(w) = bat.rate_watts {
            println!("Power rate:   {w:+.2} W");
        }
        if let (Some(wear), Some(full), Some(design)) =
            (bat.wear_percent, bat.full_mwh, bat.design_mwh)
        {
            println!("Battery wear: {wear:.1}% ({full} / {design} mWh)");
        }
    } else {
        println!("Battery:      none detected");
    }

    match power::get_cpu_boost(on_ac) {
        Ok(mode) => println!("CPU Boost:    {mode} ({})", if on_ac { "AC" } else { "DC" }),
        Err(e) => println!("CPU Boost:    unavailable ({e})"),
    }

    match display::current_and_supported_hz() {
        Ok((cur, list)) => println!("Display Hz:   {cur} Hz (supported: {list:?})"),
        Err(e) => println!("Display Hz:   unavailable ({e})"),
    }
    println!(
        "Microphone:   {}",
        match audio::get_mic_muted() {
            Some(true) => "Muted",
            Some(false) => "Active",
            None => "n/a",
        }
    );
    println!();
    on_ac
}

fn run_status_cli() -> ExitCode {
    let _on_ac = print_platform_status();
    let services = running_msi_services();
    println!("=== MSI EC (root\\wmi\\MSI_ACPI) ===");
    let hw = match MsiHardware::connect() {
        Ok(hw) => hw,
        Err(HardwareError::AccessDenied) => {
            println!("EC status:    Administrator privileges required for MSI_ACPI control");
            println!("MSI services: {}", format_services(&services));
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            println!("EC status:    unavailable ({err})");
            println!("MSI services: {}", format_services(&services));
            return ExitCode::SUCCESS;
        }
    };
    let tel = match hw.read_telemetry() {
        Ok(tel) => tel,
        Err(err) => {
            print_hw_error(&err);
            return ExitCode::FAILURE;
        }
    };

    println!("EC version:   {}", tel.ec_version);
    println!(
        "CPU temp:     {}",
        tel.cpu_temp_c
            .map_or_else(|| "n/a".to_string(), |c| format!("{c} C"))
    );
    println!(
        "GPU temp:     {}",
        tel.gpu_temp_c
            .map_or_else(|| "n/a".to_string(), |c| format!("{c} C"))
    );
    let fans = if tel.fan_rpms.is_empty() {
        "stopped / n/a".to_string()
    } else {
        tel.fan_rpms
            .iter()
            .map(|r| format!("{r} RPM"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("Fans:         {fans}");
    println!(
        "Charge limit: {}",
        tel.charge_limit
            .map_or_else(|| "unknown".to_string(), |v| v.to_string())
    );
    println!(
        "Thermal mode: {}",
        tel.thermal_mode
            .map_or_else(|| "unknown".to_string(), |v| v.to_string())
    );
    println!(
        "Cooler Boost: {}",
        tel.cooler_boost
            .map_or("unknown", |on| if on { "ON" } else { "OFF" })
    );
    println!(
        "Webcam (EC):  {}",
        tel.webcam_enabled
            .map_or("unknown", |on| if on { "ON" } else { "OFF (locked)" })
    );
    println!("MSI services: {}", format_services(&services));
    ExitCode::SUCCESS
}

fn run_charge_limit_cli(val: Option<&str>) -> ExitCode {
    let Some(raw) = val else {
        eprintln!("Usage: msi-center-lite --charge-limit <60|80|100>");
        return ExitCode::FAILURE;
    };
    let Some(limit) = raw.parse::<u8>().ok().and_then(ChargeLimit::from_percent) else {
        eprintln!("Invalid charge limit '{raw}' (expected 60, 80, or 100).");
        return ExitCode::FAILURE;
    };
    warn_if_msi_services_running();
    match MsiHardware::connect().and_then(|hw| hw.set_charge_limit(limit)) {
        Ok(()) => {
            println!("Charge limit set to {limit} (verified via readback).");
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_hw_error(&err);
            ExitCode::FAILURE
        }
    }
}

fn run_mode_cli(val: Option<&str>) -> ExitCode {
    let Some(raw) = val else {
        eprintln!("Usage: msi-center-lite --mode <super-battery|silent|balanced|performance>");
        return ExitCode::FAILURE;
    };
    let mode: ThermalMode = match raw.parse() {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };
    warn_if_msi_services_running();
    match MsiHardware::connect().and_then(|hw| hw.set_thermal_mode(mode)) {
        Ok(()) => {
            println!("Thermal mode set to {mode} (verified via readback).");
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_hw_error(&err);
            ExitCode::FAILURE
        }
    }
}

fn run_cooler_boost_cli(val: Option<&str>) -> ExitCode {
    let on = match val {
        Some("on") => true,
        Some("off") => false,
        _ => {
            eprintln!("Usage: msi-center-lite --cooler-boost <on|off>");
            return ExitCode::FAILURE;
        }
    };
    warn_if_msi_services_running();
    match MsiHardware::connect().and_then(|hw| hw.set_cooler_boost(on)) {
        Ok(()) => {
            println!(
                "Cooler Boost turned {} (verified via readback).",
                if on { "ON" } else { "OFF" }
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_hw_error(&err);
            ExitCode::FAILURE
        }
    }
}

fn run_webcam_cli(val: Option<&str>) -> ExitCode {
    let on = match val {
        Some("on") => true,
        Some("off") => false,
        _ => {
            eprintln!("Usage: msi-center-lite --webcam <on|off>");
            return ExitCode::FAILURE;
        }
    };
    warn_if_msi_services_running();
    match MsiHardware::connect().and_then(|hw| hw.set_webcam(on)) {
        Ok(()) => {
            println!(
                "Webcam (EC 0x2E) turned {} (verified via readback).",
                if on { "ON" } else { "OFF (hardware locked)" }
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            print_hw_error(&err);
            ExitCode::FAILURE
        }
    }
}

fn run_mic_cli(val: Option<&str>) -> ExitCode {
    let on = match val {
        Some("on") => true,
        Some("off") => false,
        _ => {
            eprintln!("Usage: msi-center-lite --mic <on|off>");
            return ExitCode::FAILURE;
        }
    };
    match audio::set_mic_muted(!on) {
        Ok(()) => {
            println!("Microphone turned {}.", if on { "ON" } else { "OFF (muted)" });
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_task_cli(enable: bool) -> ExitCode {
    match startup::set_autostart(enable) {
        Ok(()) => {
            println!(
                "Scheduled task '{}' {}.",
                startup::TASK_NAME,
                if enable { "installed (ONLOGON, RL=HIGHEST)" } else { "removed" }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_gui(force_setup: bool, portable: bool) -> ExitCode {
    if !portable {
        let saved_dir = msi_center_lite::config::load_install_dir();
        let need_setup = force_setup
            || std::env::current_exe().ok().is_some_and(|exe| {
                msi_center_lite::platform::install::should_run_setup(&exe, saved_dir.as_deref())
            });
        if need_setup {
            match msi_center_lite::ui::setup::run_setup_wizard(saved_dir.as_deref()) {
                Ok(msi_center_lite::ui::setup::SetupOutcome::InstalledAndLaunched)
                | Ok(msi_center_lite::ui::setup::SetupOutcome::Canceled) => {
                    return ExitCode::SUCCESS;
                }
                Ok(msi_center_lite::ui::setup::SetupOutcome::RunPortable) => {}
                Err(err) => {
                    eprintln!("Setup error: {err}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }

    match msi_center_lite::ui::run(false) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    // Lock dynamic DLL searches to System32 to block DLL hijacking from Downloads or install dirs.
    unsafe {
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
        let _ = SetDllDirectoryW(w!(""));
    }

    let mut args = std::env::args().skip(1);
    let Some(first) = args.next() else {
        return run_gui(false, false);
    };

    if first == "--minimized" {
        return match msi_center_lite::ui::run(true) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Error: {err}");
                ExitCode::FAILURE
            }
        };
    }
    if first == "--setup" {
        return run_gui(true, false);
    }
    if first == "--portable" {
        return run_gui(false, true);
    }

    // Attach to parent console so CLI flags print output despite windows subsystem.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };

    match first.as_str() {
        "--probe" => run_probe_cli(),
        "--status" => run_status_cli(),
        "--charge-limit" => run_charge_limit_cli(args.next().as_deref()),
        "--mode" => run_mode_cli(args.next().as_deref()),
        "--cooler-boost" => run_cooler_boost_cli(args.next().as_deref()),
        "--webcam" => run_webcam_cli(args.next().as_deref()),
        "--mic" => run_mic_cli(args.next().as_deref()),
        "--install-task" => run_task_cli(true),
        "--uninstall-task" => run_task_cli(false),
        "--help" | "-h" => {
            println!(
                "msi-center-lite {}\nUsage:\n  \
                 msi-center-lite                                           Launch setup (if not installed) or dashboard\n  \
                 msi-center-lite --setup                                   Open the Setup wizard (choose drive & Desktop shortcut)\n  \
                 msi-center-lite --portable                                Run dashboard without showing Setup wizard\n  \
                 msi-center-lite --minimized                               Launch silently in System Tray\n  \
                 msi-center-lite --probe                                   Read-only MSI_ACPI dump\n  \
                 msi-center-lite --status                                  Show Win32 & EC telemetry\n  \
                 msi-center-lite --charge-limit <60|80|100>                Set battery charge limit\n  \
                 msi-center-lite --mode <super-battery|silent|balanced|performance>\n  \
                 msi-center-lite --cooler-boost <on|off>                   Toggle Cooler Boost\n  \
                 msi-center-lite --webcam <on|off>                         EC hardware lock/unlock webcam\n  \
                 msi-center-lite --mic <on|off>                            Mute/unmute default microphone\n  \
                 msi-center-lite --install-task                            Enable elevated autostart\n  \
                 msi-center-lite --uninstall-task                          Remove autostart task",
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown argument: {other}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
