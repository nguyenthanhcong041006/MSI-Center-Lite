use std::path::{Path, PathBuf};
use std::process::Command;

fn parse_sdk_version(name: &std::ffi::OsStr) -> Option<Vec<u32>> {
    let s = name.to_str()?;
    let parts: Option<Vec<u32>> = s.split('.').map(|p| p.parse::<u32>().ok()).collect();
    parts.filter(|v| !v.is_empty())
}

fn find_rc_exe() -> Option<PathBuf> {
    let kits_bin = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"))
        .join(r"Windows Kits\10\bin");

    let mut candidates = Vec::new();
    if let Ok(entries) = std::fs::read_dir(kits_bin) {
        for entry in entries.flatten() {
            let ver = parse_sdk_version(&entry.file_name()).unwrap_or_default();
            let rc = entry.path().join("x64").join("rc.exe");
            if rc.is_file() {
                candidates.push((ver, rc));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some((_, rc)) = candidates.pop() {
        return Some(rc);
    }

    if let Ok(out) = Command::new("rc.exe").arg("/?").output()
        && (out.status.success() || !out.stdout.is_empty() || !out.stderr.is_empty())
    {
        return Some(PathBuf::from("rc.exe"));
    }
    None
}

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let manifest_path = manifest_dir.join("app.manifest");
    println!("cargo:rerun-if-changed=app.manifest");
    // Embed requireAdministrator only in the main binary so `cargo test` stays non-admin.
    // Disable link.exe's default asInvoker UAC snippet so mt.exe doesn't conflict with app.manifest.
    println!("cargo:rustc-link-arg-bin=msi-center-lite=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bin=msi-center-lite=/MANIFESTUAC:NO");
    println!(
        "cargo:rustc-link-arg-bin=msi-center-lite=/MANIFESTINPUT:{}",
        manifest_path.display()
    );
    // Delay-load non-KnownDLLs so SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) runs first.
    println!("cargo:rustc-link-arg-bin=msi-center-lite=/DELAYLOAD:dwmapi.dll");
    println!("cargo:rustc-link-arg-bin=msi-center-lite=/DELAYLOAD:powrprof.dll");
    println!("cargo:rustc-link-arg-bin=msi-center-lite=delayimp.lib");

    let rc_path = manifest_dir.join("app.rc");
    let ico_path = manifest_dir.join("assets").join("app.ico");
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");

    if rc_path.is_file() && ico_path.is_file() {
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
        let res_path = out_dir.join("app.res");
        let rc_exe = find_rc_exe().unwrap_or_else(|| {
            panic!("rc.exe not found in PATH or Windows Kits\\10\\bin\\*\\x64\\rc.exe")
        });
        let status = Command::new(&rc_exe)
            .args([
                "/nologo",
                "/fo",
                res_path.to_str().expect("UTF-8 OUT_DIR"),
                rc_path.to_str().expect("UTF-8 app.rc path"),
            ])
            .current_dir(&manifest_dir)
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", rc_exe.display()));
        assert!(
            status.success(),
            "rc.exe failed compiling {}",
            Path::new("app.rc").display()
        );
        println!("cargo:rustc-link-arg-bin=msi-center-lite={}", res_path.display());
    }
}
