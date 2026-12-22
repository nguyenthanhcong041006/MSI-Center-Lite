pub mod msi_wmi;

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardwareError {
    AccessDenied,
    UnsupportedModel(String),
    WmiFailure(String),
    InvalidPayload(String),
}

impl fmt::Display for HardwareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied => {
                write!(f, "access denied (Administrator privileges required for root\\wmi\\MSI_ACPI)")
            }
            Self::UnsupportedModel(msg) => write!(f, "unsupported model or BIOS: {msg}"),
            Self::WmiFailure(msg) => write!(f, "WMI failure: {msg}"),
            Self::InvalidPayload(msg) => write!(f, "invalid Package_32 payload: {msg}"),
        }
    }
}

impl std::error::Error for HardwareError {}

pub type ProbeEntry = (u8, Result<[u8; 32], HardwareError>);

#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub ec_raw: Result<[u8; 32], HardwareError>,
    pub wmi_raw: Result<[u8; 32], HardwareError>,
    pub battery_raw: Vec<ProbeEntry>,
    pub thermal_raw: Vec<ProbeEntry>,
    pub fan_raw: Vec<ProbeEntry>,
    pub temp_raw: Vec<ProbeEntry>,
    pub device_raw: Vec<ProbeEntry>,
    pub power_raw: Vec<ProbeEntry>,
    pub running_msi_services: Vec<String>,
}

fn format_bytes_hex_ascii(bytes: &[u8; 32]) -> String {
    let hex = bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    let ascii: String = bytes
        .iter()
        .map(|&b| {
            if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    format!("{hex}  |{ascii}|")
}

fn push_single_entry(out: &mut String, label: &str, result: &Result<[u8; 32], HardwareError>) {
    match result {
        Ok(bytes) => out.push_str(&format!("{label}: {}\n", format_bytes_hex_ascii(bytes))),
        Err(err) => out.push_str(&format!("{label}: ERROR ({err})\n")),
    }
}

fn push_group(out: &mut String, method: &str, entries: &[ProbeEntry]) {
    for (subfeature, result) in entries {
        let label = format!("{method}[0x{subfeature:02X}]");
        push_single_entry(out, &label, result);
    }
}

impl ProbeReport {
    pub fn format_report(&self) -> String {
        let mut out = String::new();
        out.push_str("=== msi-center-lite --probe (read-only) ===\n");
        out.push_str(&format!("Running MSI services: {}\n\n", format_services(&self.running_msi_services)));

        push_single_entry(&mut out, "Get_EC", &self.ec_raw);
        push_single_entry(&mut out, "Get_WMI", &self.wmi_raw);
        out.push('\n');

        push_group(&mut out, "Get_MasterBattery", &self.battery_raw);
        out.push('\n');
        push_group(&mut out, "Get_Thermal", &self.thermal_raw);
        out.push('\n');
        push_group(&mut out, "Get_Fan", &self.fan_raw);
        out.push('\n');
        push_group(&mut out, "Get_Temperature", &self.temp_raw);
        out.push('\n');
        push_group(&mut out, "Get_Device", &self.device_raw);
        out.push('\n');
        push_group(&mut out, "Get_Power", &self.power_raw);
        out
    }
}

pub fn format_services(services: &[String]) -> String {
    if services.is_empty() {
        "none".to_string()
    } else {
        services.join(", ")
    }
}
