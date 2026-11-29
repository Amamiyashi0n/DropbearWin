# wsl-bridge — Agent Operational Guide (Codex CLI / Claude Code)

`wsl-bridge` is a zero-dependency Windows ↔ WSL1/WSL2 direct pass-through bridge and MCP server using a resident **Rust-mux** broker (`backend: "rust-mux"`). It requires **no Python and no Perl inside WSL**, works identically on **WSL1 and WSL2**, and works from both interactive Windows users and `NT AUTHORITY\SYSTEM` services (including DropbearWin SSH).

## Quick Mental Model

- **Windows side**: `wsl-bridge.exe` (and shims `bash.exe`, `sh.exe` in `C:\Program Files\wsl-bridge\` or `C:\Program Files\DropbearWin\`) reads `C:\ProgramData\wsl-bridge\broker.json` and connects to `127.0.0.1:<port>` with a 256-bit token.
- **Daemon & Linux side**: `wsl-bridge daemon --distro <D> --user auto` holds a persistent `wsl.exe` stdio pipe to the embedded static musl ELF `broker-linux.bin` (`src/broker_linux.rs`), multiplexing concurrent `exec`, `bash`, `stdin`/`stdout`/`stderr`, `signal`, and `bg_start`/`bg_stop` streams at **~6–27 ms** latency and **100–365 MB/s** binary throughput.
- **Default user**: `--user auto` (default) omits `-u` so WSL uses the distro's `DefaultUid` (e.g., `amamiya` or `root`).

## How to Use `wsl-bridge` as an Agent

### 1. Health Check First
```powershell
wsl-bridge status
```
Check `"ok": true`, `"transport": "broker"`, `"effective_user"`, `"sudo_nopasswd"`, and `"tools"`.

### 2. Run Linux Commands (No `cmd.exe` Escaping)
- **Direct binary execution (preferred for exact argv / UTF-8 / paths with spaces)**:
  ```powershell
  wsl-bridge exec --cwd "C:\path\to\repo" -- git status -sb
  wsl-bridge exec --sudo -- apt-get update
  ```
- **POSIX shell / pipelines / multi-line scripts**:
  ```powershell
  wsl-bridge bash -c "rg -n 'TODO' /mnt/c/Users/Amamiya/Dev-ws"
  ```
- **Path conversion**:
  ```powershell
  wsl-bridge path --to-linux "C:\Users\Amamiya\Dev-ws"
  wsl-bridge path --to-win "/mnt/c/Users/Amamiya/Dev-ws"
  ```

### 3. MCP Tools (when `wsl-bridge mcp` is configured)
- `wsl_status`: ~1 ms cached health check.
- `wsl_exec`: Direct `execvp` (`program`, `args`, `cwd`, `env`, `stdin`, `sudo`, `timeout_sec`, `base64_output`).
- `wsl_bash`: Multi-line bash script with automatic large-script staging and PGID timeout cleanup.
- `wsl_path`: Convert paths (`mode`: `to_linux` | `to_win` | `mixed`).
- `wsl_bg_start` / `wsl_bg_stop`: Start detached Linux daemons (`setsid`, returns `detached: true`, `pid`, `pgid`, `log_path`) and stop them cleanly by `pgid`.

## Development, Build & Test (Inside This Repo)

- **Key source files**:
  - `src/broker_linux.rs` → compiled to static musl ELF `src/broker-linux.bin` (`x86_64-unknown-linux-musl`).
  - `src/broker_server.rs` → Windows daemon TCP server + 9-byte mux over persistent `wsl.exe` stdio pipe.
  - `src/broker_client.rs` → Windows CLI/MCP client talking to `127.0.0.1` broker.
  - `src/wsl.rs` → `Config` (`--user auto`), direct `wsl.exe` fallback (pure POSIX `sh` UTF-8 safe), status probe.
  - `src/mcp.rs` & `src/mcp_proxy.rs` → Built-in MCP server and Linux MCP stdio proxy.
- **Cross-compile (from WSL)**:
  ```bash
  rustup target add x86_64-unknown-linux-musl x86_64-pc-windows-gnu
  ./scripts/build-cross.sh
  ```
- **Full 40-test regression suite (from Windows interactive user session)**:
  ```powershell
  python verify_wsl_bridge.py   # 26/26 PASS
  python test_encoding.py       # 14/14 PASS
  ```
- **Troubleshooting**:
  - Inspect `C:\ProgramData\wsl-bridge\broker.json` (`backend` should be `"rust-mux"`) and `C:\ProgramData\wsl-bridge\daemon.log`.
  - Force direct `wsl.exe` fallback with `WSL_BRIDGE_NO_BROKER=1` (interactive user session only; `SYSTEM` must use the broker).
