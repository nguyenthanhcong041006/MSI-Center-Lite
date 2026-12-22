use std::ffi::c_void;
use std::path::{Component, Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, HWND, LPARAM, LocalFree, S_FALSE, S_OK, WPARAM};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile,
};
use windows::Win32::System::Threading::{
    CREATE_DEFAULT_ERROR_MODE, CreateProcessW, OpenProcess, PROCESS_INFORMATION,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, STARTUPINFOW, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_ProgramFiles, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog,
    IFileDialog, IShellItem, IShellLinkW, KF_FLAG_DEFAULT, SHCreateItemFromParsingName,
    SHGetKnownFolderPath, SIGDN_FILESYSPATH, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, HSTRING, Interface, PWSTR, w};

use crate::config;
use crate::platform::startup;

pub const APP_FOLDER_NAME: &str = "MSI Center Lite";
pub const APP_EXE_NAME: &str = "msi-center-lite.exe";
pub const SHORTCUT_NAME: &str = "MSI Center Lite.lnk";
const DRIVE_FIXED: u32 = 3;
const MAX_INSTALL_DIR_LEN: usize = 220;
const SDDL_REVISION_1: u32 = 1;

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

struct LocalFreeGuard(HLOCAL);

impl Drop for LocalFreeGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(self.0));
            }
        }
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct StaComGuard(bool);

impl StaComGuard {
    pub fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

impl Drop for StaComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub install_dir: PathBuf,
    pub create_desktop_shortcut: bool,
    pub start_with_windows: bool,
}

fn norm_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    raw.trim_end_matches('\\').to_ascii_lowercase()
}

pub fn paths_equal_ci(a: &Path, b: &Path) -> bool {
    norm_path_key(a) == norm_path_key(b)
}

pub fn normalize_install_dir(selected: &Path) -> PathBuf {
    let already_named = selected
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(APP_FOLDER_NAME));
    if already_named {
        selected.to_path_buf()
    } else {
        selected.join(APP_FOLDER_NAME)
    }
}

pub fn should_run_setup(current_exe: &Path, saved_install_dir: Option<&str>) -> bool {
    let Some(saved) = saved_install_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let Some(parent) = current_exe.parent() else {
        return true;
    };
    !paths_equal_ci(parent, Path::new(saved))
}

pub fn validate_install_dir_syntax(dir: &Path) -> Result<(), String> {
    let raw = dir
        .to_str()
        .ok_or_else(|| "Install path contains non-UTF-8 characters.".to_string())?;
    if raw.is_empty() || raw.len() > MAX_INSTALL_DIR_LEN {
        return Err("Install path is empty or too long.".to_string());
    }
    if raw.starts_with(r"\\") {
        return Err("Network (UNC) or device paths are not allowed.".to_string());
    }
    if raw.chars().any(|c| matches!(c, '"' | '\r' | '\n' | '\0')) {
        return Err("Install path contains invalid characters.".to_string());
    }
    if dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Install path must not contain '..'.".to_string());
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err("Install path must be an absolute local drive path (e.g. D:\\Apps).".to_string());
    }
    Ok(())
}

pub(crate) fn ensure_not_reparse_point(path: &Path) -> Result<(), String> {
    let path_h = HSTRING::from(path.as_os_str());
    let attrs = unsafe { GetFileAttributesW(&path_h) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return Ok(());
    }
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(format!(
            "Refusing symlink/junction path: '{}'",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn validate_install_dir_runtime(dir: &Path) -> Result<(), String> {
    validate_install_dir_syntax(dir)?;
    let raw = dir.to_str().unwrap_or_default();
    let root = format!("{}:\\", raw.chars().next().unwrap_or('C'));
    let root_h = HSTRING::from(root.as_str());
    if unsafe { GetDriveTypeW(&root_h) } != DRIVE_FIXED {
        return Err(format!("Drive '{root}' is not a fixed local drive."));
    }
    for ancestor in dir.ancestors() {
        if ancestor.exists() {
            ensure_not_reparse_point(ancestor)?;
        }
    }
    Ok(())
}

/// Restricts write access to SYSTEM and Administrators so /RL HIGHEST tasks cannot be hijacked.
fn harden_install_dir_acl(dir: &Path) -> Result<(), String> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;AU)(A;OICI;GRGX;;;BU)"),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| format!("Failed to build protected ACL: {e}"))?;
    }
    let _sd_guard = LocalFreeGuard(HLOCAL(sd.0));

    let mut present = BOOL(0);
    let mut defaulted = BOOL(0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    unsafe {
        GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted)
            .map_err(|e| format!("GetSecurityDescriptorDacl failed: {e}"))?;
    }
    if !present.as_bool() || dacl.is_null() {
        return Err("Protected DACL is missing.".to_string());
    }

    let dir_h = HSTRING::from(dir.as_os_str());
    let err = unsafe {
        SetNamedSecurityInfoW(
            &dir_h,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(dacl),
            None,
        )
    };
    if err.0 != 0 {
        return Err(format!(
            "Failed to secure install folder permissions (error {}).",
            err.0
        ));
    }
    Ok(())
}

