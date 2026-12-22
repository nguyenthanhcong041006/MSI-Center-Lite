use std::ffi::c_void;
use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{E_ACCESSDENIED, RPC_E_CHANGED_MODE, RPC_E_TOO_LATE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoInitializeSecurity, CoSetProxyBlanket, CoUninitialize, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayGetLBound,
    SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
    SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VT_ARRAY, VT_BSTR, VT_UI1, VT_UNKNOWN, VariantClear, VariantInit,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_E_ACCESS_DENIED, WBEM_E_INVALID_CLASS,
    WBEM_E_INVALID_NAMESPACE, WBEM_E_NOT_FOUND, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WbemLocator,
};
use windows::core::{BSTR, HSTRING, IUnknown, Interface, w};

use super::{HardwareError, ProbeEntry, ProbeReport};

const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;
const PACKAGE_LEN: usize = 32;
const MSI_SERVICES: [&str; 3] = [
    "MSI_Central_Service",
    "MSI Foundation Service",
    "MSI Sendevsvc",
];

pub(crate) fn map_hresult(code: i32, context: &str) -> HardwareError {
    if code == E_ACCESSDENIED.0 || code == WBEM_E_ACCESS_DENIED.0 {
        HardwareError::AccessDenied
    } else if code == WBEM_E_NOT_FOUND.0
        || code == WBEM_E_INVALID_CLASS.0
        || code == WBEM_E_INVALID_NAMESPACE.0
    {
        HardwareError::UnsupportedModel(format!("{context} (HRESULT 0x{:08X})", code as u32))
    } else {
        HardwareError::WmiFailure(format!("{context} (HRESULT 0x{:08X})", code as u32))
    }
}

pub(crate) fn slice_to_package32(bytes: &[u8]) -> Result<[u8; 32], HardwareError> {
    if bytes.len() != PACKAGE_LEN {
        return Err(HardwareError::InvalidPayload(format!(
            "expected {PACKAGE_LEN} bytes, got {}",
            bytes.len()
        )));
    }
    let mut out = [0u8; PACKAGE_LEN];
    out.copy_from_slice(bytes);
    Ok(out)
}

pub(crate) fn make_probe_input(subfeature: u8) -> [u8; 32] {
    let mut buf = [0u8; PACKAGE_LEN];
    buf[0] = subfeature;
    buf
}

pub(crate) fn ensure_read_only_method(method: &str) -> Result<(), HardwareError> {
    if method.starts_with("Get_") || method == "GetPackage" {
        Ok(())
    } else {
        Err(HardwareError::WmiFailure(format!(
            "refusing non-read-only WMI method '{method}' in read-only client"
        )))
    }
}

fn map_win_err(err: windows::core::Error, context: &str) -> HardwareError {
    map_hresult(err.code().0, context)
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, HardwareError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Caller already initialized COM in another apartment; do not uninitialize it.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(map_hresult(hr.0, "CoInitializeEx"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct ScHandleGuard(SC_HANDLE);

impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

struct VariantGuard(VARIANT);

impl VariantGuard {
    fn new() -> Self {
        Self(unsafe { VariantInit() })
    }
}

impl Drop for VariantGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

struct SafeArrayGuard(*mut SAFEARRAY);

impl SafeArrayGuard {
    fn into_raw(mut self) -> *mut SAFEARRAY {
        let ptr = self.0;
        self.0 = std::ptr::null_mut();
        ptr
    }
}

impl Drop for SafeArrayGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = SafeArrayDestroy(self.0);
            }
        }
    }
}

struct SafeArrayLockGuard(*const SAFEARRAY);

impl SafeArrayLockGuard {
    unsafe fn lock(psa: *const SAFEARRAY) -> Result<(Self, *mut c_void), HardwareError> {
        let mut data: *mut c_void = std::ptr::null_mut();
        unsafe { SafeArrayAccessData(psa, &mut data) }
            .map_err(|e| map_win_err(e, "SafeArrayAccessData"))?;
        Ok((Self(psa), data))
    }
}

impl Drop for SafeArrayLockGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = SafeArrayUnaccessData(self.0);
        }
    }
}

fn variant_from_bytes(bytes: &[u8; PACKAGE_LEN]) -> Result<VariantGuard, HardwareError> {
    let psa = unsafe { SafeArrayCreateVector(VT_UI1, 0, PACKAGE_LEN as u32) };
    if psa.is_null() {
        return Err(HardwareError::WmiFailure(
            "SafeArrayCreateVector returned null".to_string(),
        ));
    }
    let array_guard = SafeArrayGuard(psa);
    {
        let (_lock, data_ptr) = unsafe { SafeArrayLockGuard::lock(array_guard.0)? };
        if data_ptr.is_null() {
            return Err(HardwareError::WmiFailure(
                "SafeArrayAccessData returned null pointer".to_string(),
            ));
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data_ptr.cast::<u8>(), PACKAGE_LEN);
        }
    }

    let mut var = VariantGuard::new();
    unsafe {
        let inner = &mut *var.0.Anonymous.Anonymous;
        inner.vt = VARENUM(VT_ARRAY.0 | VT_UI1.0);
        inner.Anonymous.parray = array_guard.into_raw();
    }
    Ok(var)
}

