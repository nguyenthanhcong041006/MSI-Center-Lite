use std::fmt;
use std::str::FromStr;

use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::System::Power::{
    PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, PowerSetActiveScheme,
    PowerWriteACValueIndex, PowerWriteDCValueIndex,
};
use windows::core::GUID;

const GUID_SUB_PROCESSOR: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const GUID_PERFBOOSTMODE: GUID = GUID::from_u128(0xbe337238_0d82_4146_a960_4f3749d470c7);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuBoostMode {
    Disabled,
    Aggressive,
    EfficientAggressive,
}

impl CpuBoostMode {
    pub fn to_index(self) -> u32 {
        match self {
            Self::Disabled => 0,
            Self::Aggressive => 2,
            Self::EfficientAggressive => 4,
        }
    }

    pub fn from_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::Disabled),
            1 | 2 => Some(Self::Aggressive),
            3 | 4 => Some(Self::EfficientAggressive),
            _ => None,
        }
    }
}

impl fmt::Display for CpuBoostMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(f, "Disabled"),
            Self::Aggressive => write!(f, "Aggressive"),
            Self::EfficientAggressive => write!(f, "Efficient Aggressive"),
        }
    }
}

impl FromStr for CpuBoostMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "disabled" | "off" => Ok(Self::Disabled),
            "aggressive" | "on" => Ok(Self::Aggressive),
            "efficient-aggressive" | "efficient" | "efficientaggressive" => {
                Ok(Self::EfficientAggressive)
            }
            other => Err(format!(
                "invalid CPU boost mode '{other}' (expected disabled, aggressive, or efficient-aggressive)"
            )),
        }
    }
}

struct ActiveSchemeGuard(*mut GUID);

impl Drop for ActiveSchemeGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(self.0.cast())));
            }
        }
    }
}

fn get_active_scheme() -> Result<ActiveSchemeGuard, String> {
    let mut ptr: *mut GUID = std::ptr::null_mut();
    let err = unsafe { PowerGetActiveScheme(None, &mut ptr) };
    if err != ERROR_SUCCESS || ptr.is_null() {
        return Err(format!("PowerGetActiveScheme failed (error {})", err.0));
    }
    Ok(ActiveSchemeGuard(ptr))
}

pub fn get_cpu_boost(on_ac: bool) -> Result<CpuBoostMode, String> {
    let scheme = get_active_scheme()?;
    let mut value: u32 = 0;
    let code = if on_ac {
        unsafe {
            PowerReadACValueIndex(
                None,
                Some(scheme.0),
                Some(&GUID_SUB_PROCESSOR),
                Some(&GUID_PERFBOOSTMODE),
                &mut value,
            )
            .0
        }
    } else {
        unsafe {
            PowerReadDCValueIndex(
                None,
                Some(scheme.0),
                Some(&GUID_SUB_PROCESSOR),
                Some(&GUID_PERFBOOSTMODE),
                &mut value,
            )
        }
    };
    if code != ERROR_SUCCESS.0 {
        return Err(format!(
            "reading PERFBOOSTMODE ({}) failed (error {code})",
            if on_ac { "AC" } else { "DC" }
        ));
    }
    CpuBoostMode::from_index(value)
        .ok_or_else(|| format!("unknown PERFBOOSTMODE index {value}"))
}

pub fn set_cpu_boost(on_ac: bool, mode: CpuBoostMode) -> Result<(), String> {
    let scheme = get_active_scheme()?;
    let idx = mode.to_index();
    let code = if on_ac {
        unsafe {
            PowerWriteACValueIndex(
                None,
                scheme.0,
                Some(&GUID_SUB_PROCESSOR),
                Some(&GUID_PERFBOOSTMODE),
                idx,
            )
            .0
        }
    } else {
        unsafe {
            PowerWriteDCValueIndex(
                None,
                scheme.0,
                Some(&GUID_SUB_PROCESSOR),
                Some(&GUID_PERFBOOSTMODE),
                idx,
            )
        }
    };
    if code != ERROR_SUCCESS.0 {
        return Err(format!(
            "writing PERFBOOSTMODE ({}) failed (error {code})",
            if on_ac { "AC" } else { "DC" }
        ));
    }
    let apply_err = unsafe { PowerSetActiveScheme(None, Some(scheme.0)) };
    if apply_err != ERROR_SUCCESS {
        return Err(format!(
            "PowerSetActiveScheme failed (error {})",
            apply_err.0
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_perfboostmode_values_roundtrip() {
        for (mode, expected) in [
            (CpuBoostMode::Disabled, 0),
            (CpuBoostMode::Aggressive, 2),
            (CpuBoostMode::EfficientAggressive, 4),
        ] {
            assert_eq!(mode.to_index(), expected);
            assert_eq!(CpuBoostMode::from_index(expected), Some(mode));
        }
        assert_eq!(CpuBoostMode::from_index(1), Some(CpuBoostMode::Aggressive));
        assert_eq!(
            CpuBoostMode::from_index(3),
            Some(CpuBoostMode::EfficientAggressive)
        );
        assert_eq!(CpuBoostMode::from_index(99), None);
    }
}