fn known_folder_path(folder_id: *const windows::core::GUID) -> Option<PathBuf> {
    let pwstr = unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) }.ok()?;
    let _guard = CoTaskMemGuard(pwstr.0.cast());
    let path_str = unsafe { pwstr.to_string() }.ok()?;
    Some(PathBuf::from(path_str))
}

pub fn default_install_dir(saved: Option<&str>) -> PathBuf {
    if let Some(dir) = saved.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    known_folder_path(&FOLDERID_ProgramFiles)
        .map(|p| p.join(APP_FOLDER_NAME))
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\MSI Center Lite"))
}

pub fn desktop_dir() -> Result<PathBuf, String> {
    if let Some(dir) = known_folder_path(&FOLDERID_Desktop) {
        return Ok(dir);
    }
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Desktop"))
        .ok_or_else(|| "Could not resolve Desktop folder".to_string())
}

pub fn pick_install_folder(owner: HWND, initial: &Path) -> Option<PathBuf> {
    let dialog: IFileDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let opts = unsafe { dialog.GetOptions() }.unwrap_or_default();
    let _ = unsafe { dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM) };
    let _ = unsafe { dialog.SetTitle(w!("Select Install Folder (Local Fixed Drive)")) };

    for candidate in [Some(initial), initial.parent()] {
        let Some(dir) = candidate else {
            continue;
        };
        if dir.exists() {
            let dir_h = HSTRING::from(dir.as_os_str());
            if let Ok(item) = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&dir_h, None) }
            {
                let _ = unsafe { dialog.SetFolder(&item) };
                break;
            }
        }
    }

    unsafe { dialog.Show(Some(owner)) }.ok()?;
    let item = unsafe { dialog.GetResult() }.ok()?;
    let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    let _guard = CoTaskMemGuard(pwstr.0.cast());
    let selected = unsafe { pwstr.to_string() }.ok()?;
    Some(normalize_install_dir(Path::new(&selected)))
}

pub fn create_desktop_shortcut(target_exe: &Path) -> Result<PathBuf, String> {
    let desk = desktop_dir()?;
    ensure_not_reparse_point(&desk)?;
    let lnk_path = desk.join(SHORTCUT_NAME);
    ensure_not_reparse_point(&lnk_path)?;

    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("Failed to create ShellLink: {e}"))?;

    let exe_h = HSTRING::from(target_exe.as_os_str());
    let work_dir = target_exe.parent().unwrap_or_else(|| Path::new("."));
    let dir_h = HSTRING::from(work_dir.as_os_str());
    let lnk_h = HSTRING::from(lnk_path.as_os_str());

    unsafe {
        link.SetPath(&exe_h)
            .map_err(|e| format!("SetPath failed: {e}"))?;
        link.SetWorkingDirectory(&dir_h)
            .map_err(|e| format!("SetWorkingDirectory failed: {e}"))?;
        link.SetIconLocation(&exe_h, 0)
            .map_err(|e| format!("SetIconLocation failed: {e}"))?;
        link.SetDescription(w!("MSI Center Lite — Lightweight MSI Laptop Control"))
            .map_err(|e| format!("SetDescription failed: {e}"))?;
        let persist: IPersistFile = link
            .cast()
            .map_err(|e| format!("QueryInterface(IPersistFile) failed: {e}"))?;
        persist
            .Save(&lnk_h, true)
            .map_err(|e| format!("Failed to save Desktop shortcut: {e}"))?;
    }

    Ok(lnk_path)
}

fn close_existing_instance_if_running() {
    let Ok(hwnd) = (unsafe { FindWindowW(w!("MsiCenterLiteOwner"), None) }) else {
        return;
    };
    if hwnd.is_invalid() {
        return;
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == std::process::id() {
        return;
    }

    let Ok(proc_handle) = (unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    }) else {
        return;
    };
    let _guard = HandleGuard(proc_handle);

    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    let is_our_exe = unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    }
    .is_ok()
        && String::from_utf16_lossy(&buf[..size as usize])
            .to_ascii_lowercase()
            .ends_with(APP_EXE_NAME);
    if !is_our_exe {
        return;
    }

    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    let _ = unsafe { WaitForSingleObject(proc_handle, 3000) };
}

