use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE,
    REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::core::w;

use crate::hardware::{ChargeLimit, ThermalMode};
use crate::platform::power::CpuBoostMode;

const MAX_CONFIG_BYTES: u32 = 64 * 1024;
const MAX_INSTALL_DIR_BYTES: u32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomModeConfig {
    pub name: String,
    pub thermal_mode: ThermalMode,
    pub cooler_boost: bool,
    pub cpu_boost: Option<CpuBoostMode>,
    pub refresh_hz: Option<u32>,
    pub charge_limit: Option<ChargeLimit>,
}

pub fn default_custom_modes() -> [CustomModeConfig; 3] {
    [
        CustomModeConfig {
            name: "Custom 1".to_string(),
            thermal_mode: ThermalMode::Balanced,
            cooler_boost: false,
            cpu_boost: Some(CpuBoostMode::Disabled),
            refresh_hz: None,
            charge_limit: Some(ChargeLimit::Balanced80),
        },
        CustomModeConfig {
            name: "Custom 2".to_string(),
            thermal_mode: ThermalMode::Performance,
            cooler_boost: true,
            cpu_boost: Some(CpuBoostMode::Aggressive),
            refresh_hz: None,
            charge_limit: Some(ChargeLimit::Balanced80),
        },
        CustomModeConfig {
            name: "Custom 3".to_string(),
            thermal_mode: ThermalMode::SuperBattery,
            cooler_boost: false,
            cpu_boost: Some(CpuBoostMode::Disabled),
            refresh_hz: None,
            charge_limit: Some(ChargeLimit::BestForBattery60),
        },
    ]
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PowerProfileConfig {
    pub thermal_mode: Option<ThermalMode>,
    pub cooler_boost: Option<bool>,
    pub cpu_boost: Option<CpuBoostMode>,
    pub refresh_hz: Option<u32>,
    pub charge_limit: Option<ChargeLimit>,
}

impl PowerProfileConfig {
    pub fn from_custom_mode(mode: &CustomModeConfig) -> Self {
        Self {
            thermal_mode: Some(mode.thermal_mode),
            cooler_boost: Some(mode.cooler_boost),
            cpu_boost: mode.cpu_boost,
            refresh_hz: mode.refresh_hz,
            charge_limit: mode.charge_limit,
        }
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = self.thermal_mode {
            parts.push(t.to_string());
        }
        if self.cooler_boost == Some(true) {
            parts.push("Max Fan".to_string());
        }
        if let Some(b) = self.cpu_boost {
            let s = match b {
                CpuBoostMode::Disabled => "Boost Off",
                CpuBoostMode::Aggressive => "Boost Aggr",
                CpuBoostMode::EfficientAggressive => "Boost Eff",
            };
            parts.push(s.to_string());
        }
        if let Some(hz) = self.refresh_hz {
            parts.push(format!("{hz} Hz"));
        }
        if let Some(l) = self.charge_limit {
            parts.push(format!("Cap {l}"));
        }
        if parts.is_empty() {
            "Not configured".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppConfig {
    pub auto_switch_ac_dc: bool,
    pub ac_profile: PowerProfileConfig,
    pub dc_profile: PowerProfileConfig,
    pub custom_modes: [CustomModeConfig; 3],
    pub active_custom_idx: usize,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_switch_ac_dc: false,
            ac_profile: PowerProfileConfig::default(),
            dc_profile: PowerProfileConfig::default(),
            custom_modes: default_custom_modes(),
            active_custom_idx: 0,
        }
    }
}

fn sanitize_name(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\n' && c != '\r' && c != '=')
        .take(20)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_thermal(mode: ThermalMode) -> &'static str {
    match mode {
        ThermalMode::SuperBattery => "super-battery",
        ThermalMode::Silent => "silent",
        ThermalMode::Balanced => "balanced",
        ThermalMode::Performance => "performance",
    }
}

fn format_boost(mode: CpuBoostMode) -> &'static str {
    match mode {
        CpuBoostMode::Disabled => "disabled",
        CpuBoostMode::Aggressive => "aggressive",
        CpuBoostMode::EfficientAggressive => "efficient-aggressive",
    }
}

pub fn serialize(cfg: &AppConfig) -> String {
    let mut lines = Vec::new();
    lines.push(format!("auto_switch_ac_dc={}", cfg.auto_switch_ac_dc));
    lines.push(format!(
        "active_custom_idx={}",
        cfg.active_custom_idx.min(2)
    ));
    for (prefix, profile) in [("ac", &cfg.ac_profile), ("dc", &cfg.dc_profile)] {
        if let Some(t) = profile.thermal_mode {
            lines.push(format!("{prefix}.thermal_mode={}", format_thermal(t)));
        }
        if let Some(cb) = profile.cooler_boost {
            lines.push(format!("{prefix}.cooler_boost={cb}"));
        }
        if let Some(b) = profile.cpu_boost {
            lines.push(format!("{prefix}.cpu_boost={}", format_boost(b)));
        }
        if let Some(hz) = profile.refresh_hz {
            lines.push(format!("{prefix}.refresh_hz={hz}"));
        }
        if let Some(l) = profile.charge_limit {
            lines.push(format!("{prefix}.charge_limit={}", l.as_percent()));
        }
    }
    for (idx, mode) in cfg.custom_modes.iter().enumerate() {
        let p = format!("custom.{idx}");
        let fallback = format!("Custom {}", idx + 1);
        lines.push(format!("{p}.name={}", sanitize_name(&mode.name, &fallback)));
        lines.push(format!(
            "{p}.thermal_mode={}",
            format_thermal(mode.thermal_mode)
        ));
        lines.push(format!("{p}.cooler_boost={}", mode.cooler_boost));
        if let Some(b) = mode.cpu_boost {
            lines.push(format!("{p}.cpu_boost={}", format_boost(b)));
        }
        if let Some(hz) = mode.refresh_hz {
            lines.push(format!("{p}.refresh_hz={hz}"));
        }
        if let Some(l) = mode.charge_limit {
            lines.push(format!("{p}.charge_limit={}", l.as_percent()));
        }
    }
    lines.join("\n")
}

pub fn deserialize(text: &str) -> AppConfig {
    let mut cfg = AppConfig::default();
    let mut custom_cpu_present = [false; 3];
    let mut custom_hz_present = [false; 3];
    let mut custom_cl_present = [false; 3];
    let mut saw_custom_slot = [false; 3];

    for line in text.lines() {
        let Some((key, raw_val)) = line.trim().split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = raw_val.trim();
        match key {
            "auto_switch_ac_dc" => {
                if let Ok(b) = val.parse::<bool>() {
                    cfg.auto_switch_ac_dc = b;
                }
            }
            "active_custom_idx" => {
                if let Ok(idx) = val.parse::<usize>() {
                    cfg.active_custom_idx = idx.min(2);
                }
            }
            "ac.thermal_mode" => cfg.ac_profile.thermal_mode = val.parse().ok(),
            "ac.cooler_boost" => cfg.ac_profile.cooler_boost = val.parse().ok(),
            "ac.cpu_boost" => cfg.ac_profile.cpu_boost = val.parse().ok(),
            "ac.refresh_hz" => {
                cfg.ac_profile.refresh_hz = val.parse::<u32>().ok().filter(|&hz| hz > 0);
            }
            "ac.charge_limit" => {
                cfg.ac_profile.charge_limit =
                    val.parse::<u8>().ok().and_then(ChargeLimit::from_percent);
            }
            "dc.thermal_mode" => cfg.dc_profile.thermal_mode = val.parse().ok(),
            "dc.cooler_boost" => cfg.dc_profile.cooler_boost = val.parse().ok(),
            "dc.cpu_boost" => cfg.dc_profile.cpu_boost = val.parse().ok(),
            "dc.refresh_hz" => {
                cfg.dc_profile.refresh_hz = val.parse::<u32>().ok().filter(|&hz| hz > 0);
            }
            "dc.charge_limit" => {
                cfg.dc_profile.charge_limit =
                    val.parse::<u8>().ok().and_then(ChargeLimit::from_percent);
            }
            _ => {
                if let Some(rest) = key.strip_prefix("custom.")
                    && let Some((idx_str, field)) = rest.split_once('.')
                    && let Ok(idx) = idx_str.parse::<usize>()
                    && idx < 3
                {
                    saw_custom_slot[idx] = true;
                    let slot = &mut cfg.custom_modes[idx];
                    match field {
                        "name" => {
                            let fallback = format!("Custom {}", idx + 1);
                            slot.name = sanitize_name(val, &fallback);
                        }
                        "thermal_mode" => {
                            if let Ok(t) = val.parse() {
                                slot.thermal_mode = t;
                            }
                        }
                        "cooler_boost" => {
                            if let Ok(b) = val.parse() {
                                slot.cooler_boost = b;
                            }
                        }
                        "cpu_boost" => {
                            custom_cpu_present[idx] = true;
                            slot.cpu_boost = val.parse().ok();
                        }
                        "refresh_hz" => {
                            custom_hz_present[idx] = true;
                            slot.refresh_hz = val.parse::<u32>().ok().filter(|&hz| hz > 0);
                        }
                        "charge_limit" => {
                            custom_cl_present[idx] = true;
                            slot.charge_limit =
                                val.parse::<u8>().ok().and_then(ChargeLimit::from_percent);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // If a custom slot was persisted explicitly, missing optional fields mean "Keep Current" (None).
    for idx in 0..3 {
        if saw_custom_slot[idx] {
            if !custom_cpu_present[idx] {
                cfg.custom_modes[idx].cpu_boost = None;
            }
            if !custom_hz_present[idx] {
                cfg.custom_modes[idx].refresh_hz = None;
            }
            if !custom_cl_present[idx] {
                cfg.custom_modes[idx].charge_limit = None;
            }
        }
    }
    cfg
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn read_reg_sz(root: HKEY, name: windows::core::PCWSTR, max_bytes: u32) -> Option<String> {
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            root,
            w!("Software\\MsiCenterLite"),
            None,
            KEY_READ,
            &mut hkey,
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }
    let key_guard = RegKeyGuard(hkey);

    let mut reg_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;
    let err = unsafe {
        RegQueryValueExW(
            key_guard.0,
            name,
            None,
            Some(&mut reg_type),
            None,
            Some(&mut byte_len),
        )
    };
    if err != ERROR_SUCCESS || reg_type != REG_SZ || byte_len == 0 || byte_len > max_bytes {
        return None;
    }

    let mut buf = vec![0u8; byte_len as usize];
    let err = unsafe {
        RegQueryValueExW(
            key_guard.0,
            name,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut byte_len),
        )
    };
    if err != ERROR_SUCCESS || reg_type != REG_SZ {
        return None;
    }

    let wide: Vec<u16> = buf[..byte_len as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&ch| ch != 0)
        .collect();
    Some(String::from_utf16_lossy(&wide))
}

fn write_reg_sz(root: HKEY, name: windows::core::PCWSTR, text: &str) -> Result<(), String> {
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            root,
            w!("Software\\MsiCenterLite"),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW failed (error {})", err.0));
    }
    let key_guard = RegKeyGuard(hkey);

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes: Vec<u8> = wide.into_iter().flat_map(u16::to_le_bytes).collect();

    let err = unsafe { RegSetValueExW(key_guard.0, name, None, REG_SZ, Some(&bytes)) };
    if err != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW failed (error {})", err.0));
    }
    Ok(())
}

pub fn load() -> AppConfig {
    read_reg_sz(HKEY_CURRENT_USER, w!("Config"), MAX_CONFIG_BYTES)
        .map(|text| deserialize(&text))
        .unwrap_or_default()
}

pub fn save(cfg: &AppConfig) -> Result<(), String> {
    write_reg_sz(HKEY_CURRENT_USER, w!("Config"), &serialize(cfg))
}

/// Stored in HKLM so non-admin processes cannot poison the installer target path.
pub fn load_install_dir() -> Option<String> {
    read_reg_sz(HKEY_LOCAL_MACHINE, w!("InstallDir"), MAX_INSTALL_DIR_BYTES)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn save_install_dir(dir: &str) -> Result<(), String> {
    let clean: String = dir.chars().filter(|&c| c != '\r' && c != '\n').collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return Err("Install directory cannot be empty".to_string());
    }
    write_reg_sz(HKEY_LOCAL_MACHINE, w!("InstallDir"), trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_config_serialization_with_defaults_for_missing_fields() {
        let mut custom = default_custom_modes();
        custom[0] = CustomModeConfig {
            name: "Coding Quiet".to_string(),
            thermal_mode: ThermalMode::Silent,
            cooler_boost: false,
            cpu_boost: None,
            refresh_hz: Some(50),
            charge_limit: Some(ChargeLimit::Balanced80),
        };
        let cfg = AppConfig {
            auto_switch_ac_dc: true,
            ac_profile: PowerProfileConfig {
                thermal_mode: Some(ThermalMode::Performance),
                cooler_boost: Some(true),
                cpu_boost: Some(CpuBoostMode::Aggressive),
                refresh_hz: Some(60),
                charge_limit: Some(ChargeLimit::Balanced80),
            },
            dc_profile: PowerProfileConfig {
                thermal_mode: Some(ThermalMode::SuperBattery),
                cooler_boost: Some(false),
                cpu_boost: Some(CpuBoostMode::Disabled),
                refresh_hz: Some(50),
                charge_limit: Some(ChargeLimit::BestForBattery60),
            },
            custom_modes: custom,
            active_custom_idx: 1,
        };
        let text = serialize(&cfg);
        assert_eq!(deserialize(&text), cfg);

        assert_eq!(deserialize(""), AppConfig::default());
        let partial = deserialize(
            "auto_switch_ac_dc=true\nactive_custom_idx=9\nbogus=123\ncharge_limit=99\nac.refresh_hz=0\ninstall_dir=D:\\Bad",
        );
        assert!(partial.auto_switch_ac_dc);
        assert_eq!(partial.active_custom_idx, 2);
        assert_eq!(partial.ac_profile.refresh_hz, None);
        assert_eq!(partial.dc_profile, PowerProfileConfig::default());
        assert_eq!(partial.custom_modes, default_custom_modes());
    }

    #[test]
    fn sanitizes_custom_mode_names_and_handles_partial_slots() {
        assert_eq!(sanitize_name("Bad\nName=1\r!", "Custom 1"), "BadName1!");
        assert_eq!(sanitize_name("   \r\n=  ", "Fallback"), "Fallback");
        let long_unicode = "ChếĐộTùyChỉnhRấtDàiCủaTôi123";
        assert_eq!(sanitize_name(long_unicode, "Fallback").chars().count(), 20);

        let parsed = deserialize("custom.0.name=Quiet\ncustom.0.thermal_mode=silent");
        assert_eq!(parsed.custom_modes[0].name, "Quiet");
        assert_eq!(parsed.custom_modes[0].cpu_boost, None);
        assert_eq!(parsed.custom_modes[0].refresh_hz, None);
        assert_eq!(parsed.custom_modes[0].charge_limit, None);
        // Untouched slot keeps defaults.
        assert_eq!(parsed.custom_modes[2], default_custom_modes()[2]);
    }

    #[test]
    fn formats_profile_summary_cleanly() {
        assert_eq!(PowerProfileConfig::default().summary(), "Not configured");
        let p = PowerProfileConfig {
            thermal_mode: Some(ThermalMode::Performance),
            cooler_boost: Some(true),
            cpu_boost: Some(CpuBoostMode::Aggressive),
            refresh_hz: Some(60),
            charge_limit: Some(ChargeLimit::Balanced80),
        };
        assert_eq!(
            p.summary(),
            "Performance · Max Fan · Boost Aggr · 60 Hz · Cap 80%"
        );
    }
}
