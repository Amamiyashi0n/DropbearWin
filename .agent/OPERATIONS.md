# DropbearWin — Operations, Build & Dual-Host Verification Runbook

## 1. Execution Stack Priority (`v2026.97.0` Design Baseline)

1. **`[TIER 1 — PRIMARY]` Built-in `qjs` (`dropbear_qjs` / `qjs -`)**:
   - Default first-choice engine for file I/O (`fs.readFile`, `fs.writeFile`, `fs.writeAtomic`, `fs.appendFile`, `fs.readdir`, `fs.stat`, `fs.mkdir`, `fs.remove`), JSON/Base64/SHA-256, TCP/UDP/HTTP, and exact-argv user-session process orchestration (`proc.exec`, `proc.spawn`, `proc.sessions`).
2. **`[TIER 2 — SECONDARY]` `wsl-bridge` (`dropbear_wsl` / `wsl-bash`)**:
   - Second-choice channel for Linux/POSIX toolchains (`git`, `cargo`, `x86_64-w64-mingw32-gcc`, `sshpass`, POSIX pipelines).
3. **`[TIER 3 — FALLBACK ONLY]` Windows Shell (`dropbear_exec` / `cmd.exe` / `powershell.exe`)**:
   - Last-resort fallback strictly for Windows-proprietary COM/WMI/SCM tools.

## 2. Build & Unit Test Pipeline (`192.168.30.144`)

All compilation uses the WSL `x86_64-pc-windows-gnu` toolchain on `192.168.30.144` (`C:\Users\Amamiya\Dev-ws\repos\DropbearWin`):

```bash
# Inside WSL (via wsl-bridge bash -lc): run host unit tests + stripped x64 cross-build
cd /mnt/c/Users/Amamiya/Dev-ws/repos/DropbearWin
bash scripts/build-cross.sh --architecture x64 --jobs 6 --test --no-wsl-bridge
```

## 3. Zero-Downtime Hot-Upgrade & Maintenance Commands

Both `192.168.30.144` and `192.168.30.110` run `DropbearWin` in `Supervisor + Worker` mode:

```cmd
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-upgrade C:\path\to\dropbear-win-x64.exe
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-status
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --cleanup-codex-config
```

- `--hot-upgrade` and `--install-autostart` automatically refresh CLI shims (`runas-user.exe`, `bg.exe`, `qjs.exe` + `.cmd` wrappers) in `C:\Program Files\DropbearWin` and idempotently unwrap any historical `cua-amiya-helper.exe` `notify` bloat in `C:\Users\*\.codex\config.toml` while preserving user NTFS ownership.

## 4. Standalone `cua_repl` MCP & Compact Visual Capture

```cmd
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --session-screenshot --session 2 --max-width 1280 --format jpeg --quality 65 --include-overlay --out C:\Windows\Temp\shot.jpg
```

## 5. Live E2E Verification Rules (`192.168.30.110` Session `2` ONLY)

1. Confirm active WTS sessions on `192.168.30.110` (`runas-user --list`) so `zcode`'s session ID (`2`) is verified before running UI tests.
2. Never disturb user work windows on `110` (`lceda-pro.exe`, `Adobe*`, `WindowsTerminal.exe`). Only launch/close ephemeral test targets (`mspaint.exe`) and verify `0` residual `mspaint.exe` and `0` leaked `CodexComputerUse*` windows after `turn_ended`.
3. Never run GUI/mouse CUA tests on `192.168.30.144`.
