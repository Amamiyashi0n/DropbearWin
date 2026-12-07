# DropbearWin — Operations, Build & Dual-Host Verification Runbook

## 1. Execution Stack Priority

1. **`[TIER 1 — PRIMARY]` Built-in `qjs` (`dropbear_qjs` / `qjs -`)**:
   - Primary engine for file I/O (`fs.readFile`, `fs.writeFile`, `fs.writeAtomic`), JSON/TOML/Base64/SHA-256, TCP/UDP/WinHTTP `fetch`, and exact-argv cross-session process orchestration (`proc.exec`, `proc.spawn`, `proc.sessions`).
2. **`[TIER 2 — SECONDARY]` `wsl-bridge` (`dropbear_wsl` / `wsl-bash`)**:
   - Linux/POSIX toolchains (`git`, `cargo`, `x86_64-w64-mingw32-gcc`, `i686-w64-mingw32-gcc`, `sshpass`, POSIX pipelines).
3. **`[TIER 3 — FALLBACK ONLY]` Windows Shell (`dropbear_exec` / `cmd.exe` / `powershell.exe`)**:
   - Last-resort fallback strictly for Windows-proprietary COM/WMI/SCM tools.

## 2. Single-Cache Build & Unit Test Pipeline (`192.168.30.144`)

All host unit tests (`cargo test --bins`), `vendor/wsl-bridge`, and `dropbear-win` (`x64` + `x86`) share **one unified Cargo cache** at `${DROPBEAR_BUILD_ROOT:-~/.cache/dropbear-win}/target`.
- Never run bare `cargo test` / `cargo build` directly on the NTFS repo path without `scripts/build-cross.sh`, which prevents multi-GB duplicate `./target` caches on `/mnt/c`.
- `scripts/build-cross.sh` automatically sweeps any stray duplicate cache directories (`./target`, `vendor/wsl-bridge/target`, legacy `wsl-bridge-target` / `test-target`) and prunes superseded crate build hashes.

```bash
# WSL: host unit tests only (reuses unified ~/.cache/dropbear-win/target)
./scripts/build-cross.sh --test-only

# WSL: host unit tests + full release cross-build (wsl-bridge + x64 + x86 -> dist/)
./scripts/build-cross.sh --test

# Fast x64-only incremental build without rebuilding wsl-bridge
./scripts/build-cross.sh --architecture x64 --no-wsl-bridge
```

```powershell
# Windows PowerShell wrapper (delegates to scripts/build-cross.sh via wsl-bridge.exe)
powershell -ExecutionPolicy Bypass -File scripts/build-via-wsl.ps1 -TestOnly
powershell -ExecutionPolicy Bypass -File scripts/build-via-wsl.ps1 -Test -Architecture all -Deploy
```

## 3. Zero-Downtime Hot-Upgrade & CLI Shims

Both `192.168.30.144` and `192.168.30.110` run `DropbearWin` in `Supervisor + Worker` mode:

```cmd
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-upgrade dist\dropbear-win-x64.exe
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-status
```

- `--hot-upgrade` and `--install-autostart` atomically synchronize `C:\Program Files\DropbearWin\dropbear-win-x64.exe`, 6 zero-cost NTFS hardlink `.exe` shims (`runas-user.exe`, `bg.exe`, `qjs.exe`, `cua.exe`, `rdp.exe`, `screenshot.exe`), and 7 `.cmd` wrappers.

## 4. Two-Tier E2E Verification Discipline

1. **Tier-1 Zero-GUI Local Loopback E2E (`14` checks, safe on `192.168.30.144`)**:
   - `python tests\e2e_native.py dist\dropbear-win-x64.exe` (ephemeral loopback port + sandboxed `DROPBEAR_RDP_STATE_DIR`, zero GUI actions).
2. **Tier-2 Isolated-Session Live RDP + Desktop CUA + Overlay + CDP E2E (`14` checks, `192.168.30.110` ONLY)**:
   - `set RDP_E2E_PASS=<secret> && node tests\e2e_cua_rdp_live.js --user yunchuan`
   - Never execute GUI/mouse/keyboard/overlay/RDP-logon tests on `192.168.30.144`, never disturb `Session 2` (`zcode`) or `Session 5` (`agent`) on `110`, and always verify `0` residual sessions/daemons after teardown.