fn variant_from_unknown(obj: IUnknown) -> VariantGuard {
    let mut var = VariantGuard::new();
    unsafe {
        let inner = &mut *var.0.Anonymous.Anonymous;
        inner.vt = VT_UNKNOWN;
        inner.Anonymous.punkVal = ManuallyDrop::new(Some(obj));
    }
    var
}

fn read_package32_from_out_params(out_params: &IWbemClassObject) -> Result<[u8; 32], HardwareError> {
    let mut data_var = VariantGuard::new();
    unsafe { out_params.Get(w!("Data"), 0, &mut data_var.0, None, None) }
        .map_err(|e| map_win_err(e, "out_params.Get(\"Data\")"))?;

    let pkg_obj: IWbemClassObject = unsafe {
        let inner = &*data_var.0.Anonymous.Anonymous;
        if inner.vt != VT_UNKNOWN {
            return Err(HardwareError::InvalidPayload(format!(
                "expected VT_UNKNOWN for Data, got vt={}",
                inner.vt.0
            )));
        }
        let unk = inner
            .Anonymous
            .punkVal
            .as_ref()
            .ok_or_else(|| HardwareError::InvalidPayload("Data IUnknown is null".to_string()))?;
        unk.cast::<IWbemClassObject>()
            .map_err(|e| map_win_err(e, "Data.cast::<IWbemClassObject>()"))?
    };

    let mut bytes_var = VariantGuard::new();
    unsafe { pkg_obj.Get(w!("Bytes"), 0, &mut bytes_var.0, None, None) }
        .map_err(|e| map_win_err(e, "Package_32.Get(\"Bytes\")"))?;

    let expected_vt = VARENUM(VT_ARRAY.0 | VT_UI1.0);
    unsafe {
        let inner = &*bytes_var.0.Anonymous.Anonymous;
        if inner.vt != expected_vt {
            return Err(HardwareError::InvalidPayload(format!(
                "expected VT_ARRAY|VT_UI1 for Bytes, got vt={}",
                inner.vt.0
            )));
        }
        let psa = inner.Anonymous.parray;
        if psa.is_null() {
            return Err(HardwareError::InvalidPayload(
                "Bytes SAFEARRAY pointer is null".to_string(),
            ));
        }

        let lbound = SafeArrayGetLBound(psa, 1)
            .map_err(|e| map_win_err(e, "SafeArrayGetLBound"))?;
        let ubound = SafeArrayGetUBound(psa, 1)
            .map_err(|e| map_win_err(e, "SafeArrayGetUBound"))?;
        if ubound < lbound {
            return Err(HardwareError::InvalidPayload(format!(
                "invalid SAFEARRAY bounds [{lbound}..={ubound}]"
            )));
        }
        let len = (i64::from(ubound) - i64::from(lbound) + 1) as usize;

        let (_lock, data_ptr) = SafeArrayLockGuard::lock(psa)?;
        if data_ptr.is_null() {
            return Err(HardwareError::InvalidPayload(
                "Bytes SAFEARRAY data pointer is null".to_string(),
            ));
        }
        let slice = std::slice::from_raw_parts(data_ptr.cast::<u8>(), len);
        slice_to_package32(slice)
    }
}

pub struct MsiWmiClient {
    services: IWbemServices,
    msi_class: IWbemClassObject,
    package32_class: IWbemClassObject,
    instance_path: BSTR,
    // Keep _com last so all COM interface pointers drop before CoUninitialize().
    _com: ComGuard,
}

impl MsiWmiClient {
    pub fn connect() -> Result<Self, HardwareError> {
        let com = ComGuard::init()?;

        let sec_res = unsafe {
            CoInitializeSecurity(
                None,
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            )
        };
        if let Err(err) = sec_res
            && err.code() != RPC_E_TOO_LATE
        {
            return Err(map_win_err(err, "CoInitializeSecurity"));
        }

        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| map_win_err(e, "CoCreateInstance(WbemLocator)"))?;

        let services = unsafe {
            locator.ConnectServer(
                &BSTR::from("ROOT\\WMI"),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
        }
        .map_err(|e| map_win_err(e, "ConnectServer(ROOT\\WMI)"))?;

        unsafe {
            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                None,
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )
        }
        .map_err(|e| map_win_err(e, "CoSetProxyBlanket"))?;

