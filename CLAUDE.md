# DropbearWin (`next`) — Agent Operational Guide (Codex CLI / Claude Code)

DropbearWin (`next` branch) is a **100% pure Rust** native Windows x64 SSH2 / SFTP v3 server (`russh` + `tokio` + `windows-sys`) with silent user switching (`runas-user`), detached background launcher (`bg`), desktop session launcher (`--desktop-launch`), structured `dropbear-exec-v1` (DBX1/DBX2) subsystem, embedded Agent Discovery & Skills, and a companion zero-dependency **Rust-mux `wsl-bridge`** (`vendor/wsl-bridge`) for WSL1 & WSL2.

> **Important (`next` branch change):** Legacy C Dropbear and embedded QuickJS-ng (`qjs`) have been removed (`__dropbear_win_probe__` reports `"implementation": "rust-next"` and `"qjs": false`). Do **not** invoke `qjs` on `next`-branch hosts; use **SFTP v3**, **`dropbear-exec-v1` (DBX2)**, or **`wsl-bridge` / `wsl-bash`** instead.

## Operating a Remote DropbearWin (`next`) Host

1. **Discover capabilities first**:
   - Inspect the `[DropbearWin Agent discovery]` banner or query:
     - `ssh HOST __dropbear_win_probe__` (JSON capabilities, Windows token/session, `qjs: false`, `wsl_bridge`, discovered tools)
     - `ssh HOST __dropbear_win_guide__` (authoritative embedded agent guide)
     - `ssh HOST __dropbear_win_skill__` (full embedded DropbearWin `SKILL.md`)
     - `ssh HOST __dropbear_win_manifest__` (embedded Skill/MCP paths & SHA-256)
2. **Use `wsl-bridge` when `wsl_bridge` is `true`** (WSL1 & WSL2 compatible, zero Python/Perl required in WSL, default `--user auto`):
   - `ssh HOST wsl-bridge status`
   - `ssh HOST wsl-bridge skill`
   - `ssh HOST wsl-bridge exec [--cwd <dir>] [--env K=V] [--sudo] -- <cmd> [args...]`
   - `ssh HOST wsl-bash -c "<script>"`
   - MCP equivalents (in `tools/dropbear_mcp.py`): `dropbear_wsl_status`, `dropbear_wsl_exec`, `dropbear_wsl_bash`.
3. **Windows-native operations**:
   - Use **SFTP v3** (`sftp`) for binary and multiline file transfers (avoids `cmd.exe` / PowerShell quoting hazards).
   - Use **`dropbear-exec-v1` (DBX2)** (via `tools/windows_exec.py` or `dropbear_exec` MCP tool) for structured UTF-8 argv/env + raw binary stdin execution without shell escaping.
   - Use `runas-user --list`, `runas-user --active <cmd>`, `runas-user [--admin] [--in-session] <user> <cmd>`, `runas-user --session <id> <cmd>`, or `runas-user -p <pwd> <user> <cmd>` when running commands that require an interactive desktop user session or `HKCU` registry hive.
   - Use `bg [--log <file>] [--active|--user <u|id>|--admin|--in-session] <cmd>` for long-running processes that must survive SSH disconnect (returns `{"detached":true,"pid":...}`).
   - Commands longer than 7.5 KB are automatically staged to temporary scripts to bypass the 8 KB `cmd.exe` limit.

## Repository Layout (`next` Branch — Pure Rust)

- `Cargo.toml` / `Cargo.lock`: Pure Rust crate manifest (`russh`, `tokio`, `windows-sys`, `sha2`, `hmac`, `pbkdf2`, `serde_json`).
- `src/`:
  - `main.rs` — CLI entry (`-p/--port`, `-b/--bind`, `--data-dir`, `--set-account`, `--service`, `--install-autostart`, `--uninstall`, `--desktop-launch`, `--dropbear-win-*`).
  - `server.rs` — `russh` SSH2 server, auth, exec/shell, SFTP, `dropbear-exec-v1`, `direct-tcpip`, graceful shutdown.
  - `account.rs` — PBKDF2-HMAC-SHA256 `account.conf` (and legacy `account`), `authorized_keys`, Ed25519 hostkey, KDF concurrency semaphore.
  - `sftp.rs` — Native async SFTP v3 server with Windows path normalization (`/C:/...` and `C:\...`).
  - `dbx.rs` — `dropbear-exec-v1` (DBX1 & DBX2 Base64) structured execution subsystem.
  - `exec.rs` — Command dispatch, >7.5 KB script staging, `runas-user`/`bg`/`wsl-bridge`/`wsl-bash` pass-through.
  - `win_runas.rs` — WTS session enumeration, `runas-user`, `bg` (`CREATE_BREAKAWAY_FROM_JOB`), and `--desktop-launch`.
  - `service.rs` — Windows SCM service runner and `--install-autostart` / `--uninstall`.
  - `agent.rs` & `agent-mcp.json` — Embedded `SKILL.md`, `wsl-bridge` `SKILL.md`, banner, probe, guide, and manifest.
  - `sysinfo.rs` — Live Registry `HKLM`+`HKCU` `PATH` merge, tool discovery, `uname`/`sysinfo`/`cpuinfo`/`meminfo`/`diskinfo`/`toolsinfo`.
  - `wsl.rs` & `build.rs` — Compile-time embedded `wsl-bridge.exe` and `WslSupervisor` (HKCU/HKEY_USERS/NTUSER.DAT auto-probe, ProgramData ACL, `LxssManager`, WTS-Session0/S4U supervision, `--wsl-bridge` CLI).
- `vendor/wsl-bridge/`: Companion zero-dependency Rust `wsl-bridge` (`src/broker_linux.rs` → static `x86_64-unknown-linux-musl` ELF + `src/broker_server.rs`).
- `scripts/build-cross.sh`: Pure Rust 3-step cross-compilation script (no Autoconf, no Makefile, no C Dropbear/QuickJS).
- `skills/dropbear-win/` & `tools/`: Agent skill docs, `dropbear_mcp.py`, `windows_exec.py`, and desktop session helpers.

## Build & Verification

### Cross-Compile (Debian WSL or Linux Container)
```bash
# Prerequisites: gcc-mingw-w64-x86-64, binutils-mingw-w64-x86-64, python3, file
rustup target add x86_64-pc-windows-gnu x86_64-unknown-linux-musl
cargo test --bins
./scripts/build-cross.sh --architecture x64
```
Outputs `dist/dropbear-win-x64.exe`, `dist/wsl-bridge.exe`, and `dist/build-manifest.json` (`buildPipeline: "rust-cross-mingw"`).

### Local Smoke Test (Non-Disruptive Port)
```powershell
# Reuse existing C:\ProgramData\DropbearWinccount.conf on port 22222
.\dist\dropbear-win-x64.exe -p 22222 -b 127.0.0.1 --data-dir C:\ProgramData\DropbearWin
```
Verify password auth, `__dropbear_win_probe__`, `runas-user --list`, `runas-user --active`, `bg`, `wsl-bash`, `dropbear-exec-v1` (DBX2), and SFTP v3 (`sftp -o BatchMode=no -P 22222`).

### Release Pipeline
Pushing a `v*` tag triggers `.github/workflows/release.yml`, which compiles `dropbear-win-x64.exe` and `wsl-bridge.exe` inside `debian:trixie` and publishes the GitHub Release.
