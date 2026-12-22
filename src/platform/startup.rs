use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

use crate::config;
use crate::platform::install;

pub const TASK_NAME: &str = "MsiCenterLite";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_TASK_TR_LEN: usize = 260;

pub fn validate_autostart_exe_path(exe_path: &Path) -> Result<String, String> {
    let raw = exe_path
        .to_str()
        .ok_or_else(|| "executable path contains non-UTF-8 characters".to_string())?;
    if raw.is_empty() || raw.starts_with(r"\\") {
        return Err("autostart path must be a local absolute path (no UNC/device path)".to_string());
    }
    if raw.chars().any(|c| matches!(c, '"' | '\r' | '\n' | '\0')) {
        return Err("autostart path contains invalid characters".to_string());
    }
    if exe_path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("autostart path must not contain '..'".to_string());
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err("autostart path must start with a local drive letter".to_string());
    }
    let tr = format!("\"{raw}\" --minimized");
    if tr.len() > MAX_TASK_TR_LEN {
        return Err(format!(
            "autostart command exceeds {MAX_TASK_TR_LEN}-character schtasks /TR limit"
        ));
    }
    Ok(raw.to_string())
}

pub fn build_schtasks_create_args(exe_path: &str) -> Vec<String> {
    vec![
        "/Create".to_string(),
        "/TN".to_string(),
        TASK_NAME.to_string(),
        "/SC".to_string(),
        "ONLOGON".to_string(),
        "/RL".to_string(),
        "HIGHEST".to_string(),
        "/F".to_string(),
        "/TR".to_string(),
        format!("\"{exe_path}\" --minimized"),
    ]
}

pub fn build_schtasks_delete_args() -> Vec<String> {
    vec![
        "/Delete".to_string(),
        "/TN".to_string(),
        TASK_NAME.to_string(),
        "/F".to_string(),
    ]
}

fn schtasks_exe_path() -> Result<PathBuf, String> {
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return Err("GetSystemDirectoryW failed".to_string());
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..len])).join("schtasks.exe"))
}

fn is_under_dir(path: &Path, root: &Path) -> bool {
    let p = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let r = root
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    !r.is_empty() && (p == r || p.starts_with(&format!("{r}\\")))
}

fn verify_safe_autostart_location(exe_path: &Path) -> Result<(), String> {
    let parent = exe_path
        .parent()
        .ok_or_else(|| "autostart executable has no parent directory".to_string())?;
    install::validate_install_dir_runtime(parent)?;
    install::ensure_not_reparse_point(exe_path)?;

    let in_program_files = std::env::var_os("ProgramFiles")
        .is_some_and(|pf| is_under_dir(parent, Path::new(&pf)));
    let in_program_files_x86 = std::env::var_os("ProgramFiles(x86)")
        .is_some_and(|pf| is_under_dir(parent, Path::new(&pf)));
    let in_hklm_install_dir = config::load_install_dir()
        .is_some_and(|saved| install::paths_equal_ci(parent, Path::new(&saved)));

    if !in_program_files && !in_program_files_x86 && !in_hklm_install_dir {
        return Err(
            "Please install the app first (--setup) before enabling Start with Windows."
                .to_string(),
        );
    }
    Ok(())
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let guard = HandleGuard(token);

    let mut elevation = TOKEN_ELEVATION::default();
    let mut ret_len: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            guard.0,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    };
    ok.is_ok() && elevation.TokenIsElevated != 0
}

pub fn relaunch_elevated() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let exe_h = HSTRING::from(exe.as_os_str());
    let hinst = unsafe { ShellExecuteW(None, w!("runas"), &exe_h, None, None, SW_SHOWNORMAL) };
    if (hinst.0 as isize) <= 32 {
        return Err(format!(
            "elevation canceled or failed (ShellExecuteW code {})",
            hinst.0 as isize
        ));
    }
    Ok(())
}

pub fn is_autostart_enabled() -> bool {
    let Ok(schtasks) = schtasks_exe_path() else {
        return false;
    };
    Command::new(schtasks)
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|out| out.status.success())
}

pub fn set_autostart(enable: bool) -> Result<(), String> {
    if enable {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
        set_autostart_for_path(true, &exe)
    } else {
        set_autostart_for_path(false, Path::new(""))
    }
}

pub fn set_autostart_for_path(enable: bool, exe_path: &Path) -> Result<(), String> {
    let args = if enable {
        let exe_str = validate_autostart_exe_path(exe_path)?;
        verify_safe_autostart_location(exe_path)?;
        build_schtasks_create_args(&exe_str)
    } else {
        build_schtasks_delete_args()
    };

    let schtasks = schtasks_exe_path()?;
    let output = Command::new(schtasks)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("failed to launch schtasks: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            stdout.trim().to_string()
        };
        return Err(format!("schtasks failed: {detail}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_exe_path_with_spaces_for_schtasks_args() {
        let path = r"C:\Users\Test User\msi-center-lite.exe";
        let args = build_schtasks_create_args(path);
        assert!(args.contains(&"/Create".to_string()));
        assert!(args.contains(&"/RL".to_string()));
        assert!(args.contains(&"HIGHEST".to_string()));
        let tr_idx = args.iter().position(|a| a == "/TR").expect("/TR present");
        assert_eq!(args[tr_idx + 1], format!("\"{path}\" --minimized"));

        let del = build_schtasks_delete_args();
        assert_eq!(del, vec!["/Delete", "/TN", TASK_NAME, "/F"]);
    }

    #[test]
    fn validates_autostart_exe_path_against_injection_and_limits() {
        assert!(validate_autostart_exe_path(Path::new(r"C:\Program Files\MSI Center Lite\msi-center-lite.exe")).is_ok());
        assert!(validate_autostart_exe_path(Path::new("")).is_err());
        assert!(validate_autostart_exe_path(Path::new(r"relative\msi-center-lite.exe")).is_err());
        assert!(validate_autostart_exe_path(Path::new(r"\\server\share\msi-center-lite.exe")).is_err());
        assert!(validate_autostart_exe_path(Path::new(r"\\?\C:\msi-center-lite.exe")).is_err());
        assert!(validate_autostart_exe_path(Path::new(r"C:\Apps\..\evil\msi-center-lite.exe")).is_err());
        assert!(validate_autostart_exe_path(Path::new("C:\\Apps\\bad\"quote\\msi-center-lite.exe")).is_err());
        assert!(validate_autostart_exe_path(Path::new("C:\\Apps\\bad\nline\\msi-center-lite.exe")).is_err());
        let too_long = format!(r"C:\{}\msi-center-lite.exe", "a".repeat(250));
        assert!(validate_autostart_exe_path(Path::new(&too_long)).is_err());
    }
}