        let enumerator = unsafe {
            services.CreateInstanceEnum(
                &BSTR::from("MSI_ACPI"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }
        .map_err(|e| map_win_err(e, "CreateInstanceEnum(MSI_ACPI)"))?;

        let mut objects: [Option<IWbemClassObject>; 1] = [None];
        let mut returned: u32 = 0;
        let next_hr = unsafe { enumerator.Next(-1, &mut objects, &mut returned) };
        if next_hr.is_err() {
            return Err(map_hresult(next_hr.0, "IEnumWbemClassObject::Next(MSI_ACPI)"));
        }
        let instance = if returned > 0 {
            objects[0].take()
        } else {
            None
        }
        .ok_or_else(|| {
            HardwareError::UnsupportedModel("MSI_ACPI returned no instances".to_string())
        })?;

        let mut relpath_var = VariantGuard::new();
        unsafe { instance.Get(w!("__RELPATH"), 0, &mut relpath_var.0, None, None) }
            .map_err(|e| map_win_err(e, "MSI_ACPI.Get(\"__RELPATH\")"))?;

        let instance_path = unsafe {
            let inner = &*relpath_var.0.Anonymous.Anonymous;
            if inner.vt != VT_BSTR {
                return Err(HardwareError::WmiFailure(format!(
                    "expected VT_BSTR for __RELPATH, got vt={}",
                    inner.vt.0
                )));
            }
            (*inner.Anonymous.bstrVal).clone()
        };

        let mut msi_class: Option<IWbemClassObject> = None;
        unsafe {
            services.GetObject(
                &BSTR::from("MSI_ACPI"),
                Default::default(),
                None,
                Some(&mut msi_class),
                None,
            )
        }
        .map_err(|e| map_win_err(e, "GetObject(MSI_ACPI)"))?;
        let msi_class = msi_class.ok_or_else(|| {
            HardwareError::UnsupportedModel("GetObject(MSI_ACPI) returned null".to_string())
        })?;

        let mut package32_class: Option<IWbemClassObject> = None;
        unsafe {
            services.GetObject(
                &BSTR::from("Package_32"),
                Default::default(),
                None,
                Some(&mut package32_class),
                None,
            )
        }
        .map_err(|e| map_win_err(e, "GetObject(Package_32)"))?;
        let package32_class = package32_class.ok_or_else(|| {
            HardwareError::UnsupportedModel("GetObject(Package_32) returned null".to_string())
        })?;

        Ok(Self {
            services,
            msi_class,
            package32_class,
            instance_path,
            _com: com,
        })
    }

    pub fn invoke_get(
        &self,
        method: &str,
        input: Option<[u8; 32]>,
    ) -> Result<[u8; 32], HardwareError> {
        ensure_read_only_method(method)?;

        let method_h = HSTRING::from(method);
        let mut in_params_class: Option<IWbemClassObject> = None;
        unsafe {
            self.msi_class
                .GetMethod(&method_h, 0, &mut in_params_class, std::ptr::null_mut())
        }
            .map_err(|e| map_win_err(e, &format!("GetMethod({method})")))?;

        let in_params = if let Some(in_cls) = in_params_class {
            let in_instance = unsafe { in_cls.SpawnInstance(0) }
                .map_err(|e| map_win_err(e, &format!("{method} in_params.SpawnInstance")))?;
            let pkg_instance = unsafe { self.package32_class.SpawnInstance(0) }
                .map_err(|e| map_win_err(e, "Package_32.SpawnInstance"))?;

            let bytes = input.unwrap_or([0u8; PACKAGE_LEN]);
            let bytes_var = variant_from_bytes(&bytes)?;
            unsafe { pkg_instance.Put(w!("Bytes"), 0, &bytes_var.0, 0) }
                .map_err(|e| map_win_err(e, "Package_32.Put(\"Bytes\")"))?;

            let pkg_unk = pkg_instance
                .cast::<IUnknown>()
                .map_err(|e| map_win_err(e, "Package_32.cast::<IUnknown>()"))?;
            let data_var = variant_from_unknown(pkg_unk);
            unsafe { in_instance.Put(w!("Data"), 0, &data_var.0, 0) }
                .map_err(|e| map_win_err(e, &format!("{method} in_params.Put(\"Data\")")))?;

            Some(in_instance)
        } else {
            None
        };

        let mut out_params: Option<IWbemClassObject> = None;
        unsafe {
            self.services.ExecMethod(
                &self.instance_path,
                &BSTR::from(method),
                Default::default(),
                None,
                in_params.as_ref(),
                Some(&mut out_params),
                None,
            )
        }
        .map_err(|e| map_win_err(e, &format!("ExecMethod({method})")))?;

        let out_params = out_params.ok_or_else(|| {
            HardwareError::InvalidPayload(format!("ExecMethod({method}) returned null out_params"))
        })?;

        read_package32_from_out_params(&out_params)
    }

    fn probe_range(&self, method: &str, range: std::ops::RangeInclusive<u8>) -> Vec<ProbeEntry> {
        range
            .map(|sub| {
                let res = self.invoke_get(method, Some(make_probe_input(sub)));
                (sub, res)
            })
            .collect()
    }

    pub fn run_probe(&self) -> ProbeReport {
        ProbeReport {
            ec_raw: self.invoke_get("Get_EC", None),
            wmi_raw: self.invoke_get("Get_WMI", None),
            battery_raw: self.probe_range("Get_MasterBattery", 0..=3),
            thermal_raw: self.probe_range("Get_Thermal", 0..=3),
            fan_raw: self.probe_range("Get_Fan", 0..=3),
            temp_raw: self.probe_range("Get_Temperature", 0..=3),
            device_raw: self.probe_range("Get_Device", 0..=2),
            power_raw: self.probe_range("Get_Power", 0..=2),
            running_msi_services: running_msi_services(),
        }
    }
}

pub fn running_msi_services() -> Vec<String> {
    let Ok(scm) = (unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }) else {
        return Vec::new();
    };
    let scm_guard = ScHandleGuard(scm);

