#![cfg(windows)]

use std::process::ExitCode;

use msi_center_lite::hardware::msi_wmi::{MsiWmiClient, running_msi_services};
use msi_center_lite::hardware::{HardwareError, format_services};

fn run_probe_cli() -> ExitCode {
    match MsiWmiClient::connect() {
        Ok(client) => {
            let report = client.run_probe();
            print!("{}", report.format_report());
            ExitCode::SUCCESS
        }
        Err(HardwareError::AccessDenied) => {
            let services = running_msi_services();
            eprintln!(
                "Error: Access denied querying root\\wmi\\MSI_ACPI.\n\
                 Please re-run from an Administrator PowerShell prompt."
            );
            eprintln!("Running MSI services: {}", format_services(&services));
            ExitCode::FAILURE
        }
        Err(err) => {
            let services = running_msi_services();
            eprintln!("Error: {err}");
            eprintln!("Running MSI services: {}", format_services(&services));
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--probe") => run_probe_cli(),
        Some("--help") | Some("-h") | None => {
            println!("msi-center-lite {}\nUsage:\n  msi-center-lite --probe    Read-only root\\wmi\\MSI_ACPI diagnostic dump", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("Unknown argument: {other}\nRun with --help for usage.");
            ExitCode::FAILURE
        }
    }
}
