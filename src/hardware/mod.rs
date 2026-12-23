pub mod msi_protocol;
pub mod msi_wmi;

use std::fmt;
use std::str::FromStr;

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
                write!(
                    f,
                    "access denied (Administrator privileges required for root\\wmi\\MSI_ACPI)"
                )
            }
            Self::UnsupportedModel(msg) => write!(f, "unsupported model or BIOS: {msg}"),
            Self::WmiFailure(msg) => write!(f, "WMI failure: {msg}"),
            Self::InvalidPayload(msg) => write!(f, "invalid Package_32 payload: {msg}"),
        }
    }
}

impl std::error::Error for HardwareError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeLimit {
    BestForBattery60,
    Balanced80,
    Full100,
}

impl ChargeLimit {
    pub fn as_percent(self) -> u8 {
        match self {
            Self::BestForBattery60 => 60,
            Self::Balanced80 => 80,
            Self::Full100 => 100,
        }
    }

    pub fn from_percent(percent: u8) -> Option<Self> {
        match percent {
            60 => Some(Self::BestForBattery60),
            80 => Some(Self::Balanced80),
            100 => Some(Self::Full100),
            _ => None,
        }
    }
}

impl fmt::Display for ChargeLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.as_percent())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalMode {
    SuperBattery,
    Silent,
    Balanced,
    Performance,
}

impl fmt::Display for ThermalMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SuperBattery => write!(f, "Super Battery"),
            Self::Silent => write!(f, "Silent"),
            Self::Balanced => write!(f, "Balanced"),
            Self::Performance => write!(f, "Performance"),
        }
    }
}

impl FromStr for ThermalMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "super-battery" | "superbattery" => Ok(Self::SuperBattery),
            "silent" => Ok(Self::Silent),
            "balanced" => Ok(Self::Balanced),
            "performance" => Ok(Self::Performance),
            other => Err(format!(
                "invalid thermal mode '{other}' (expected super-battery, silent, balanced, or performance)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareCapabilities {
    pub charge_limit: bool,
    pub thermal_mode: bool,
    pub cooler_boost: bool,
    pub webcam: bool,
    pub fan_rpm: bool,
    pub temperature: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsiTelemetry {
    pub ec_version: String,
    pub cpu_temp_c: Option<u8>,
    pub gpu_temp_c: Option<u8>,
    pub fan_rpms: Vec<u16>,
    pub charge_limit: Option<ChargeLimit>,
    pub thermal_mode: Option<ThermalMode>,
    pub cooler_boost: Option<bool>,
    pub webcam_enabled: Option<bool>,
}

pub trait LaptopHardware {
    fn capabilities(&self) -> HardwareCapabilities;
    fn read_telemetry(&self) -> Result<MsiTelemetry, HardwareError>;
    fn set_charge_limit(&self, limit: ChargeLimit) -> Result<(), HardwareError>;
    fn set_thermal_mode(&self, mode: ThermalMode) -> Result<(), HardwareError>;
    fn set_cooler_boost(&self, on: bool) -> Result<(), HardwareError>;
    fn set_webcam(&self, enabled: bool) -> Result<(), HardwareError>;
}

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
    pub ap_raw: Vec<ProbeEntry>,
    pub bios_raw: Vec<ProbeEntry>,
    pub data_raw: Vec<ProbeEntry>,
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
        out.push_str(&format!(
            "Running MSI services: {}\n\n",
            format_services(&self.running_msi_services)
        ));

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
        out.push('\n');
        push_group(&mut out, "Get_AP", &self.ap_raw);
        out.push('\n');
        push_group(&mut out, "Get_BIOS", &self.bios_raw);
        out.push('\n');
        push_group(&mut out, "Get_Data", &self.data_raw);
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