    let mut running = Vec::new();
    for name in MSI_SERVICES {
        let name_h = HSTRING::from(name);
        let Ok(svc) = (unsafe { OpenServiceW(scm_guard.0, &name_h, SERVICE_QUERY_STATUS) }) else {
            continue;
        };
        let svc_guard = ScHandleGuard(svc);

        let mut status = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(svc_guard.0, &mut status) }.is_ok()
            && status.dwCurrentState == SERVICE_RUNNING
        {
            running.push(name.to_string());
        }
    }
    running
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_access_denied_hresult_to_access_denied() {
        assert_eq!(
            map_hresult(0x80070005u32 as i32, "test"),
            HardwareError::AccessDenied
        );
        assert_eq!(
            map_hresult(WBEM_E_ACCESS_DENIED.0, "test"),
            HardwareError::AccessDenied
        );
    }

    #[test]
    fn maps_not_found_hresult_to_unsupported_model() {
        for hr in [
            WBEM_E_NOT_FOUND.0,
            WBEM_E_INVALID_CLASS.0,
            WBEM_E_INVALID_NAMESPACE.0,
        ] {
            assert!(matches!(
                map_hresult(hr, "MSI_ACPI"),
                HardwareError::UnsupportedModel(_)
            ));
        }
    }

    #[test]
    fn rejects_short_or_long_wmi_byte_slice() {
        assert!(matches!(
            slice_to_package32(&[0u8; 31]),
            Err(HardwareError::InvalidPayload(_))
        ));
        assert!(matches!(
            slice_to_package32(&[0u8; 33]),
            Err(HardwareError::InvalidPayload(_))
        ));
        let mut expected = [0u8; 32];
        expected[0] = 0xAB;
        expected[31] = 0xCD;
        assert_eq!(slice_to_package32(&expected), Ok(expected));
    }

    #[test]
    fn rejects_non_get_method_names() {
        assert_eq!(ensure_read_only_method("Get_EC"), Ok(()));
        assert_eq!(ensure_read_only_method("GetPackage"), Ok(()));
        assert!(ensure_read_only_method("Set_EC").is_err());
        assert!(ensure_read_only_method("Set_MasterBattery").is_err());
    }

    #[test]
    fn formats_probe_report_with_hex_ascii_and_errors() {
        let mut ec = [0u8; 32];
        ec[0] = 0x80;
        ec[1..5].copy_from_slice(b"1552");

        let report = ProbeReport {
            ec_raw: Ok(ec),
            wmi_raw: Err(HardwareError::InvalidPayload("bad length".to_string())),
            battery_raw: vec![(0, Ok([0xAA; 32]))],
            thermal_raw: vec![],
            fan_raw: vec![],
            temp_raw: vec![],
            device_raw: vec![],
            power_raw: vec![],
            running_msi_services: vec!["MSI_Central_Service".to_string()],
        };

        let text = report.format_report();
        assert!(text.contains("MSI_Central_Service"));
        assert!(text.contains("Get_EC: 80 31 35 35 32"));
        assert!(text.contains("|.1552"));
        assert!(text.contains("Get_WMI: ERROR"));
        assert!(text.contains("Get_MasterBattery[0x00]: AA AA"));
    }
}
