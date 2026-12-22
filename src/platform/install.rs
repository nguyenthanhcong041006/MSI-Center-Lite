use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, S_FALSE, S_OK, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_ProgramFiles, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog,
    IFileDialog, IShellItem, IShellLinkW, KF_FLAG_DEFAULT, SHCreateItemFromParsingName,
    SHGetKnownFolderPath, SIGDN_FILESYSPATH, ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, SW_SHOWNORMAL, WM_CLOSE};
use windows::core::{HSTRING, Interface, w};

use crate::config;
use crate::platform::startup;

pub const APP_FOLDER_NAME: &str = "MSI Center Lite";
pub const APP_EXE_NAME: &str = "msi-center-lite.exe";
pub const SHORTCUT_NAME: &str = "MSI Center Lite.lnk";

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
    let _ = unsafe { dialog.SetTitle(w!("Select Install Folder (Any Drive)")) };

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
    let lnk_path = desktop_dir()?.join(SHORTCUT_NAME);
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
    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    for _ in 0..15 {
        std::thread::sleep(Duration::from_millis(100));
        if unsafe { FindWindowW(w!("MsiCenterLiteOwner"), None) }.is_err() {
            break;
        }
    }
}

pub fn perform_install(opts: &InstallOptions) -> Result<PathBuf, String> {
    if opts.install_dir.as_os_str().is_empty() {
        return Err("Please choose a valid installation folder.".to_string());
    }
    std::fs::create_dir_all(&opts.install_dir)
        .map_err(|e| format!("Cannot create folder '{}': {e}", opts.install_dir.display()))?;

    let target_exe = opts.install_dir.join(APP_EXE_NAME);
    let current_exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;

    if !paths_equal_ci(&current_exe, &target_exe) {
        close_existing_instance_if_running();
        std::fs::copy(&current_exe, &target_exe)
            .map_err(|e| format!("Cannot copy executable to '{}': {e}", target_exe.display()))?;
    }

    let mut cfg = config::load();
    cfg.install_dir = Some(opts.install_dir.to_string_lossy().into_owned());
    config::save(&cfg)?;

    if opts.create_desktop_shortcut {
        create_desktop_shortcut(&target_exe)?;
    }
    if opts.start_with_windows {
        startup::set_autostart_for_path(true, &target_exe)?;
    }
    Ok(target_exe)
}

pub fn launch_installed_exe(target_exe: &Path) -> Result<(), String> {
    let exe_h = HSTRING::from(target_exe.as_os_str());
    let work_dir = target_exe.parent().unwrap_or_else(|| Path::new("."));
    let dir_h = HSTRING::from(work_dir.as_os_str());
    let hinst = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &exe_h,
            None,
            &dir_h,
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as isize) <= 32 {
        return Err(format!(
            "Installed successfully, but failed to launch app (code {}).",
            hinst.0 as isize
        ));
    }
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
}