pub fn perform_install(opts: &InstallOptions) -> Result<PathBuf, String> {
    validate_install_dir_runtime(&opts.install_dir)?;
    std::fs::create_dir_all(&opts.install_dir)
        .map_err(|e| format!("Cannot create folder '{}': {e}", opts.install_dir.display()))?;
    ensure_not_reparse_point(&opts.install_dir)?;
    harden_install_dir_acl(&opts.install_dir)?;

    let target_exe = opts.install_dir.join(APP_EXE_NAME);
    ensure_not_reparse_point(&target_exe)?;
    let current_exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;

    close_existing_instance_if_running();

    if !paths_equal_ci(&current_exe, &target_exe) {
        std::fs::copy(&current_exe, &target_exe)
            .map_err(|e| format!("Cannot copy executable to '{}': {e}", target_exe.display()))?;
    }

    config::save_install_dir(&opts.install_dir.to_string_lossy())?;

    if opts.create_desktop_shortcut {
        create_desktop_shortcut(&target_exe)?;
    }
    if opts.start_with_windows {
        startup::set_autostart_for_path(true, &target_exe)?;
    } else if startup::is_autostart_enabled() {
        let _ = startup::set_autostart_for_path(false, Path::new(""));
    }
    Ok(target_exe)
}

pub fn launch_installed_exe(target_exe: &Path) -> Result<(), String> {
    ensure_not_reparse_point(target_exe)?;
    let exe_h = HSTRING::from(target_exe.as_os_str());
    let work_dir = target_exe.parent().unwrap_or_else(|| Path::new("."));
    let dir_h = HSTRING::from(work_dir.as_os_str());
    let si = STARTUPINFOW::default();
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            &exe_h,
            None,
            None,
            None,
            false,
            CREATE_DEFAULT_ERROR_MODE,
            None,
            &dir_h,
            &si,
            &mut pi,
        )
        .map_err(|e| format!("Installed successfully, but failed to launch app: {e}"))?;
    }
    let _p = HandleGuard(pi.hProcess);
    let _t = HandleGuard(pi.hThread);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_install_dir_across_drives_and_existing_folder_name() {
        assert_eq!(
            normalize_install_dir(Path::new(r"D:\")),
            PathBuf::from(r"D:\MSI Center Lite")
        );
        assert_eq!(
            normalize_install_dir(Path::new(r"D:\Apps")),
            PathBuf::from(r"D:\Apps\MSI Center Lite")
        );
        assert_eq!(
            normalize_install_dir(Path::new(r"D:\Apps\MSI Center Lite")),
            PathBuf::from(r"D:\Apps\MSI Center Lite")
        );
        assert_eq!(
            normalize_install_dir(Path::new(r"d:\apps\msi center lite")),
            PathBuf::from(r"d:\apps\msi center lite")
        );
    }

    #[test]
    fn compares_windows_paths_case_insensitively() {
        assert!(paths_equal_ci(
            Path::new(r"D:\Apps\MSI Center Lite\"),
            Path::new(r"d:/apps/msi center lite")
        ));
        assert!(!paths_equal_ci(
            Path::new(r"C:\Users\Test\Downloads"),
            Path::new(r"D:\Apps\MSI Center Lite")
        ));
    }

    #[test]
    fn detects_when_setup_wizard_should_run() {
        let downloaded = Path::new(r"C:\Users\Test\Downloads\msi-center-lite.exe");
        let installed = Path::new(r"D:\Apps\MSI Center Lite\msi-center-lite.exe");
        assert!(should_run_setup(downloaded, None));
        assert!(should_run_setup(downloaded, Some("")));
        assert!(should_run_setup(downloaded, Some(r"D:\Apps\MSI Center Lite")));
        assert!(!should_run_setup(installed, Some(r"d:\apps\msi center lite\")));
    }

    #[test]
    fn validates_install_dir_syntax_rejecting_unsafe_paths() {
        assert!(validate_install_dir_syntax(Path::new(r"D:\Apps\MSI Center Lite")).is_ok());
        assert!(validate_install_dir_syntax(Path::new("")).is_err());
        assert!(validate_install_dir_syntax(Path::new(r"Apps\MSI Center Lite")).is_err());
        assert!(validate_install_dir_syntax(Path::new(r"\\attacker\share\MSI Center Lite")).is_err());
        assert!(validate_install_dir_syntax(Path::new(r"\\?\C:\MSI Center Lite")).is_err());
        assert!(validate_install_dir_syntax(Path::new(r"D:\Apps\..\System32")).is_err());
        assert!(validate_install_dir_syntax(Path::new("D:\\Bad\"Path")).is_err());
        assert!(validate_install_dir_syntax(Path::new("D:\\Bad\nPath")).is_err());
        let long_path = format!(r"D:\{}", "x".repeat(225));
        assert!(validate_install_dir_syntax(Path::new(&long_path)).is_err());
    }
}
