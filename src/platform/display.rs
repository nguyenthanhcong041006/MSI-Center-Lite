use std::mem::size_of;

use windows::Win32::Graphics::Gdi::{
    CDS_TEST, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DM_DISPLAYFREQUENCY, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE, EnumDisplaySettingsW,
};
use windows::core::PCWSTR;

/// Filters `(width, height, bits_per_pel, refresh_hz)` entries matching the active resolution
/// and color depth, returning sorted, deduplicated positive refresh rates.
pub fn filter_supported_hz(
    modes: &[(u32, u32, u32, u32)],
    target_w: u32,
    target_h: u32,
    target_bpp: u32,
) -> Vec<u32> {
    let mut hz_list: Vec<u32> = modes
        .iter()
        .filter(|&&(w, h, bpp, hz)| w == target_w && h == target_h && bpp == target_bpp && hz > 0)
        .map(|&(_, _, _, hz)| hz)
        .collect();
    hz_list.sort_unstable();
    hz_list.dedup();
    hz_list
}

/// Returns `Ok(false)` if `target` already matches `current`, `Ok(true)` if a change is valid,
/// or `Err` if `target` is not in `supported`.
pub fn validate_target_hz(current: u32, supported: &[u32], target: u32) -> Result<bool, String> {
    if !supported.contains(&target) {
        return Err(format!(
            "refresh rate {target} Hz is not supported (available: {supported:?})"
        ));
    }
    Ok(target != current)
}

fn current_devmode() -> Result<DEVMODEW, String> {
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    if !unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
        return Err("EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS) failed".to_string());
    }
    Ok(dm)
}

pub fn current_and_supported_hz() -> Result<(u32, Vec<u32>), String> {
    let cur = current_devmode()?;
    let mut raw_modes = Vec::new();
    let mut index: u32 = 0;
    loop {
        let mut dm = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_DISPLAY_SETTINGS_MODE(index), &mut dm) }
            .as_bool()
        {
            break;
        }
        raw_modes.push((
            dm.dmPelsWidth,
            dm.dmPelsHeight,
            dm.dmBitsPerPel,
            dm.dmDisplayFrequency,
        ));
        index += 1;
    }
    let supported = filter_supported_hz(
        &raw_modes,
        cur.dmPelsWidth,
        cur.dmPelsHeight,
        cur.dmBitsPerPel,
    );
    Ok((cur.dmDisplayFrequency, supported))
}

pub fn set_refresh_rate(hz: u32) -> Result<(), String> {
    let (current, supported) = current_and_supported_hz()?;
    if !validate_target_hz(current, &supported, hz)? {
        return Ok(());
    }

    let mut dm = current_devmode()?;
    dm.dmDisplayFrequency = hz;
    dm.dmFields = DM_DISPLAYFREQUENCY;

    let test_rc =
        unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), Some(&dm), None, CDS_TEST, None) };
    if test_rc != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "display rejected {hz} Hz during CDS_TEST (code {})",
            test_rc.0
        ));
    }

    let apply_rc = unsafe {
        ChangeDisplaySettingsExW(PCWSTR::null(), Some(&dm), None, CDS_UPDATEREGISTRY, None)
    };
    if apply_rc != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "ChangeDisplaySettingsExW({hz} Hz) failed (code {})",
            apply_rc.0
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_supported_hz_dedup_sorted_and_rejects_unsupported_target() {
        let modes = [
            (1920, 1080, 32, 60),
            (1920, 1080, 32, 50),
            (1920, 1080, 32, 60),
            (1920, 1080, 32, 59),
            (1920, 1080, 32, 0),
            (1280, 720, 32, 120),
            (1920, 1080, 16, 75),
        ];
        let supported = filter_supported_hz(&modes, 1920, 1080, 32);
        assert_eq!(supported, vec![50, 59, 60]);
        assert_eq!(validate_target_hz(60, &supported, 60), Ok(false));
        assert_eq!(validate_target_hz(60, &supported, 50), Ok(true));
        assert!(validate_target_hz(60, &supported, 144).is_err());
    }
}
