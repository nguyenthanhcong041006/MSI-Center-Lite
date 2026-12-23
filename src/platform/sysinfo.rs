use std::mem::size_of;

use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::core::{PCWSTR, w};

const MAX_REG_STR_BYTES: u32 = 1024;
const DISPLAY_DEVICE_ACTIVE: u32 = 0x0000_0001;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInfo {
    pub manufacturer: String,
    pub model: String,
    pub motherboard: String,
    pub bios_version: String,
    pub bios_date: String,
    pub cpu_name: String,
    pub logical_cores: usize,
    pub gpus: Vec<String>,
    pub ram_total_mb: u64,
    pub ram_used_mb: u64,
    pub ram_load_pct: u32,
    pub display_mode: String,
    pub os_display: String,
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn read_hklm_str(subkey: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut hkey = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, None, KEY_READ, &mut hkey) }
        .ok()
        .ok()?;
    let guard = RegKeyGuard(hkey);

    let mut reg_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;
    unsafe {
        RegQueryValueExW(
            guard.0,
            value,
            None,
            Some(&mut reg_type),
            None,
            Some(&mut byte_len),
        )
    }
    .ok()
    .ok()?;
    if reg_type != REG_SZ || byte_len == 0 || byte_len > MAX_REG_STR_BYTES {
        return None;
    }

    let mut buf = vec![0u8; byte_len as usize];
    unsafe {
        RegQueryValueExW(
            guard.0,
            value,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut byte_len),
        )
    }
    .ok()
    .ok()?;

    let wide: Vec<u16> = buf[..byte_len as usize]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&ch| ch != 0)
        .collect();
    let trimmed = String::from_utf16_lossy(&wide).trim().to_string();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn read_hklm_dword(subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut hkey = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, None, KEY_READ, &mut hkey) }
        .ok()
        .ok()?;
    let guard = RegKeyGuard(hkey);

    let mut reg_type = REG_VALUE_TYPE(0);
    let mut val: u32 = 0;
    let mut byte_len = size_of::<u32>() as u32;
    unsafe {
        RegQueryValueExW(
            guard.0,
            value,
            None,
            Some(&mut reg_type),
            Some((&mut val as *mut u32).cast()),
            Some(&mut byte_len),
        )
    }
    .ok()
    .ok()?;
    (reg_type == REG_DWORD).then_some(val)
}

pub fn format_windows_version(
    product: &str,
    display_ver: &str,
    build: u32,
    ubr: Option<u32>,
) -> String {
    let name = if build >= 22_000 {
        product.replace("Windows 10", "Windows 11")
    } else {
        product.to_string()
    };
    let build_str = match ubr {
        Some(patch) => format!("Build {build}.{patch}"),
        None if build > 0 => format!("Build {build}"),
        None => String::new(),
    };
    [name.trim(), display_ver.trim(), build_str.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn format_memory_summary(used_mb: u64, total_mb: u64, load_pct: u32) -> String {
    if total_mb == 0 {
        return "n/a".to_string();
    }
    let used_gb = used_mb as f64 / 1024.0;
    let total_gb = total_mb as f64 / 1024.0;
    format!("{used_gb:.1} / {total_gb:.1} GB ({load_pct}%)")
}

fn read_gpus() -> Vec<String> {
    let mut all = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut dev = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(None, idx, &mut dev, 0) }.as_bool() {
            break;
        }
        idx += 1;
        if (dev.StateFlags.0 & DISPLAY_DEVICE_ACTIVE) == 0 {
            continue;
        }
        let end = dev
            .DeviceString
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(dev.DeviceString.len());
        let name = String::from_utf16_lossy(&dev.DeviceString[..end])
            .trim()
            .to_string();
        if !name.is_empty() && !all.contains(&name) {
            all.push(name);
        }
    }
    let real: Vec<String> = all
        .iter()
        .filter(|n| !n.contains("Microsoft Basic"))
        .cloned()
        .collect();
    if real.is_empty() { all } else { real }
}

pub fn refresh_memory(info: &mut SystemInfo) {
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() {
        let total_mb = mem.ullTotalPhys / (1024 * 1024);
        let avail_mb = mem.ullAvailPhys / (1024 * 1024);
        info.ram_total_mb = total_mb;
        info.ram_used_mb = total_mb.saturating_sub(avail_mb);
        info.ram_load_pct = mem.dwMemoryLoad;
    }
}

pub fn refresh_display_mode(info: &mut SystemInfo) {
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    if unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
        info.display_mode = format!(
            "{} × {} @ {} Hz",
            dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency
        );
    } else if info.display_mode.is_empty() {
        info.display_mode = "n/a".to_string();
    }
}

pub fn read_system_info() -> SystemInfo {
    let bios_key = w!("HARDWARE\\DESCRIPTION\\System\\BIOS");
    let cpu_key = w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0");
    let os_key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");

    let product = read_hklm_str(os_key, w!("ProductName")).unwrap_or_else(|| "Windows".to_string());
    let display_ver = read_hklm_str(os_key, w!("DisplayVersion")).unwrap_or_default();
    let build = read_hklm_str(os_key, w!("CurrentBuildNumber"))
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let ubr = read_hklm_dword(os_key, w!("UBR"));

    let mut info = SystemInfo {
        manufacturer: read_hklm_str(bios_key, w!("SystemManufacturer"))
            .unwrap_or_else(|| "n/a".to_string()),
        model: read_hklm_str(bios_key, w!("SystemProductName"))
            .unwrap_or_else(|| "n/a".to_string()),
        motherboard: read_hklm_str(bios_key, w!("BaseBoardProduct"))
            .unwrap_or_else(|| "n/a".to_string()),
        bios_version: read_hklm_str(bios_key, w!("BIOSVersion"))
            .unwrap_or_else(|| "n/a".to_string()),
        bios_date: read_hklm_str(bios_key, w!("BIOSReleaseDate")).unwrap_or_default(),
        cpu_name: read_hklm_str(cpu_key, w!("ProcessorNameString"))
            .unwrap_or_else(|| "n/a".to_string()),
        logical_cores: std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(0),
        gpus: read_gpus(),
        ram_total_mb: 0,
        ram_used_mb: 0,
        ram_load_pct: 0,
        display_mode: String::new(),
        os_display: format_windows_version(&product, &display_ver, build, ubr),
    };
    refresh_memory(&mut info);
    refresh_display_mode(&mut info);
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_windows_10_and_windows_11_versions() {
        assert_eq!(
            format_windows_version("Windows 10 Pro", "23H2", 22631, Some(4037)),
            "Windows 11 Pro · 23H2 · Build 22631.4037"
        );
        assert_eq!(
            format_windows_version("Windows 10 Home", "22H2", 19045, None),
            "Windows 10 Home · 22H2 · Build 19045"
        );
        assert_eq!(format_windows_version("Windows", "", 0, None), "Windows");
    }

    #[test]
    fn formats_memory_summary_safely() {
        assert_eq!(format_memory_summary(8192, 16384, 50), "8.0 / 16.0 GB (50%)");
        assert_eq!(format_memory_summary(0, 0, 0), "n/a");
    }
}
