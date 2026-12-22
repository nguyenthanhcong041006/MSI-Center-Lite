use crate::config::AppConfig;
use crate::hardware::ThermalMode;
use crate::platform::power::CpuBoostMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileActions {
    pub thermal_mode: Option<ThermalMode>,
    pub cpu_boost: Option<CpuBoostMode>,
    pub refresh_hz: Option<u32>,
}

impl ProfileActions {
    pub fn is_empty(&self) -> bool {
        self.thermal_mode.is_none() && self.cpu_boost.is_none() && self.refresh_hz.is_none()
    }
}

pub fn plan_transition(
    cfg: &AppConfig,
    prev_on_ac: Option<bool>,
    now_on_ac: bool,
) -> Option<ProfileActions> {
    if !cfg.auto_switch_ac_dc || prev_on_ac == Some(now_on_ac) {
        return None;
    }
    let target = if now_on_ac {
        &cfg.ac_profile
    } else {
        &cfg.dc_profile
    };
    let actions = ProfileActions {
        thermal_mode: target.thermal_mode,
        cpu_boost: target.cpu_boost,
        refresh_hz: target.refresh_hz,
    };
    (!actions.is_empty()).then_some(actions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PowerProfileConfig;

    fn sample_cfg() -> AppConfig {
        AppConfig {
            auto_switch_ac_dc: true,
            charge_limit: None,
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
        }
    }

    #[test]
    fn no_transition_when_auto_switch_disabled_or_power_state_unchanged() {
        let mut cfg = sample_cfg();
        assert_eq!(plan_transition(&cfg, Some(true), true), None);
        assert_eq!(plan_transition(&cfg, Some(false), false), None);

        cfg.auto_switch_ac_dc = false;
        assert_eq!(plan_transition(&cfg, Some(true), false), None);
        assert_eq!(plan_transition(&cfg, None, true), None);
    }

    #[test]
    fn switches_to_dc_profile_on_unplug_and_ac_profile_on_plug() {
        let cfg = sample_cfg();
        assert_eq!(
            plan_transition(&cfg, Some(true), false),
            Some(ProfileActions {
                thermal_mode: Some(ThermalMode::SuperBattery),
                cpu_boost: Some(CpuBoostMode::Disabled),
                refresh_hz: Some(50),
            })
        );
        assert_eq!(
            plan_transition(&cfg, Some(false), true),
            Some(ProfileActions {
                thermal_mode: Some(ThermalMode::Performance),
                cpu_boost: Some(CpuBoostMode::Aggressive),
                refresh_hz: Some(60),
            })
        );
    }

    #[test]
    fn returns_none_when_target_profile_has_no_actions() {
        let cfg = AppConfig {
            auto_switch_ac_dc: true,
            ..AppConfig::default()
        };
        assert_eq!(plan_transition(&cfg, Some(true), false), None);
    }
}
