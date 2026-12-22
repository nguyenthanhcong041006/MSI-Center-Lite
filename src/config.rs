use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::w;

use crate::hardware::{ChargeLimit, ThermalMode};
use crate::platform::power::CpuBoostMode;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PowerProfileConfig {
    pub thermal_mode: Option<ThermalMode>,
    pub cpu_boost: Option<CpuBoostMode>,
    pub refresh_hz: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppConfig {
    pub auto_switch_ac_dc: bool,
    pub ac_profile: PowerProfileConfig,
    pub dc_profile: PowerProfileConfig,
    pub charge_limit: Option<ChargeLimit>,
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
    if let Some(limit) = cfg.charge_limit {
        lines.push(format!("charge_limit={}", limit.as_percent()));
    }
    for (prefix, profile) in [("ac", &cfg.ac_profile), ("dc", &cfg.dc_profile)] {
        if let Some(t) = profile.thermal_mode {
            lines.push(format!("{prefix}.thermal_mode={}", format_thermal(t)));
        }
        if let Some(b) = profile.cpu_boost {
            lines.push(format!("{prefix}.cpu_boost={}", format_boost(b)));
        }
        if let Some(hz) = profile.refresh_hz {
            lines.push(format!("{prefix}.refresh_hz={hz}"));
        }
    }
    lines.join("\n")
}

pub fn deserialize(text: &str) -> AppConfig {
    let mut cfg = AppConfig::default();
    for line in text.lines() {
        let Some((key, raw_val)) = line.trim().split_once('=') else {
            continue;
        };
        let val = raw_val.trim();
        match key.trim() {
            "auto_switch_ac_dc" => {
                if let Ok(b) = val.parse::<bool>() {
                    cfg.auto_switch_ac_dc = b;
                }
            }
            "charge_limit" => {
                cfg.charge_limit = val.parse::<u8>().ok().and_then(ChargeLimit::from_percent);
            }
            "ac.thermal_mode" => cfg.ac_profile.thermal_mode = val.parse().ok(),
            "ac.cpu_boost" => cfg.ac_profile.cpu_boost = val.parse().ok(),
            "ac.refresh_hz" => {
                cfg.ac_profile.refresh_hz = val.parse::<u32>().ok().filter(|&hz| hz > 0);
            }
            "dc.thermal_mode" => cfg.dc_profile.thermal_mode = val.parse().ok(),
            "dc.cpu_boost" => cfg.dc_profile.cpu_boost = val.parse().ok(),
            "dc.refresh_hz" => {
                cfg.dc_profile.refresh_hz = val.parse::<u32>().ok().filter(|&hz| hz > 0);
            }
            _ => {}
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

pub fn load() -> AppConfig {
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\MsiCenterLite"),
            None,
            KEY_READ,
            &mut hkey,
        )
    };
    if err != ERROR_SUCCESS {
        return AppConfig::default();
    }
    let key_guard = RegKeyGuard(hkey);

    let mut byte_len: u32 = 0;
    let err = unsafe {
        RegQueryValueExW(
            key_guard.0,
            w!("Config"),
            None,
            None,
            None,
            Some(&mut byte_len),
        )
    };
    if err != ERROR_SUCCESS || byte_len == 0 {
        return AppConfig::default();
    }

    let mut buf = vec![0u8; byte_len as usize];
    let err = unsafe {
        RegQueryValueExW(
            key_guard.0,
            w!("Config"),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut byte_len),
        )
    };
    if err != ERROR_SUCCESS {
        return AppConfig::default();
    }

    let wide: Vec<u16> = buf[..byte_len as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&ch| ch != 0)
        .collect();
    let text = String::from_utf16_lossy(&wide);
    deserialize(&text)
}

pub fn save(cfg: &AppConfig) -> Result<(), String> {
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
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

    let text = serialize(cfg);
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes: Vec<u8> = wide.into_iter().flat_map(u16::to_le_bytes).collect();

    let err = unsafe { RegSetValueExW(key_guard.0, w!("Config"), None, REG_SZ, Some(&bytes)) };
    if err != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW failed (error {})", err.0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_config_serialization_with_defaults_for_missing_fields() {
        let cfg = AppConfig {
            auto_switch_ac_dc: true,
            charge_limit: Some(ChargeLimit::Balanced80),
            ac_profile: PowerProfileConfig {
                thermal_mode: Some(ThermalMode::Performance),
                cpu_boost: Some(CpuBoostMode::Aggressive),
                refresh_hz: Some(60),
            },
            dc_profile: PowerProfileConfig {
                thermal_mode: Some(ThermalMode::SuperBattery),
                cpu_boost: Some(CpuBoostMode::Disabled),
                refresh_hz: Some(50),
            },
        };
        let text = serialize(&cfg);
        assert_eq!(deserialize(&text), cfg);

        assert_eq!(deserialize(""), AppConfig::default());
        let partial = deserialize("auto_switch_ac_dc=true\nbogus=123\ncharge_limit=99\nac.refresh_hz=0");
        assert!(partial.auto_switch_ac_dc);
        assert_eq!(partial.charge_limit, None);
        assert_eq!(partial.ac_profile.refresh_hz, None);
        assert_eq!(partial.dc_profile, PowerProfileConfig::default());
    }
}
