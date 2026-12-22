fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        let manifest_path = std::path::Path::new(&manifest_dir).join("app.manifest");
        println!("cargo:rerun-if-changed=app.manifest");
        // Embed requireAdministrator only in the main binary so `cargo test` stays non-admin.
        // Disable link.exe's default asInvoker UAC snippet so mt.exe doesn't conflict with app.manifest.
        println!("cargo:rustc-link-arg-bin=msi-center-lite=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=msi-center-lite=/MANIFESTUAC:NO");
        println!(
            "cargo:rustc-link-arg-bin=msi-center-lite=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
    }
}
