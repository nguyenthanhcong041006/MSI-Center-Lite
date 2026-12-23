use std::ffi::c_void;
use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{
    E_ACCESSDENIED, RPC_E_CHANGED_MODE, RPC_E_TOO_LATE, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoInitializeSecurity, CoSetProxyBlanket, CoUninitialize, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_CALL, RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayGetDim,
    SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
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

use super::msi_protocol::{
    EC_REG_COOLER_BOOST, EC_REG_FAN_MODE, EC_REG_SHIFT_MODE, EC_REG_SUPER_BATTERY, EC_REG_WEBCAM,
    EcInfo, ThermalState, charge_limit_reg, encode_charge_limit, encode_cooler_boost,
    encode_get_data, encode_set_data, encode_thermal_writes, encode_webcam, parse_charge_limit,
    parse_cooler_boost, parse_data_byte, parse_ec_version, parse_fan_rpms, parse_temperatures,
    parse_thermal_mode, parse_webcam,
};
use super::{
    ChargeLimit, HardwareCapabilities, HardwareError, LaptopHardware, MsiTelemetry, ProbeEntry,
    ProbeReport, ThermalMode,
};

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

pub(crate) fn ensure_allowed_write_method(method: &str) -> Result<(), HardwareError> {
    if method == "Set_Data" {
        Ok(())
    } else {
        Err(HardwareError::WmiFailure(format!(
            "refusing unverified WMI write method '{method}' (only Set_Data is verified)"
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
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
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

        let dims = SafeArrayGetDim(psa);
        if dims != 1 {
            return Err(HardwareError::InvalidPayload(format!(
                "expected 1D SAFEARRAY for Bytes, got {dims}D"
            )));
        }
        let lbound =
            SafeArrayGetLBound(psa, 1).map_err(|e| map_win_err(e, "SafeArrayGetLBound"))?;
        let ubound =
            SafeArrayGetUBound(psa, 1).map_err(|e| map_win_err(e, "SafeArrayGetUBound"))?;
        if ubound < lbound {
            return Err(HardwareError::InvalidPayload(format!(
                "invalid SAFEARRAY bounds [{lbound}..={ubound}]"
            )));
        }
        let len = (i64::from(ubound) - i64::from(lbound) + 1) as usize;
        if len != PACKAGE_LEN {
            return Err(HardwareError::InvalidPayload(format!(
                "expected {PACKAGE_LEN} bytes in SAFEARRAY, got {len}"
            )));
        }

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

pub trait WmiTransport {
    fn invoke_get(&self, method: &str, input: Option<[u8; 32]>) -> Result<[u8; 32], HardwareError>;
    fn invoke_set(&self, method: &str, input: [u8; 32]) -> Result<[u8; 32], HardwareError>;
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
            return Err(map_hresult(
                next_hr.0,
                "IEnumWbemClassObject::Next(MSI_ACPI)",
            ));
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

    fn exec_package32(
        &self,
        method: &str,
        input: Option<[u8; 32]>,
    ) -> Result<[u8; 32], HardwareError> {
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

    pub fn invoke_get(
        &self,
        method: &str,
        input: Option<[u8; 32]>,
    ) -> Result<[u8; 32], HardwareError> {
        ensure_read_only_method(method)?;
        self.exec_package32(method, input)
    }

    pub fn invoke_set(&self, method: &str, input: [u8; 32]) -> Result<[u8; 32], HardwareError> {
        ensure_allowed_write_method(method)?;
        self.exec_package32(method, Some(input))
    }

    fn probe_range(&self, method: &str, range: std::ops::RangeInclusive<u8>) -> Vec<ProbeEntry> {
        range
            .map(|sub| {
                let res = self.invoke_get(method, Some(make_probe_input(sub)));
                (sub, res)
            })
            .collect()
    }

    fn probe_list(&self, method: &str, subfeatures: &[u8]) -> Vec<ProbeEntry> {
        subfeatures
            .iter()
            .map(|&sub| {
                let res = self.invoke_get(method, Some(make_probe_input(sub)));
                (sub, res)
            })
            .collect()
    }

    pub fn run_probe(&self) -> ProbeReport {
        ProbeReport {
            ec_raw: self.invoke_get("Get_EC", None),
            wmi_raw: self.invoke_get("Get_WMI", None),
            battery_raw: self.probe_range("Get_MasterBattery", 0..=7),
            thermal_raw: self.probe_range("Get_Thermal", 0..=7),
            fan_raw: self.probe_range("Get_Fan", 0..=3),
            temp_raw: self.probe_range("Get_Temperature", 0..=3),
            device_raw: self.probe_range("Get_Device", 0..=2),
            power_raw: self.probe_range("Get_Power", 0..=2),
            ap_raw: self.probe_range("Get_AP", 0..=7),
            bios_raw: self.probe_range("Get_BIOS", 0..=3),
            data_raw: self.probe_list(
                "Get_Data",
                &[
                    0x00, 0x01, 0x2E, 0x98, 0xD2, 0xD3, 0xD4, 0xD7, 0xE8, 0xEB, 0xEF, 0xF4,
                ],
            ),
            running_msi_services: running_msi_services(),
        }
    }
}

impl WmiTransport for MsiWmiClient {
    fn invoke_get(&self, method: &str, input: Option<[u8; 32]>) -> Result<[u8; 32], HardwareError> {
        MsiWmiClient::invoke_get(self, method, input)
    }

    fn invoke_set(&self, method: &str, input: [u8; 32]) -> Result<[u8; 32], HardwareError> {
        MsiWmiClient::invoke_set(self, method, input)
    }
}

pub struct MsiHardware<T = MsiWmiClient> {
    transport: T,
    ec_info: EcInfo,
    caps: HardwareCapabilities,
}

impl MsiHardware<MsiWmiClient> {
    pub fn connect() -> Result<Self, HardwareError> {
        let client = MsiWmiClient::connect()?;
        Self::from_transport(client)
    }
}

impl<T: WmiTransport> MsiHardware<T> {
    pub(crate) fn from_transport(transport: T) -> Result<Self, HardwareError> {
        let ec_raw = transport.invoke_get("Get_EC", None)?;
        let ec_info = parse_ec_version(&ec_raw)?;
        let cl_reg = charge_limit_reg(&ec_info);

        // Probe registers before enabling write capabilities on untested MSI EC generations.
        let temperature = opt_or_access_denied(
            transport
                .invoke_get("Get_Temperature", Some(make_probe_input(0x00)))
                .and_then(|raw| parse_temperatures(&raw)),
        )?
        .is_some();
        let fan_rpm = opt_or_access_denied(
            transport
                .invoke_get("Get_Fan", Some(make_probe_input(0x00)))
                .and_then(|raw| parse_fan_rpms(&raw)),
        )?
        .is_some();
        let charge_limit = opt_or_access_denied(
            transport
                .invoke_get("Get_Data", Some(encode_get_data(cl_reg)))
                .and_then(|raw| parse_charge_limit(&raw)),
        )?
        .is_some();
        let cooler_boost = opt_or_access_denied(
            transport
                .invoke_get("Get_Data", Some(encode_get_data(EC_REG_COOLER_BOOST)))
                .and_then(|raw| parse_cooler_boost(&raw)),
        )?
        .is_some();
        let webcam = opt_or_access_denied(Self::read_reg_from(&transport, EC_REG_WEBCAM))?
            .is_some_and(|b| b != 0x00 && b != 0xFF);
        let thermal_mode = opt_or_access_denied(
            Self::read_thermal_state_from(&transport).and_then(parse_thermal_mode),
        )?
        .is_some();

        Ok(Self {
            transport,
            ec_info,
            caps: HardwareCapabilities {
                charge_limit,
                thermal_mode,
                cooler_boost,
                webcam,
                fan_rpm,
                temperature,
            },
        })
    }

    fn read_reg_from(transport: &T, reg: u8) -> Result<u8, HardwareError> {
        let raw = transport.invoke_get("Get_Data", Some(encode_get_data(reg)))?;
        parse_data_byte(&raw, reg)
    }

    fn read_thermal_state_from(transport: &T) -> Result<ThermalState, HardwareError> {
        Ok(ThermalState {
            shift: Self::read_reg_from(transport, EC_REG_SHIFT_MODE)?,
            fan_mode: Self::read_reg_from(transport, EC_REG_FAN_MODE)?,
            super_battery: Self::read_reg_from(transport, EC_REG_SUPER_BATTERY)?,
        })
    }

    pub fn ec_info(&self) -> &EcInfo {
        &self.ec_info
    }

    fn read_reg(&self, reg: u8) -> Result<u8, HardwareError> {
        Self::read_reg_from(&self.transport, reg)
    }

    fn write_reg(&self, reg: u8, value: u8) -> Result<(), HardwareError> {
        let _ = self
            .transport
            .invoke_set("Set_Data", encode_set_data(reg, value))?;
        Ok(())
    }

    fn read_thermal_state(&self) -> Result<ThermalState, HardwareError> {
        Self::read_thermal_state_from(&self.transport)
    }
}

fn opt_or_access_denied<U>(res: Result<U, HardwareError>) -> Result<Option<U>, HardwareError> {
    match res {
        Ok(v) => Ok(Some(v)),
        Err(HardwareError::AccessDenied) => Err(HardwareError::AccessDenied),
        Err(_) => Ok(None),
    }
}

impl<T: WmiTransport> LaptopHardware for MsiHardware<T> {
    fn capabilities(&self) -> HardwareCapabilities {
        self.caps
    }

    fn read_telemetry(&self) -> Result<MsiTelemetry, HardwareError> {
        let temps = opt_or_access_denied(
            self.transport
                .invoke_get("Get_Temperature", Some(make_probe_input(0x00)))
                .and_then(|raw| parse_temperatures(&raw)),
        )?;
        let fan_rpms = opt_or_access_denied(
            self.transport
                .invoke_get("Get_Fan", Some(make_probe_input(0x00)))
                .and_then(|raw| parse_fan_rpms(&raw)),
        )?
        .unwrap_or_default();

        let cl_reg = charge_limit_reg(&self.ec_info);
        let charge_limit = opt_or_access_denied(
            self.transport
                .invoke_get("Get_Data", Some(encode_get_data(cl_reg)))
                .and_then(|raw| parse_charge_limit(&raw)),
        )?;

        let cooler_boost = opt_or_access_denied(
            self.transport
                .invoke_get("Get_Data", Some(encode_get_data(EC_REG_COOLER_BOOST)))
                .and_then(|raw| parse_cooler_boost(&raw)),
        )?;

        let webcam_enabled = if self.caps.webcam {
            opt_or_access_denied(
                self.transport
                    .invoke_get("Get_Data", Some(encode_get_data(EC_REG_WEBCAM)))
                    .and_then(|raw| parse_webcam(&raw)),
            )?
        } else {
            None
        };

        let thermal_mode = opt_or_access_denied(
            self.read_thermal_state().and_then(parse_thermal_mode),
        )?;

        Ok(MsiTelemetry {
            ec_version: self.ec_info.version.clone(),
            cpu_temp_c: temps.as_ref().and_then(|t| t.cpu_c),
            gpu_temp_c: temps.as_ref().and_then(|t| t.gpu_c),
            fan_rpms,
            charge_limit,
            thermal_mode,
            cooler_boost,
            webcam_enabled,
        })
    }

    fn set_charge_limit(&self, limit: ChargeLimit) -> Result<(), HardwareError> {
        if !self.caps.charge_limit {
            return Err(HardwareError::UnsupportedModel(
                "charge limit register not verified on this EC".to_string(),
            ));
        }
        let reg = charge_limit_reg(&self.ec_info);
        let _ = self
            .transport
            .invoke_set("Set_Data", encode_charge_limit(reg, limit))?;
        let readback_raw = self
            .transport
            .invoke_get("Get_Data", Some(encode_get_data(reg)))?;
        let readback = parse_charge_limit(&readback_raw)?;
        if readback != limit {
            return Err(HardwareError::WmiFailure(format!(
                "charge limit readback mismatch: requested {limit}, EC[0x{reg:02X}] reported {readback}"
            )));
        }
        Ok(())
    }

    fn set_thermal_mode(&self, mode: ThermalMode) -> Result<(), HardwareError> {
        if !self.caps.thermal_mode {
            return Err(HardwareError::UnsupportedModel(
                "thermal mode registers not verified on this EC".to_string(),
            ));
        }
        let current_eb = self.read_reg(EC_REG_SUPER_BATTERY)?;
        for (reg, val) in encode_thermal_writes(mode, current_eb) {
            self.write_reg(reg, val)?;
        }
        let state = self.read_thermal_state()?;
        let readback = parse_thermal_mode(state)?;
        if readback != mode {
            return Err(HardwareError::WmiFailure(format!(
                "thermal mode readback mismatch: requested {mode}, got {readback}"
            )));
        }
        Ok(())
    }

    fn set_cooler_boost(&self, on: bool) -> Result<(), HardwareError> {
        if !self.caps.cooler_boost {
            return Err(HardwareError::UnsupportedModel(
                "cooler boost register not verified on this EC".to_string(),
            ));
        }
        let current = self.read_reg(EC_REG_COOLER_BOOST)?;
        let _ = self
            .transport
            .invoke_set("Set_Data", encode_cooler_boost(current, on))?;
        let readback_raw = self
            .transport
            .invoke_get("Get_Data", Some(encode_get_data(EC_REG_COOLER_BOOST)))?;
        let readback = parse_cooler_boost(&readback_raw)?;
        if readback != on {
            return Err(HardwareError::WmiFailure(format!(
                "cooler boost readback mismatch: requested {on}, EC[0x{EC_REG_COOLER_BOOST:02X}] reported {readback}"
            )));
        }
        Ok(())
    }

    fn set_webcam(&self, enabled: bool) -> Result<(), HardwareError> {
        if !self.caps.webcam {
            return Err(HardwareError::UnsupportedModel(
                "webcam register not verified on this EC".to_string(),
            ));
        }
        let current = self.read_reg(EC_REG_WEBCAM)?;
        let _ = self
            .transport
            .invoke_set("Set_Data", encode_webcam(current, enabled))?;
        let readback_raw = self
            .transport
            .invoke_get("Get_Data", Some(encode_get_data(EC_REG_WEBCAM)))?;
        let readback = parse_webcam(&readback_raw)?;
        if readback != enabled {
            return Err(HardwareError::WmiFailure(format!(
                "webcam readback mismatch: requested {enabled}, EC[0x{EC_REG_WEBCAM:02X}] reported {readback}"
            )));
        }
        Ok(())
    }
}

pub struct FallbackHardware {
    reason: HardwareError,
}

impl FallbackHardware {
    pub fn new(reason: HardwareError) -> Self {
        Self { reason }
    }
}

impl LaptopHardware for FallbackHardware {
    fn capabilities(&self) -> HardwareCapabilities {
        HardwareCapabilities {
            charge_limit: false,
            thermal_mode: false,
            cooler_boost: false,
            webcam: false,
            fan_rpm: false,
            temperature: false,
        }
    }

    fn read_telemetry(&self) -> Result<MsiTelemetry, HardwareError> {
        Err(self.reason.clone())
    }

    fn set_charge_limit(&self, _limit: ChargeLimit) -> Result<(), HardwareError> {
        Err(self.reason.clone())
    }

    fn set_thermal_mode(&self, _mode: ThermalMode) -> Result<(), HardwareError> {
        Err(self.reason.clone())
    }

    fn set_cooler_boost(&self, _on: bool) -> Result<(), HardwareError> {
        Err(self.reason.clone())
    }

    fn set_webcam(&self, _enabled: bool) -> Result<(), HardwareError> {
        Err(self.reason.clone())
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
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    struct MockTransport {
        regs: RefCell<HashMap<u8, u8>>,
        ignore_writes: bool,
    }

    impl MockTransport {
        fn modern_15() -> Self {
            let mut regs = HashMap::new();
            regs.insert(0x2E, 0x0B);
            regs.insert(0x98, 0x02);
            regs.insert(0xD2, 0xC0);
            regs.insert(0xD4, 0x0D);
            regs.insert(0xD7, 0xD0);
            regs.insert(0xEB, 0x80);
            Self {
                regs: RefCell::new(regs),
                ignore_writes: false,
            }
        }
    }

    impl WmiTransport for MockTransport {
        fn invoke_get(
            &self,
            method: &str,
            input: Option<[u8; 32]>,
        ) -> Result<[u8; 32], HardwareError> {
            ensure_read_only_method(method)?;
            let mut out = [0u8; 32];
            out[0] = 0x01;
            match method {
                "Get_EC" => {
                    out[1] = 0x81;
                    out[2..14].copy_from_slice(b"1552EMS1.118");
                }
                "Get_Temperature" => {
                    out[1] = 60;
                }
                "Get_Fan" => {
                    out[1..3].copy_from_slice(&0x00A0u16.to_be_bytes());
                }
                "Get_Data" => {
                    let reg = input.unwrap_or([0u8; 32])[0];
                    out[1] = *self.regs.borrow().get(&reg).unwrap_or(&0x00);
                }
                _ => out[0] = 0x00,
            }
            Ok(out)
        }

        fn invoke_set(&self, method: &str, input: [u8; 32]) -> Result<[u8; 32], HardwareError> {
            ensure_allowed_write_method(method)?;
            if !self.ignore_writes {
                self.regs.borrow_mut().insert(input[0], input[1]);
            }
            let mut out = [0u8; 32];
            out[0] = 0x01;
            Ok(out)
        }
    }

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
    fn rejects_unverified_write_methods() {
        assert_eq!(ensure_allowed_write_method("Set_Data"), Ok(()));
        assert!(ensure_allowed_write_method("Set_EC").is_err());
        assert!(ensure_allowed_write_method("Set_MasterBattery").is_err());
        assert!(ensure_allowed_write_method("Set_Thermal").is_err());
        assert!(ensure_allowed_write_method("Get_Data").is_err());
    }

    #[test]
    fn fallback_hardware_reports_unsupported_without_panicking() {
        let fb = FallbackHardware::new(HardwareError::UnsupportedModel("test".to_string()));
        let caps = fb.capabilities();
        assert!(!caps.charge_limit && !caps.thermal_mode && !caps.cooler_boost);
        assert!(matches!(
            fb.read_telemetry(),
            Err(HardwareError::UnsupportedModel(_))
        ));
        assert!(matches!(
            fb.set_charge_limit(ChargeLimit::Balanced80),
            Err(HardwareError::UnsupportedModel(_))
        ));
        assert!(matches!(
            fb.set_thermal_mode(ThermalMode::Balanced),
            Err(HardwareError::UnsupportedModel(_))
        ));
        assert!(matches!(
            fb.set_cooler_boost(true),
            Err(HardwareError::UnsupportedModel(_))
        ));
    }

    #[test]
    fn set_charge_limit_verifies_readback_and_fails_on_mismatch() {
        let hw = MsiHardware::from_transport(MockTransport::modern_15()).expect("init mock");
        hw.set_charge_limit(ChargeLimit::BestForBattery60)
            .expect("60% accepted");
        let tel = hw.read_telemetry().expect("telemetry");
        assert_eq!(tel.charge_limit, Some(ChargeLimit::BestForBattery60));

        let mut bad_mock = MockTransport::modern_15();
        bad_mock.ignore_writes = true;
        let bad_hw = MsiHardware::from_transport(bad_mock).expect("init bad mock");
        assert!(matches!(
            bad_hw.set_charge_limit(ChargeLimit::BestForBattery60),
            Err(HardwareError::WmiFailure(_))
        ));
    }

    #[test]
    fn set_cooler_boost_preserves_lower_bits_and_verifies_readback() {
        let hw = MsiHardware::from_transport(MockTransport::modern_15()).expect("init mock");
        hw.set_cooler_boost(true).expect("enable cooler boost");
        assert_eq!(*hw.transport.regs.borrow().get(&0x98).unwrap(), 0x82);
        assert_eq!(hw.read_telemetry().unwrap().cooler_boost, Some(true));

        hw.set_cooler_boost(false).expect("disable cooler boost");
        assert_eq!(*hw.transport.regs.borrow().get(&0x98).unwrap(), 0x02);
        assert_eq!(hw.read_telemetry().unwrap().cooler_boost, Some(false));
    }

    #[test]
    fn set_thermal_mode_writes_and_verifies_all_four_modes() {
        let hw = MsiHardware::from_transport(MockTransport::modern_15()).expect("init mock");
        for mode in [
            ThermalMode::SuperBattery,
            ThermalMode::Silent,
            ThermalMode::Balanced,
            ThermalMode::Performance,
        ] {
            hw.set_thermal_mode(mode).expect("set thermal mode");
            assert_eq!(hw.read_telemetry().unwrap().thermal_mode, Some(mode));
            assert_eq!(*hw.transport.regs.borrow().get(&0xEB).unwrap() & 0xF0, 0x80);
        }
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
            ap_raw: vec![(0, Ok([0x11; 32]))],
            bios_raw: vec![(0, Ok([0x22; 32]))],
            data_raw: vec![(0xEF, Ok([0x33; 32]))],
            running_msi_services: vec!["MSI_Central_Service".to_string()],
        };

        let text = report.format_report();
        assert!(text.contains("MSI_Central_Service"));
        assert!(text.contains("Get_EC: 80 31 35 35 32"));
        assert!(text.contains("|.1552"));
        assert!(text.contains("Get_WMI: ERROR"));
        assert!(text.contains("Get_MasterBattery[0x00]: AA AA"));
        assert!(text.contains("Get_AP[0x00]: 11 11"));
        assert!(text.contains("Get_BIOS[0x00]: 22 22"));
        assert!(text.contains("Get_Data[0xEF]: 33 33"));
    }

    #[test]
    fn probes_capabilities_and_blocks_writes_for_unsupported_registers() {
        let mock = MockTransport::modern_15();
        mock.regs.borrow_mut().insert(0xD7, 0x00);
        mock.regs.borrow_mut().insert(0xD2, 0x99);
        let hw = MsiHardware::from_transport(mock).expect("init with partial caps");
        let caps = hw.capabilities();
        assert!(!caps.charge_limit);
        assert!(!caps.thermal_mode);
        assert!(caps.cooler_boost);
        assert!(matches!(
            hw.set_charge_limit(ChargeLimit::Balanced80),
            Err(HardwareError::UnsupportedModel(_))
        ));
        assert!(matches!(
            hw.set_thermal_mode(ThermalMode::Silent),
            Err(HardwareError::UnsupportedModel(_))
        ));
    }

    #[test]
    fn reports_readback_mismatch_for_thermal_and_cooler_boost() {
        let mut mock = MockTransport::modern_15();
        mock.ignore_writes = true;
        let hw = MsiHardware::from_transport(mock).expect("init mock");
        assert!(matches!(
            hw.set_thermal_mode(ThermalMode::Silent),
            Err(HardwareError::WmiFailure(_))
        ));
        assert!(matches!(
            hw.set_cooler_boost(true),
            Err(HardwareError::WmiFailure(_))
        ));
    }

    #[test]
    fn gen1_routes_charge_limit_to_ef_and_read_telemetry_propagates_access_denied() {
        struct Gen1AndDeniedTransport {
            ec_flags: u8,
            deny_temp: bool,
        }
        impl WmiTransport for Gen1AndDeniedTransport {
            fn invoke_get(
                &self,
                method: &str,
                input: Option<[u8; 32]>,
            ) -> Result<[u8; 32], HardwareError> {
                let mut out = [0u8; 32];
                out[0] = 0x01;
                match method {
                    "Get_EC" => {
                        out[1] = self.ec_flags;
                        out[2..14].copy_from_slice(b"1552EMS1.118");
                    }
                    "Get_Temperature" if self.deny_temp => return Err(HardwareError::AccessDenied),
                    "Get_Data" => {
                        let reg = input.unwrap_or([0u8; 32])[0];
                        out[1] = match reg {
                            0x2E => 0x0B,
                            0xEF => 0xD0,
                            0x98 => 0x02,
                            0xD2 => 0xC0,
                            0xD4 => 0x0D,
                            0xEB => 0x80,
                            _ => 0x00,
                        };
                    }
                    _ => {}
                }
                Ok(out)
            }
            fn invoke_set(&self, _method: &str, _input: [u8; 32]) -> Result<[u8; 32], HardwareError> {
                let mut out = [0u8; 32];
                out[0] = 0x01;
                Ok(out)
            }
        }

        let gen1 = MsiHardware::from_transport(Gen1AndDeniedTransport {
            ec_flags: 0x01,
            deny_temp: false,
        })
        .expect("gen1 init");
        assert!(gen1.capabilities().charge_limit);
        assert_eq!(gen1.read_telemetry().unwrap().charge_limit, Some(ChargeLimit::Balanced80));

        let denied = MsiHardware::from_transport(Gen1AndDeniedTransport {
            ec_flags: 0x81,
            deny_temp: true,
        });
        assert!(matches!(denied, Err(HardwareError::AccessDenied)));

        assert!(matches!(
            opt_or_access_denied::<u8>(Err(HardwareError::AccessDenied)),
            Err(HardwareError::AccessDenied)
        ));
        assert_eq!(
            opt_or_access_denied::<u8>(Err(HardwareError::InvalidPayload("bad".to_string()))),
            Ok(None)
        );
    }

    #[test]
    fn set_webcam_preserves_other_bits_verifies_readback_and_gates_unmapped_ec() {
        let hw = MsiHardware::from_transport(MockTransport::modern_15()).expect("init mock");
        assert!(hw.capabilities().webcam);
        assert_eq!(hw.read_telemetry().unwrap().webcam_enabled, Some(true));

        hw.set_webcam(false).expect("disable webcam");
        assert_eq!(*hw.transport.regs.borrow().get(&0x2E).unwrap(), 0x09);
        assert_eq!(hw.read_telemetry().unwrap().webcam_enabled, Some(false));

        hw.set_webcam(true).expect("enable webcam");
        assert_eq!(*hw.transport.regs.borrow().get(&0x2E).unwrap(), 0x0B);
        assert_eq!(hw.read_telemetry().unwrap().webcam_enabled, Some(true));

        let mut bad_mock = MockTransport::modern_15();
        bad_mock.ignore_writes = true;
        let bad_hw = MsiHardware::from_transport(bad_mock).expect("init bad mock");
        assert!(matches!(
            bad_hw.set_webcam(false),
            Err(HardwareError::WmiFailure(_))
        ));

        let unmapped = MockTransport::modern_15();
        unmapped.regs.borrow_mut().insert(0x2E, 0x00);
        let unmapped_hw = MsiHardware::from_transport(unmapped).expect("init unmapped");
        assert!(!unmapped_hw.capabilities().webcam);
        assert!(matches!(
            unmapped_hw.set_webcam(false),
            Err(HardwareError::UnsupportedModel(_))
        ));
    }
}
