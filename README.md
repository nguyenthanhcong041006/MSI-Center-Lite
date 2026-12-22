<p align="center">
  <img src="assets/logo.png" width="128" alt="MSI Center Lite Logo" />
</p>

<h1 align="center">msi-center-lite</h1>

Ultra-lightweight open-source Rust utility replacing **MSI Center / MSI Center Pro** on Windows.

- **Single `.exe`, no runtime bloat:** Native Win32 dashboard + System Tray (Windows 11 rounded corners, Dark/Light theme aware, hover highlights, GDI double-buffered with RAII handle cleanup).
- **Auto-elevates on launch:** Embeds a Windows UAC manifest (`requireAdministrator`) so double-clicking `msi-center-lite.exe` automatically prompts for Administrator permission and opens straight into the dashboard.
- **No third-party kernel drivers:** Zero `WinRing0`, `PawnIO`, or custom `.sys` drivers. Talks directly to the BIOS-provided `root\wmi\MSI_ACPI` interface and standard Win32 APIs.
- **No telemetry, no network calls** in v0.1.
- **Verified write safety:** Every EC write goes strictly through `Set_Data` and is read back via `Get_Data` to confirm firmware acceptance.

## Resource Comparison (Idle)

| App | Background Processes | Private RAM (Idle) |
| --- | ---: | ---: |
| MSI Center Pro (`2.1.42.0`) | 5 | ~172.0 MB |
| **msi-center-lite** | **1** | **~2.45 MB** |

*(Measured on `MSI Modern 15 A11MU`; `Working Set` is also trimmed automatically when hidden to the tray.)*

## v0.1 Features

- **Hardware Monitor:** CPU temperature (`°C` with color-coded bar), dynamic fan RPMs (adapts to 1–4 fans), battery `%`, AC/DC status, wattage (`W`), and battery wear (`%` & `Wh`).
- **User Scenario (2×2 cards):** `High Performance`, `Balanced`, `Silent`, `Super Battery` + **Cooler Boost** pill toggle switch.
- **Battery Master:** `Best for Mobility (100%)`, `Balanced (80%)`, `Best for Battery (60%)` (`EC[0xD7]` Gen 2 Tiger Lake+, `EC[0xEF]` Gen 1).
- **System & Display:**
  - **Display Refresh Rate dropdown** (safe `CDS_TEST` pre-check, shows checkmarked active Hz).
  - **CPU Turbo Boost dropdown** (`Disabled` / `Aggressive` / `Efficient Aggressive`).
  - **Auto AC / Battery Switch** toggle (`HKCU\Software\MsiCenterLite`).
- **Autostart & Conflict Detection:** Optional Scheduled Task (`RL=HIGHEST`, `--minimized`) for UAC-free silent tray launch at logon; warns if vendor MSI services are running.

## Tested Hardware

- **Verified:** `MSI Modern 15 A11MU` (`1552EMS1.118`, BIOS `E1552IMS.B05`).

> Want support for another MSI model? Run `msi-center-lite --probe > probe.txt` from an **Administrator** prompt and open an issue with your model name, BIOS version, and EC version.

## Avoiding Conflicts with MSI Center

`msi-center-lite` works independently of MSI background services. To prevent MSI Center from overwriting your charge limit or thermal mode, stop/disable the vendor services from an Administrator prompt:

```cmd
net stop "MSI_Central_Service"
net stop "MSI Foundation Service"
net stop "MSI Sendevsvc"
```

## CLI Usage

Running `msi-center-lite.exe` with no arguments opens the dashboard and places an icon in the System Tray.

```text
msi-center-lite                                           Launch UI dashboard + tray
msi-center-lite --minimized                               Launch silently in System Tray
msi-center-lite --probe                                   Read-only MSI_ACPI dump
msi-center-lite --status                                  Show Win32 & EC telemetry
msi-center-lite --charge-limit <60|80|100>                Set battery charge limit
msi-center-lite --mode <super-battery|silent|balanced|performance>
msi-center-lite --cooler-boost <on|off>                   Toggle Cooler Boost
msi-center-lite --install-task                            Enable elevated autostart
msi-center-lite --uninstall-task                          Remove autostart task
```

## Automated GitHub Releases

Push a version tag (for example `v0.1.0`) to trigger [.github/workflows/release.yml](.github/workflows/release.yml), which runs `cargo test`, `cargo clippy --all-targets -- -D warnings`, builds `msi-center-lite.exe` (`x86_64-pc-windows-msvc`), generates `SHA256SUMS.txt`, and publishes a GitHub Release automatically.

## Build & Verify

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

Output binary: `target\release\msi-center-lite.exe`

## License

[MIT](LICENSE)
