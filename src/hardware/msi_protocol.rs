use super::{ChargeLimit, HardwareError, ThermalMode};

const FAN_RPM_DIVIDEND: u32 = 480_000;
const FAN_CHANNELS: usize = 4;

// EC register offsets verified from Modern 15 A11MU (1552EMS1.118) captures
// and cross-checked with BeardOverflow/msi-ec CONF_G2_0.
pub const EC_REG_WEBCAM: u8 = 0x2E;
const WEBCAM_ENABLE_BIT: u8 = 0x02;

pub const EC_REG_COOLER_BOOST: u8 = 0x98;
pub const COOLER_BOOST_BIT: u8 = 0x80;

pub const EC_REG_SHIFT_MODE: u8 = 0xD2;
pub const SHIFT_SPORT: u8 = 0xC0;
pub const SHIFT_COMFORT: u8 = 0xC1;
pub const SHIFT_ECO: u8 = 0xC2;
pub const SHIFT_TURBO: u8 = 0xC4;

pub const EC_REG_FAN_MODE: u8 = 0xD4;
pub const FAN_AUTO: u8 = 0x0D;
pub const FAN_SILENT: u8 = 0x1D;
pub const FAN_ADVANCED: u8 = 0x8D;

pub const EC_REG_CHARGE_LIMIT_G2: u8 = 0xD7;
pub const EC_REG_CHARGE_LIMIT_G1: u8 = 0xEF;
const CHARGE_LIMIT_ENABLE_BIT: u8 = 0x80;

