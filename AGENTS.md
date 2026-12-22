# AGENTS.md — `msi-center-lite`

Ultra-lightweight open-source Rust utility replacing MSI Center on Windows (`#![cfg(windows)]`, `x86_64-pc-windows-msvc`, single `.exe`, target `< 3 MB` idle RAM, Native Win32 System Tray + Fluent Popup).

Before starting roadmap work, read `implementation_plan.md` and (if present locally) `context.md`.

## Hard Rules

1. **No unverified hardware writes:** NEVER call `root\wmi\MSI_ACPI` write methods (`Set_*`) with guessed bytes. Every write payload must first be verified from real `--probe` captures on hardware (cross-checked with Linux `msi-wmi-platform` / `msi-ec`) and verified via readback.
2. **No third-party kernel drivers:** Do NOT introduce `WinRing0`, `PawnIO`, or custom `.sys` drivers. Use only standard Win32 APIs and the BIOS-provided `root\wmi\MSI_ACPI` interface.
3. **No telemetry & minimal dependencies:** Zero network calls or telemetry in v0.1. Prefer the `windows` crate directly over heavy wrapper dependencies; keep idle RAM `< 3 MB` and idle CPU `~0%`.
4. **Testable pure core:** Keep `Package_32` codecs, battery calculations, config serialization, and AC/DC profile transitions as pure functions with unit tests that pass under `cargo test` without Administrator privileges.
5. **Win32 & failure safety:** Wrap all Win32/GDI/COM handles in RAII `Drop` guards to prevent leaks. Never panic on `E_ACCESSDENIED` (non-admin), unsupported/non-MSI hardware, invalid 32-byte payloads, conflicting MSI services, or Explorer restarts (`TaskbarCreated`).
6. **Git discipline (strict):** NEVER run `git commit` or `git push` (to GitHub or any remote) on your own. Always wait for explicit user approval before committing or pushing.

## Verification

Before declaring code work complete, run and confirm passing output:

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
```

For release checks:

```powershell
cargo build --release
```
