use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

pub const TASK_NAME: &str = "MsiCenterLite";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
    let hinst = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            &exe_h,
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as isize) <= 32 {
        return Err(format!(
            "elevation canceled or failed (ShellExecuteW code {})",
            hinst.0 as isize
        ));
    }
    Ok(())
}

pub fn is_autostart_enabled() -> bool {
    Command::new("schtasks")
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
        let exe_str = exe_path
            .to_str()
            .ok_or_else(|| "executable path contains non-UTF-8 characters".to_string())?;
        build_schtasks_create_args(exe_str)
    } else {
        build_schtasks_delete_args()
    };

    let output = Command::new("schtasks")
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
}