pub const EC_REG_SUPER_BATTERY: u8 = 0xEB;
pub const SUPER_BATTERY_MASK: u8 = 0x0F;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WmiVersion {
    pub major: u8,
    pub minor: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcInfo {
    pub major: u8,
    pub minor: u8,
    pub changed_page: bool,
    pub is_tigerlake: bool,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Temperatures {
    pub cpu_c: Option<u8>,
    pub gpu_c: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThermalState {
    pub shift: u8,
    pub fan_mode: u8,
    pub super_battery: u8,
}

fn validate_response(raw: &[u8; 32], name: &str) -> Result<(), HardwareError> {
    if raw[0] == 0x00 || raw == &[0xFF; 32] {
        return Err(HardwareError::InvalidPayload(format!(
            "{name} returned empty or invalid response envelope"
        )));
    }
    Ok(())
}

pub fn charge_limit_reg(ec: &EcInfo) -> u8 {
    if ec.is_tigerlake {
        EC_REG_CHARGE_LIMIT_G2
    } else {
        EC_REG_CHARGE_LIMIT_G1
    }
}

pub fn encode_get_data(reg: u8) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = reg;
    buf
}

pub fn encode_set_data(reg: u8, value: u8) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = reg;
    buf[1] = value;
    buf
}

pub fn parse_data_byte(raw: &[u8; 32], reg: u8) -> Result<u8, HardwareError> {
    validate_response(raw, &format!("Get_Data[0x{reg:02X}]"))?;
    Ok(raw[1])
}

pub fn parse_wmi_version(raw: &[u8; 32]) -> Result<WmiVersion, HardwareError> {
    validate_response(raw, "Get_WMI")?;
    Ok(WmiVersion {
        major: raw[1],
        minor: raw[2],
    })
}

pub fn parse_ec_version(raw: &[u8; 32]) -> Result<EcInfo, HardwareError> {
    validate_response(raw, "Get_EC")?;
    let flags = raw[1];
    let version_bytes = &raw[2..30];
    let end = version_bytes
        .iter()
        .rposition(|&b| b != 0)
        .map_or(0, |idx| idx + 1);
    let trimmed = &version_bytes[..end];
    if trimmed.is_empty() || !trimmed.iter().all(|b| (0x20..=0x7E).contains(b)) {
        return Err(HardwareError::InvalidPayload(
            "Get_EC version field is empty or contains non-ASCII bytes".to_string(),
        ));
    }
    let version = String::from_utf8_lossy(trimmed).into_owned();
    Ok(EcInfo {
        major: (flags & 0x30) >> 4,
        minor: flags & 0x0F,
        changed_page: (flags & 0x40) != 0,
        is_tigerlake: (flags & 0x80) != 0,
        version,
    })
}

pub fn parse_fan_rpms(raw: &[u8; 32]) -> Result<Vec<u16>, HardwareError> {
    validate_response(raw, "Get_Fan")?;
    let mut channels = [None::<u16>; FAN_CHANNELS];
    for (ch, slot) in channels.iter_mut().enumerate() {
        let off = 1 + ch * 2;
        let value = u16::from_be_bytes([raw[off], raw[off + 1]]);
        *slot = match value {
            0xFFFF => None,
            0x0000 => Some(0),
            v => Some((FAN_RPM_DIVIDEND / u32::from(v)).min(u32::from(u16::MAX)) as u16),
        };
    }
    // Keep channel positions for stopped (0 RPM) fans when a higher channel is spinning.
    let last_spinning = channels.iter().rposition(|c| c.is_some_and(|rpm| rpm > 0));
    let Some(end_idx) = last_spinning else {
        return Ok(Vec::new());
    };
    Ok(channels[..=end_idx]
        .iter()
        .map(|c| c.unwrap_or(0))
        .collect())
}

pub fn parse_temperatures(raw: &[u8; 32]) -> Result<Temperatures, HardwareError> {
    validate_response(raw, "Get_Temperature")?;
    let map_temp = |b: u8| match b {
        0x00 | 0xFF => None,
        v => Some(v),
    };
    Ok(Temperatures {
        cpu_c: map_temp(raw[1]),
        gpu_c: map_temp(raw[2]),
    })
}

pub fn parse_charge_limit_byte(raw_byte: u8) -> Result<ChargeLimit, HardwareError> {
    if (raw_byte & CHARGE_LIMIT_ENABLE_BIT) == 0 {
        return Err(HardwareError::InvalidPayload(format!(
            "charge limit byte 0x{raw_byte:02X} missing enable bit 0x80"
        )));
    }
    let percent = raw_byte & !CHARGE_LIMIT_ENABLE_BIT;
    if !(50..=100).contains(&percent) {
        return Err(HardwareError::InvalidPayload(format!(
            "charge limit {percent}% out of valid range 50..=100"
        )));
    }
    ChargeLimit::from_percent(percent).ok_or_else(|| {
        HardwareError::InvalidPayload(format!(
            "unsupported charge limit preset {percent}% (expected 60, 80, or 100)"
        ))
    })
}

pub fn parse_charge_limit(raw: &[u8; 32]) -> Result<ChargeLimit, HardwareError> {
    validate_response(raw, "charge_limit")?;
    parse_charge_limit_byte(raw[1])
}

pub fn encode_charge_limit_byte(limit: ChargeLimit) -> u8 {
    limit.as_percent() | CHARGE_LIMIT_ENABLE_BIT
}

pub fn encode_charge_limit(reg: u8, limit: ChargeLimit) -> [u8; 32] {
    encode_set_data(reg, encode_charge_limit_byte(limit))
}

pub fn parse_webcam(raw: &[u8; 32]) -> Result<bool, HardwareError> {
    validate_response(raw, "Get_Data[0x2E]")?;
    Ok((raw[1] & WEBCAM_ENABLE_BIT) != 0)
}

pub fn encode_webcam(current_byte: u8, enabled: bool) -> [u8; 32] {
    let next = if enabled {
        current_byte | WEBCAM_ENABLE_BIT
    } else {
        current_byte & !WEBCAM_ENABLE_BIT
    };
    encode_set_data(EC_REG_WEBCAM, next)
}

pub fn parse_cooler_boost(raw: &[u8; 32]) -> Result<bool, HardwareError> {
    validate_response(raw, "cooler_boost")?;
    Ok((raw[1] & COOLER_BOOST_BIT) != 0)
}

pub fn encode_cooler_boost_byte(current: u8, on: bool) -> u8 {
    if on {
        current | COOLER_BOOST_BIT
    } else {
        current & !COOLER_BOOST_BIT
    }
}

pub fn encode_cooler_boost(current: u8, on: bool) -> [u8; 32] {
    encode_set_data(EC_REG_COOLER_BOOST, encode_cooler_boost_byte(current, on))
}

pub fn parse_thermal_mode(state: ThermalState) -> Result<ThermalMode, HardwareError> {
    if (state.super_battery & SUPER_BATTERY_MASK) == SUPER_BATTERY_MASK
        || state.shift == SHIFT_ECO
    {
        return Ok(ThermalMode::SuperBattery);
    }
    match (state.shift, state.fan_mode) {
        (SHIFT_COMFORT, FAN_SILENT) => Ok(ThermalMode::Silent),
        (SHIFT_COMFORT, _) => Ok(ThermalMode::Balanced),
        (SHIFT_SPORT | SHIFT_TURBO, _) => Ok(ThermalMode::Performance),
        (shift, fan) => Err(HardwareError::InvalidPayload(format!(
            "unrecognized thermal state shift=0x{shift:02X}, fan=0x{fan:02X}, eb=0x{:02X}",
            state.super_battery
        ))),
    }
}

pub fn encode_thermal_writes(mode: ThermalMode, current_eb: u8) -> [(u8, u8); 3] {
    let eb_upper = current_eb & !SUPER_BATTERY_MASK;
    match mode {
        ThermalMode::SuperBattery => [
            (EC_REG_SHIFT_MODE, SHIFT_ECO),
            (EC_REG_FAN_MODE, FAN_AUTO),
            (EC_REG_SUPER_BATTERY, eb_upper | SUPER_BATTERY_MASK),
        ],
        ThermalMode::Silent => [
            (EC_REG_SHIFT_MODE, SHIFT_COMFORT),
            (EC_REG_FAN_MODE, FAN_SILENT),
            (EC_REG_SUPER_BATTERY, eb_upper),
        ],
        ThermalMode::Balanced => [
            (EC_REG_SHIFT_MODE, SHIFT_COMFORT),
            (EC_REG_FAN_MODE, FAN_AUTO),
            (EC_REG_SUPER_BATTERY, eb_upper),
        ],
        ThermalMode::Performance => [
            (EC_REG_SHIFT_MODE, SHIFT_SPORT),
            (EC_REG_FAN_MODE, FAN_AUTO),
            (EC_REG_SUPER_BATTERY, eb_upper),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPTURED_EC: [u8; 32] = [
        0x01, 0x81, 0x31, 0x35, 0x35, 0x32, 0x45, 0x4D, 0x53, 0x31, 0x2E, 0x31, 0x31, 0x38, 0x30,
        0x37, 0x32, 0x31, 0x32, 0x30, 0x32, 0x31, 0x30, 0x38, 0x3A, 0x35, 0x31, 0x3A, 0x35, 0x39,
        0x00, 0x00,
    ];

    #[test]
    fn parses_captured_ec_version_from_modern_15() {
        let info = parse_ec_version(&CAPTURED_EC).expect("valid EC payload");
        assert_eq!(info.major, 0);
        assert_eq!(info.minor, 1);
        assert!(!info.changed_page);
        assert!(info.is_tigerlake);
        assert_eq!(info.version, "1552EMS1.1180721202108:51:59");
        assert_eq!(charge_limit_reg(&info), EC_REG_CHARGE_LIMIT_G2);
    }

    #[test]
    fn parses_captured_wmi_version_from_modern_15() {
        let mut raw = [0u8; 32];
        raw[0] = 0x01;
        raw[1] = 0x02;
        raw[2] = 0x08;
        let ver = parse_wmi_version(&raw).expect("valid WMI version payload");
        assert_eq!(ver, WmiVersion { major: 2, minor: 8 });
    }

    #[test]
    fn parses_captured_fan_rpms_and_skips_ffff_sentinel() {
        let mut raw = [0u8; 32];
        raw[0] = 0x01;
        raw[1..3].copy_from_slice(&0x00A2u16.to_be_bytes());
        raw[3..5].copy_from_slice(&0x00A0u16.to_be_bytes());
        raw[5..7].copy_from_slice(&0xFFFFu16.to_be_bytes());
        raw[7..9].copy_from_slice(&0x0000u16.to_be_bytes());
        let rpms = parse_fan_rpms(&raw).expect("valid fan payload");
        assert_eq!(rpms, vec![2962, 3000]);

        // Fan 1 stopped (0x0000) while Fan 2 spins must preserve channel indices.
        raw[1..3].copy_from_slice(&0x0000u16.to_be_bytes());
        raw[3..5].copy_from_slice(&0x00A0u16.to_be_bytes());
        assert_eq!(parse_fan_rpms(&raw).expect("fan1 stopped"), vec![0, 3000]);

        // Tiny divisor clamps to u16::MAX without overflow.
        raw[1..3].copy_from_slice(&0x0001u16.to_be_bytes());
        raw[3..5].copy_from_slice(&0x0000u16.to_be_bytes());
        assert_eq!(parse_fan_rpms(&raw).expect("clamped"), vec![u16::MAX]);

        // All fans stopped returns empty vec.
        let mut idle = [0u8; 32];
        idle[0] = 0x01;
        assert_eq!(parse_fan_rpms(&idle).expect("all stopped"), Vec::<u16>::new());
    }

    #[test]
    fn rejects_invalid_ec_version_and_ff_temperature() {
        let mut zero_ver = [0u8; 32];
        zero_ver[0] = 0x01;
        assert!(matches!(
            parse_ec_version(&zero_ver),
            Err(HardwareError::InvalidPayload(_))
        ));

        let mut bad_ascii = zero_ver;
        bad_ascii[2..5].copy_from_slice(&[b'1', 0xFF, b'5']);
        assert!(matches!(
            parse_ec_version(&bad_ascii),
            Err(HardwareError::InvalidPayload(_))
        ));

        let mut ff_temp = [0u8; 32];
        ff_temp[0] = 0x01;
        ff_temp[1] = 0xFF;
        ff_temp[2] = 0xFF;
        assert_eq!(
            parse_temperatures(&ff_temp).expect("0xFF maps to None"),
            Temperatures {
                cpu_c: None,
                gpu_c: None
            }
        );
    }

    #[test]
    fn parses_captured_cpu_temperature() {
        let mut raw = [0u8; 32];
        raw[0] = 0x01;
        raw[1] = 0x3C;
        raw[2] = 0x00;
        let temps = parse_temperatures(&raw).expect("valid temperature payload");
        assert_eq!(
            temps,
            Temperatures {
                cpu_c: Some(60),
                gpu_c: None
            }
        );
    }

    #[test]
    fn rejects_all_zero_and_all_ff_payloads() {
        for bad in [[0x00u8; 32], [0xFFu8; 32]] {
            assert!(matches!(
                parse_wmi_version(&bad),
                Err(HardwareError::InvalidPayload(_))
            ));
            assert!(matches!(
                parse_ec_version(&bad),
                Err(HardwareError::InvalidPayload(_))
            ));
            assert!(matches!(
                parse_fan_rpms(&bad),
                Err(HardwareError::InvalidPayload(_))
            ));
            assert!(matches!(
                parse_temperatures(&bad),
                Err(HardwareError::InvalidPayload(_))
            ));
            assert!(matches!(
                parse_charge_limit(&bad),
                Err(HardwareError::InvalidPayload(_))
            ));
            assert!(matches!(
                parse_cooler_boost(&bad),
                Err(HardwareError::InvalidPayload(_))
            ));
        }
    }

    #[test]
    fn roundtrips_charge_limit_60_80_100_and_rejects_out_of_bounds() {
        let cases = [
            (ChargeLimit::BestForBattery60, 0xBC),
            (ChargeLimit::Balanced80, 0xD0),
            (ChargeLimit::Full100, 0xE4),
        ];
        for (limit, expected_byte) in cases {
            let encoded = encode_charge_limit(EC_REG_CHARGE_LIMIT_G2, limit);
            assert_eq!(encoded[0], EC_REG_CHARGE_LIMIT_G2);
            assert_eq!(encoded[1], expected_byte);
            assert_eq!(parse_charge_limit_byte(expected_byte), Ok(limit));
        }

        for invalid in [0x00, 49, 50, 0x80 | 49, 0x80 | 75, 0x80 | 101, 0xFF] {
            assert!(matches!(
                parse_charge_limit_byte(invalid),
                Err(HardwareError::InvalidPayload(_))
            ));
        }
    }

    #[test]
    fn parses_and_encodes_cooler_boost_preserving_lower_bits() {
        let off_raw = encode_set_data(0x01, 0x02);
        let on_raw = encode_set_data(0x01, 0x82);
        assert_eq!(parse_cooler_boost(&off_raw), Ok(false));
        assert_eq!(parse_cooler_boost(&on_raw), Ok(true));

        let enc_on = encode_cooler_boost(0x02, true);
        assert_eq!(enc_on[0], EC_REG_COOLER_BOOST);
        assert_eq!(enc_on[1], 0x82);

        let enc_off = encode_cooler_boost(0x82, false);
        assert_eq!(enc_off[0], EC_REG_COOLER_BOOST);
        assert_eq!(enc_off[1], 0x02);
    }

    #[test]
    fn parses_and_encodes_webcam_preserving_other_bits() {
        // Verified captured states from Modern 15 A11MU: 0x0B = ON, 0x09 = OFF.
        let on_raw = encode_set_data(0x01, 0x0B);
        let off_raw = encode_set_data(0x01, 0x09);
        assert_eq!(parse_webcam(&on_raw), Ok(true));
        assert_eq!(parse_webcam(&off_raw), Ok(false));

        let enc_off = encode_webcam(0x0B, false);
        assert_eq!(enc_off[0], EC_REG_WEBCAM);
        assert_eq!(enc_off[1], 0x09);

        let enc_on = encode_webcam(0x09, true);
        assert_eq!(enc_on[0], EC_REG_WEBCAM);
        assert_eq!(enc_on[1], 0x0B);

        assert!(matches!(
            parse_webcam(&[0x00; 32]),
            Err(HardwareError::InvalidPayload(_))
        ));
        assert!(matches!(
            parse_webcam(&[0xFF; 32]),
            Err(HardwareError::InvalidPayload(_))
        ));
    }

    #[test]
    fn roundtrips_all_four_thermal_modes_and_preserves_eb_upper_nibble() {
        // Verified captured states from toggle-base and toggle-thermal.
        assert_eq!(
            parse_thermal_mode(ThermalState {
                shift: 0xC0,
                fan_mode: 0x0D,
                super_battery: 0x80,
            }),
            Ok(ThermalMode::Performance)
        );
        assert_eq!(
            parse_thermal_mode(ThermalState {
                shift: 0xC2,
                fan_mode: 0x0D,
                super_battery: 0x8F,
            }),
            Ok(ThermalMode::SuperBattery)
        );
        // Turbo shift value also maps to Performance.
        assert_eq!(
            parse_thermal_mode(ThermalState {
                shift: 0xC4,
                fan_mode: 0x0D,
                super_battery: 0x80,
            }),
            Ok(ThermalMode::Performance)
        );

        for mode in [
            ThermalMode::SuperBattery,
            ThermalMode::Silent,
            ThermalMode::Balanced,
            ThermalMode::Performance,
        ] {
            let writes = encode_thermal_writes(mode, 0x80);
            assert_eq!(writes[0].0, EC_REG_SHIFT_MODE);
            assert_eq!(writes[1].0, EC_REG_FAN_MODE);
            assert_eq!(writes[2].0, EC_REG_SUPER_BATTERY);
            assert_eq!(writes[2].1 & 0xF0, 0x80);
            assert_eq!(
                parse_thermal_mode(ThermalState {
                    shift: writes[0].1,
                    fan_mode: writes[1].1,
                    super_battery: writes[2].1,
                }),
                Ok(mode)
            );
        }

        assert!(matches!(
            parse_thermal_mode(ThermalState {
                shift: 0x99,
                fan_mode: 0x0D,
                super_battery: 0x80,
            }),
            Err(HardwareError::InvalidPayload(_))
        ));
    }
}
