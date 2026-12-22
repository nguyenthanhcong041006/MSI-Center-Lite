use crate::config::{AppConfig, CustomModeConfig};
use crate::hardware::{ChargeLimit, ThermalMode};
use crate::platform::power::CpuBoostMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileActions {
    pub thermal_mode: Option<ThermalMode>,
    pub cooler_boost: Option<bool>,
    pub cpu_boost: Option<CpuBoostMode>,
    pub refresh_hz: Option<u32>,
    pub charge_limit: Option<ChargeLimit>,
}

impl ProfileActions {
    pub fn from_custom_mode(mode: &CustomModeConfig) -> Self {
        Self {
            thermal_mode: Some(mode.thermal_mode),
            cooler_boost: Some(mode.cooler_boost),
            cpu_boost: mode.cpu_boost,
            refresh_hz: mode.refresh_hz,
            charge_limit: mode.charge_limit,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.thermal_mode.is_none()
            && self.cooler_boost.is_none()
            && self.cpu_boost.is_none()
            && self.refresh_hz.is_none()
            && self.charge_limit.is_none()
    }
}

pub fn should_disable_cooler_boost_on_leave_custom(
    was_custom_active: bool,
    pre_custom_cooler_boost: Option<bool>,
    current_cooler_boost: bool,
) -> bool {
    was_custom_active && current_cooler_boost && pre_custom_cooler_boost == Some(false)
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
        cooler_boost: target.cooler_boost,
        cpu_boost: target.cpu_boost,
        refresh_hz: target.refresh_hz,
        charge_limit: target.charge_limit,
    };
    (!actions.is_empty()).then_some(actions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PowerProfileConfig, default_custom_modes};

    fn sample_cfg() -> AppConfig {
        AppConfig {
            auto_switch_ac_dc: true,
            ac_profile: PowerProfileConfig {
                thermal_mode: Some(ThermalMode::Performance),
                cooler_boost: Some(false),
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
            ..AppConfig::default()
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
                cooler_boost: Some(false),
                cpu_boost: Some(CpuBoostMode::Disabled),
                refresh_hz: Some(50),
                charge_limit: Some(ChargeLimit::BestForBattery60),
            })
        );
        assert_eq!(
            plan_transition(&cfg, Some(false), true),
            Some(ProfileActions {
                thermal_mode: Some(ThermalMode::Performance),
                cooler_boost: Some(false),
                cpu_boost: Some(CpuBoostMode::Aggressive),
                refresh_hz: Some(60),
                charge_limit: Some(ChargeLimit::Balanced80),
            })
        );
        // First transition with unknown previous power state also applies target profile.
        assert_eq!(
            plan_transition(&cfg, None, true),
            Some(ProfileActions {
                thermal_mode: Some(ThermalMode::Performance),
                cooler_boost: Some(false),
                cpu_boost: Some(CpuBoostMode::Aggressive),
                refresh_hz: Some(60),
                charge_limit: Some(ChargeLimit::Balanced80),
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

    #[test]
    fn converts_custom_mode_to_profile_actions() {
        let modes = default_custom_modes();
        let actions = ProfileActions::from_custom_mode(&modes[1]);
        assert_eq!(actions.thermal_mode, Some(ThermalMode::Performance));
        assert_eq!(actions.cooler_boost, Some(true));
        assert_eq!(actions.cpu_boost, Some(CpuBoostMode::Aggressive));
        assert_eq!(actions.refresh_hz, None);
        assert_eq!(actions.charge_limit, Some(ChargeLimit::Balanced80));
        assert!(!actions.is_empty());
    }

    #[test]
    fn disables_cooler_boost_when_leaving_custom_only_if_previously_off() {
        assert!(should_disable_cooler_boost_on_leave_custom(
            true,
            Some(false),
            true
        ));
        assert!(!should_disable_cooler_boost_on_leave_custom(
            true,
            Some(true),
            true
        ));
        assert!(!should_disable_cooler_boost_on_leave_custom(
            true,
            Some(false),
            false
        ));
        assert!(!should_disable_cooler_boost_on_leave_custom(
            false,
            Some(false),
            true
        ));
        assert!(!should_disable_cooler_boost_on_leave_custom(
            true, None, true
        ));
    }
}
