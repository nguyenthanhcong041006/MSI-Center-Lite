use std::ffi::c_void;

use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eCommunications, eConsole,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!("CoInitializeEx failed (HRESULT 0x{:08X})", hr.0 as u32))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct CoTaskMemGuard(*mut c_void);

impl Drop for CoTaskMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(Some(self.0));
            }
        }
    }
}

fn device_id(dev: &IMMDevice) -> Option<String> {
    let pwstr = unsafe { dev.GetId() }.ok()?;
    let _guard = CoTaskMemGuard(pwstr.0.cast());
    unsafe { pwstr.to_string() }.ok()
}

fn open_capture_device(enumerator: &IMMDeviceEnumerator, role: ERole) -> Option<IMMDevice> {
    unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, role) }.ok()
}

fn endpoint_volume(dev: &IMMDevice) -> Result<IAudioEndpointVolume, String> {
    unsafe { dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) }
        .map_err(|e| format!("Failed to activate microphone endpoint volume: {e}"))
}

pub fn get_mic_muted() -> Option<bool> {
    let _com = ComGuard::init().ok()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    for role in [eCommunications, eConsole] {
        if let Some(dev) = open_capture_device(&enumerator, role)
            && let Ok(vol) = endpoint_volume(&dev)
            && let Ok(muted) = unsafe { vol.GetMute() }
        {
            return Some(muted.as_bool());
        }
    }
    None
}

pub fn set_mic_muted(muted: bool) -> Result<(), String> {
    let _com = ComGuard::init()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("Failed to create MMDeviceEnumerator: {e}"))?;

    let mut seen_ids = Vec::new();
    let mut updated = 0usize;
    let mut last_err = None;

    for role in [eConsole, eCommunications] {
        let Some(dev) = open_capture_device(&enumerator, role) else {
            continue;
        };
        if let Some(id) = device_id(&dev) {
            if seen_ids.contains(&id) {
                continue;
            }
            seen_ids.push(id);
        }
        match endpoint_volume(&dev).and_then(|vol| {
            unsafe { vol.SetMute(muted, std::ptr::null()) }
                .map_err(|e| format!("IAudioEndpointVolume::SetMute failed: {e}"))
        }) {
            Ok(()) => updated += 1,
            Err(e) => last_err = Some(e),
        }
    }

    if updated > 0 {
        Ok(())
    } else {
        Err(last_err.unwrap_or_else(|| "No active microphone device found".to_string()))
    }
}
