use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Power::{
    BATTERY_CHARGING, BATTERY_INFORMATION, BATTERY_POWER_ON_LINE, BATTERY_QUERY_INFORMATION,
    BATTERY_STATUS, BATTERY_SYSTEM_BATTERY, BATTERY_TAG_INVALID, BATTERY_UNKNOWN_CAPACITY,
    BATTERY_UNKNOWN_RATE, BATTERY_WAIT_STATUS, BatteryInformation, GUID_DEVICE_BATTERY,
    GetSystemPowerStatus, IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_STATUS,
    IOCTL_BATTERY_QUERY_TAG, SYSTEM_POWER_STATUS,
};
use windows::core::PCWSTR;

#[derive(Debug, Clone, PartialEq)]
pub struct BatteryTelemetry {
    pub percent: u8,
    pub on_ac: bool,
    pub charging: bool,
    pub rate_watts: Option<f32>,
    pub wear_percent: Option<f32>,
    pub design_mwh: Option<u32>,
    pub full_mwh: Option<u32>,
}

pub fn compute_wear_percent(design_mwh: u32, full_mwh: u32) -> Option<f32> {
    if design_mwh == 0 {
        return None;
    }
    if full_mwh >= design_mwh {
        return Some(0.0);
    }
    Some(((design_mwh - full_mwh) as f32 / design_mwh as f32) * 100.0)
}

pub fn rate_mw_to_watts(rate_mw: i32) -> Option<f32> {
    if rate_mw == BATTERY_UNKNOWN_RATE as i32 {
        return None;
    }
    Some(rate_mw as f32 / 1000.0)
}

pub fn compute_percent(capacity: u32, full_mwh: u32) -> Option<u8> {
    if capacity == BATTERY_UNKNOWN_CAPACITY || full_mwh == 0 {
        return None;
    }
    let pct = ((u64::from(capacity) * 100 + u64::from(full_mwh) / 2) / u64::from(full_mwh)) as u32;
    Some(pct.min(100) as u8)
}

struct DevInfoGuard(HDEVINFO);

impl Drop for DevInfoGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct BatterySample {
    design_mwh: u32,
    full_mwh: u32,
    capacity_mwh: Option<u32>,
    rate_mw: Option<i32>,
    status_ok: bool,
    on_ac: bool,
    charging: bool,
}

fn query_battery_handle(handle: HANDLE) -> Option<BatterySample> {
    let wait_ms: u32 = 0;
    let mut tag: u32 = BATTERY_TAG_INVALID;
    let mut returned: u32 = 0;

    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_BATTERY_QUERY_TAG,
            Some((&wait_ms as *const u32).cast::<c_void>()),
            size_of::<u32>() as u32,
            Some((&mut tag as *mut u32).cast::<c_void>()),
            size_of::<u32>() as u32,
            Some(&mut returned),
            None,
        )
    };
    if ok.is_err() || tag == BATTERY_TAG_INVALID {
        return None;
    }

    let query = BATTERY_QUERY_INFORMATION {
        BatteryTag: tag,
        InformationLevel: BatteryInformation,
        AtRate: 0,
    };
    let mut info = BATTERY_INFORMATION::default();
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_BATTERY_QUERY_INFORMATION,
            Some((&query as *const BATTERY_QUERY_INFORMATION).cast::<c_void>()),
            size_of::<BATTERY_QUERY_INFORMATION>() as u32,
            Some((&mut info as *mut BATTERY_INFORMATION).cast::<c_void>()),
            size_of::<BATTERY_INFORMATION>() as u32,
            Some(&mut returned),
            None,
        )
    };
    if ok.is_err() || (info.Capabilities & BATTERY_SYSTEM_BATTERY) == 0 {
        return None;
    }

    let wait_status = BATTERY_WAIT_STATUS {
        BatteryTag: tag,
        Timeout: 0,
        PowerState: 0,
        LowCapacity: 0,
        HighCapacity: 0,
    };
    let mut status = BATTERY_STATUS::default();
    let status_ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_BATTERY_QUERY_STATUS,
            Some((&wait_status as *const BATTERY_WAIT_STATUS).cast::<c_void>()),
            size_of::<BATTERY_WAIT_STATUS>() as u32,
            Some((&mut status as *mut BATTERY_STATUS).cast::<c_void>()),
            size_of::<BATTERY_STATUS>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .is_ok();

    Some(BatterySample {
        design_mwh: if info.DesignedCapacity == BATTERY_UNKNOWN_CAPACITY {
            0
        } else {
            info.DesignedCapacity
        },
        full_mwh: if info.FullChargedCapacity == BATTERY_UNKNOWN_CAPACITY {
            0
        } else {
            info.FullChargedCapacity
        },
        capacity_mwh: status_ok
            .then_some(status.Capacity)
            .filter(|&c| c != BATTERY_UNKNOWN_CAPACITY),
        rate_mw: status_ok
            .then_some(status.Rate)
            .filter(|&r| r != BATTERY_UNKNOWN_RATE as i32),
        status_ok,
        on_ac: status_ok && (status.PowerState & BATTERY_POWER_ON_LINE) != 0,
        charging: status_ok && (status.PowerState & BATTERY_CHARGING) != 0,
    })
}

fn read_ioctl_samples() -> Vec<BatterySample> {
    let Ok(dev_info) = (unsafe {
        SetupDiGetClassDevsW(
            Some(&GUID_DEVICE_BATTERY),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    }) else {
        return Vec::new();
    };
    let dev_guard = DevInfoGuard(dev_info);

    let mut samples = Vec::new();
    let mut index: u32 = 0;
    loop {
        let mut if_data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe {
            SetupDiEnumDeviceInterfaces(
                dev_guard.0,
                None,
                &GUID_DEVICE_BATTERY,
                index,
                &mut if_data,
            )
        }
        .is_err()
        {
            break;
        }
        index += 1;

        let mut required_size: u32 = 0;
        let _ = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_guard.0,
                &if_data,
                None,
                0,
                Some(&mut required_size),
                None,
            )
        };
        let min_size = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        if !(min_size..=65_536).contains(&required_size) {
            continue;
        }

        let buf_len = (required_size as usize).div_ceil(size_of::<u32>());
        let mut buffer = vec![0u32; buf_len];
        let detail_ptr = buffer
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        unsafe {
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        }

        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                dev_guard.0,
                &if_data,
                Some(detail_ptr),
                required_size,
                None,
                None,
            )
        }
        .is_err()
        {
            continue;
        }

        let path_ptr = unsafe { (*detail_ptr).DevicePath.as_ptr() };
        let Ok(handle) = (unsafe {
            CreateFileW(
                PCWSTR(path_ptr),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        }) else {
            continue;
        };
        let handle_guard = HandleGuard(handle);

        if let Some(sample) = query_battery_handle(handle_guard.0) {
            samples.push(sample);
        }
    }

    samples
}

pub fn read_battery() -> Option<BatteryTelemetry> {
    let mut sps = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut sps) }.is_err() {
        return None;
    }
    let samples = read_ioctl_samples();
    if sps.BatteryFlag == 128 || (sps.BatteryFlag == 255 && samples.is_empty()) {
        return None;
    }

    let mut telemetry = BatteryTelemetry {
        percent: if sps.BatteryLifePercent <= 100 {
            sps.BatteryLifePercent
        } else {
            0
        },
        on_ac: sps.ACLineStatus == 1,
        charging: (sps.BatteryFlag & 8) != 0,
        rate_watts: None,
        wear_percent: None,
        design_mwh: None,
        full_mwh: None,
    };

    if !samples.is_empty() {
        let total_design: u32 = samples
            .iter()
            .fold(0u32, |acc, s| acc.saturating_add(s.design_mwh));
        let total_full: u32 = samples
            .iter()
            .fold(0u32, |acc, s| acc.saturating_add(s.full_mwh));
        let has_all_caps = samples.iter().all(|s| s.capacity_mwh.is_some());
        let total_cap: Option<u32> = has_all_caps.then(|| {
            samples
                .iter()
                .filter_map(|s| s.capacity_mwh)
                .fold(0u32, u32::saturating_add)
        });
        let has_any_rate = samples.iter().any(|s| s.rate_mw.is_some());
        let total_rate: Option<i32> = has_any_rate.then(|| {
            samples
                .iter()
                .filter_map(|s| s.rate_mw)
                .fold(0i32, i32::saturating_add)
        });

        telemetry.design_mwh = (total_design > 0).then_some(total_design);
        telemetry.full_mwh = (total_full > 0).then_some(total_full);
        telemetry.wear_percent = compute_wear_percent(total_design, total_full);
        telemetry.rate_watts = total_rate.and_then(rate_mw_to_watts);
        if let Some(cap) = total_cap
            && let Some(pct) = compute_percent(cap, total_full)
        {
            telemetry.percent = pct;
        }
        if samples.iter().any(|s| s.status_ok) {
            telemetry.on_ac = samples.iter().any(|s| s.status_ok && s.on_ac);
            telemetry.charging = samples.iter().any(|s| s.status_ok && s.charging);
        }
    }

    Some(telemetry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_wear_percent_and_clamps_new_battery_above_design() {
        let wear = compute_wear_percent(52_000, 45_000).expect("valid capacities");
        assert!((wear - 13.461538).abs() < 0.01);
        assert_eq!(compute_wear_percent(52_000, 53_500), Some(0.0));
        assert_eq!(compute_wear_percent(52_000, 52_000), Some(0.0));
        assert_eq!(compute_wear_percent(0, 45_000), None);
    }

    #[test]
    fn converts_signed_milliwatts_and_ignores_unknown_rate() {
        assert_eq!(rate_mw_to_watts(-12_500), Some(-12.5));
        assert_eq!(rate_mw_to_watts(25_000), Some(25.0));
        assert_eq!(rate_mw_to_watts(0), Some(0.0));
        assert_eq!(rate_mw_to_watts(BATTERY_UNKNOWN_RATE as i32), None);
    }

    #[test]
    fn computes_clamped_percentage_and_rejects_unknown_capacity() {
        assert_eq!(compute_percent(39_500, 50_000), Some(79));
        assert_eq!(compute_percent(55_000, 50_000), Some(100));
        assert_eq!(compute_percent(BATTERY_UNKNOWN_CAPACITY, 50_000), None);
        assert_eq!(compute_percent(10_000, 0), None);
    }
}
