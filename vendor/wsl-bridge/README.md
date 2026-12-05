# wsl-bridge

Native Windows x64 direct pass-through bridge, zero-dependency resident **Rust-mux** broker, high-priority boot daemon, and built-in MCP server for **WSL1 & WSL2** — compiled from a single zero-external-crate Rust binary (`~1.23 MB`, including an embedded static `x86_64-unknown-linux-musl` Linux broker; Windows side imports standard system DLLs only).

Designed to replace MSYS2 / Git Bash shims on Windows with real Linux tooling (UTF-8 clean, lossless binary stdio, full `bash`/`sh`/POSIX utilities, passwordless `sudo`) while working identically on **both WSL1 and WSL2**, **without requiring Python or Perl inside WSL**, and remaining accessible from both **Windows system services (`NT AUTHORITY\SYSTEM`)** and **interactive user / AI Agent CLI sessions (Codex CLI, Claude Code, OpenCode, Gemini CLI, Cursor)**.

---

## Architecture

```text
Windows Clients (SYSTEM services, DropbearWin SSH, PowerShell, cmd, Codex / Claude CLI)
   │
   ├─► C:\Program Files\wsl-bridge\bash.exe | sh.exe | wsl-bridge.exe
   │        │
   │        ├─[Fast Path: Non-TTY / MCP]──► Reads C:\ProgramData\wsl-bridge\broker.json
   │        │                               (fallback: %LOCALAPPDATA%\wsl-bridge\broker.json)
   │        │                                       │
   │        │                                       ▼ 127.0.0.1 TCP (TCP_NODELAY, 256-bit Token, 5B binary frames)
   │        │                               Windows Daemon Multiplexer (broker_server.rs, HIGH_PRIORITY_CLASS)
   │        │                                       │
   │        │                                       ▼ Persistent wsl.exe stdio pipe (9B mux frames, concurrent streams)
   │        │                               Embedded Static Rust Linux Broker (broker-linux.bin, musl ELF)
   │        │                               ▲ supervised by DropbearWin or WslBridgeDaemon (BootTrigger + S4U)
   │        │
   │        └─[Fallback: Interactive TTY / WSL_BRIDGE_NO_BROKER=1]──► C:\Windows\System32\wsl.exe --exec
   ▼
WSL1 / WSL2 Distro (default: Debian, --user auto uses distro DefaultUid, zero Python/Perl required)
```

---

## Key Features

- **Zero-Dependency Resident Rust-Mux Broker (`backend: "rust-mux"`)**:
  - Embeds a statically linked `x86_64-unknown-linux-musl` Rust broker (`src/broker_linux.rs` → `src/broker-linux.bin`) inside `wsl-bridge.exe`.
  - Runs the TCP listener (`127.0.0.1:0`, 256-bit per-start token, `TCP_NODELAY`) in the Windows daemon (`src/broker_server.rs`) and multiplexes concurrent commands over a single persistent `wsl.exe` `stdin`/`stdout` pipe.
  - **WSL1 & WSL2 compatible**: completely avoids WSL2 `localhostForwarding` issues and works in minimal distros with **no Python and no Perl installed**.
  - **`--user auto` default**: omits `-u` when set to `auto` or empty, automatically using the distro's configured `DefaultUid` (e.g. `amamiya` UID 1000 or `root` UID 0).
  - Eliminates per-call `wsl.exe` COM activation overhead (`~87 ms` → **`~6–27 ms`** CLI, **`~1 ms`** cached status probe).
  - Automatically falls back to direct `wsl.exe --exec` (with pure POSIX `sh` UTF-8 fallback) for interactive console TTYs or when `WSL_BRIDGE_NO_BROKER=1`.
- **Drop-in POSIX Shell Pass-Through (`bash.exe` / `sh.exe`)**:
  - Lossless UTF-8 `argv`, `--cwd`, and environment pass-through (CJK, Emoji, 4-byte UTF-8).
  - Raw binary `stdin`/`stdout`/`stderr` (all 256 byte values `0x00..0xFF`, no UTF-8 BOM, no LF/CRLF mangling).
  - Automatically stages long `-c` scripts (`>20 KB`) to temp files while keeping `stdin` intact.
  - Converts Windows paths (`C:\...`, `C:/...`), supports `/c` symlink and `cygpath` compatibility inside WSL.
- **System-Wide (`HKLM` + `Program Files` + `ProgramData`) & No-Logon Boot Support**:
  - Binaries installed in `C:\Program Files\wsl-bridge\`, prepended to machine `HKLM` `Path` ahead of `C:\Windows\System32`.
  - Shared broker metadata in `C:\ProgramData\wsl-bridge\broker.json` protected by strict NTFS ACL (`SYSTEM`, `Administrators`, target user only) so **`NT AUTHORITY\SYSTEM` services (such as DropbearWin SSH)** can directly invoke `bash`, `wsl-bridge status`, and `wsl-bridge mcp` without user switching (`runas-user`).
  - Supervised either automatically by `DropbearWin` (single-service mode) or via `WslBridgeDaemon` Scheduled Task (`BootTrigger` + `LogonType=S4U` + `RunLevel=HighestAvailable` + `HIGH_PRIORITY_CLASS`).
- **Built-in Zero-Dependency MCP Server (`wsl-bridge mcp`) & Linux MCP Proxy (`wsl-bridge mcp-proxy`)**:
  - Supports both newline-delimited JSON-RPC 2.0 and LSP-style `Content-Length` framing.
  - Per-command Linux PGID isolation (`setsid`) with automatic `SIGTERM` → `SIGKILL` cleanup on timeout or cancellation (zero orphan processes).
- **Zero External Rust Crates & Cross-Compilation**:
  - Built using only `std` + minimal OS FFI (`x86_64-unknown-linux-musl` + `x86_64-pc-windows-gnu`).
  - Automated PE import verification guarantees only standard Windows system DLLs (`KERNEL32.dll`, `ADVAPI32.dll`, `WS2_32.dll`, `ntdll.dll`, `msvcrt.dll`, `bcryptprimitives.dll`, `api-ms-win-core-synch-l1-2-0.dll`).

---

## Verified Performance (`rust-mux`, Cross-Compiled PE32+)

Measured from Windows (`NT AUTHORITY\SYSTEM` SSH session) against both **WSL1** (Debian 13) and **WSL2** (minimal Debian 13, no Python installed):

| Workload | WSL1 (`DESKTOP-2G8K68Q`) | WSL2 (`Win10-nv4070`, no Python) | Notes |
| --- | ---: | ---: | --- |
| `wsl-bridge status` (probe / CLI p50) | **1 ms** / 14.2 ms | **1 ms** / 6.3 ms | Reads `C:\ProgramData\wsl-bridge\broker.json` |
| `wsl-bridge exec -- /bin/true` (p50) | **23.7 ms** | **7.1 ms** | vs ~87 ms raw `wsl.exe` (**up to 12x faster**) |
| `wsl-bridge bash -c "echo ok"` (p50) | **27.5 ms** | **7.7 ms** | Full `/usr/bin/bash` invocation |
| `wsl-bridge exec` UTF-8 CJK arg (p50) | **23.2 ms** | **7.2 ms** | Zero encoding overhead |
| 2 MB binary `cat` throughput | **20.0 MB/s** (`rc=0`) | **76.2 MB/s** (`rc=0`) | 100% bit-exact |
| 16 MB binary `cat` throughput | **102–193 MB/s** (`rc=0`) | **193–365.9 MB/s** (`rc=0`) | Verified `sha256` match across 3 consecutive runs |

---

## System-Wide Installation & Deployment

### 1. WSL Prerequisites (WSL1 or WSL2)

No Python or Perl is required inside WSL for `wsl-bridge` itself. Recommended optional setup:

```ini
# /etc/wsl.conf
[automount]
enabled = true
root = /mnt/
options = "metadata"

[interop]
enabled = true
appendWindowsPath = true
```

```bash
# Optional: passwordless sudo for a non-root default user
echo "$USER ALL=(ALL) NOPASSWD:ALL" | sudo tee "/etc/sudoers.d/$USER-nopasswd"
sudo chmod 440 "/etc/sudoers.d/$USER-nopasswd"

# Optional: /c symlink & cygpath compatibility shim
sudo ln -sfn /mnt/c /c
```

### 2. Cross-Compile & Deploy

Requires Rust (`x86_64-unknown-linux-musl` + `x86_64-pc-windows-gnu`) and `mingw-w64`:

```bash
rustup target add x86_64-unknown-linux-musl x86_64-pc-windows-gnu
cd /mnt/c/Users/Amamiya/Dev-ws/repos/wsl-bridge
./scripts/build-cross.sh --deploy --deploy-dir "/mnt/c/Program Files/wsl-bridge"
```

### 3. Boot Auto-Start (Standalone Mode)

If you use `DropbearWin` (`x64`), `DropbearWin` automatically embeds, extracts, and supervises `wsl-bridge` — no standalone task is needed. For standalone usage:

```powershell
# Creates C:\ProgramData\wsl-bridge with strict ACL, sets LxssManager=auto,
# registers and starts WslBridgeDaemon (BootTrigger + S4U + Priority=1 + HIGH_PRIORITY_CLASS)
powershell -ExecutionPolicy Bypass -File .\scripts\install-autostart.ps1

# Uninstall
powershell -ExecutionPolicy Bypass -File .\scripts\uninstall-autostart.ps1
```

### 4. Machine-Wide (`HKLM`) Environment Variables

```powershell
# Run in an elevated PowerShell session
$wb = 'C:\Program Files\wsl-bridge'
$cur = [Environment]::GetEnvironmentVariable('Path', 'Machine')
$parts = ($cur -split ';') | Where-Object { $_ -and ($_ -ne $wb) }
[Environment]::SetEnvironmentVariable('Path', (($wb + ';' + ($parts -join ';')).TrimEnd(';')), 'Machine')

# Point Claude Code to wsl-bridge bash.exe
[Environment]::SetEnvironmentVariable('CLAUDE_CODE_GIT_BASH_PATH', 'C:\Program Files\wsl-bridge\bash.exe', 'Machine')
```

---

## CLI Reference

| Command | Description |
| --- | --- |
| `bash.exe [args...]` / `wsl-bridge bash [args...]` | Drop-in POSIX `bash` pass-through (auto-converts Windows script paths and CWD) |
| `sh.exe [args...]` / `wsl-bridge sh [args...]` | Drop-in POSIX `sh` pass-through |
| `wsl-bridge exec [options] -- <cmd> [args...]` | Direct binary execution inside WSL (no shell quoting) |
| `wsl-bridge path --to-linux\|--to-win\|--mixed <p>` | Bidirectional Windows ↔ WSL path conversion |
| `wsl-bridge status [--distro D] [--user U]` | UTF-8 JSON health probe (user, UID, sudo, OS, kernel, mounts, tools, broker status) |
| `wsl-bridge daemon [--distro D] [--user U]` | High-priority `rust-mux` broker daemon |
| `wsl-bridge keepalive [start\|stop\|status]` | Lightweight pure-shell WSL keepalive manager |
| `wsl-bridge mcp [--distro D] [--user U]` | Built-in stdio MCP server |
| `wsl-bridge mcp-proxy [options] -- <cmd> [args]` | Raw stdio proxy for any Linux MCP server |

### Common Options (`exec` / `mcp-proxy`)

- `--distro <name>`: WSL distro name (default: `Debian` or `$WSL_BRIDGE_DISTRO`)
- `--user <name>`: Linux user (default: `auto` or `$WSL_BRIDGE_USER`; `auto` uses the distro's `DefaultUid`)
- `--cwd <path>`: Working directory (Windows or Linux path, UTF-8 safe)
- `--env <K=V>`: Extra environment variable (repeatable)
- `--sudo`: Execute via passwordless `sudo -n` (`exec` mode only)

### Environment Variables

| Variable | Effect |
| --- | --- |
| `WSL_BRIDGE_DISTRO` | Override default WSL distro (`Debian`) |
| `WSL_BRIDGE_USER` | Override default Linux user (`auto`) |
| `WSL_BRIDGE_NO_BROKER=1` | Bypass broker and force direct `wsl.exe --exec` |
| `CLAUDE_CODE_GIT_BASH_PATH` | Points Claude Code to `C:\Program Files\wsl-bridge\bash.exe` |

---

## Built-in MCP Server (`wsl-bridge mcp`)

Exposes 6 tools over JSON-RPC 2.0 (newline-delimited or `Content-Length` framed):

| Tool | Purpose |
| --- | --- |
| `wsl_status` | Cached WSL & broker health (`~1 ms`), user, UID, sudo, tools, mounts |
| `wsl_exec` | Direct `execvp` inside WSL with `cwd`, `env`, `stdin`, `sudo`, `timeout_sec`, optional base64 binary I/O |
| `wsl_bash` | Multi-line `bash` script execution (auto-stages large scripts, PGID-isolated timeout cleanup) |
| `wsl_path` | Convert Windows ↔ WSL paths (`to_linux`, `to_win`, `mixed`) |
| `wsl_bg_start` | Launch detached Linux background process (`setsid`, returns `detached: true`, `pid`, `pgid`, `log_path`) |
| `wsl_bg_stop` | Terminate a detached Linux process group (`SIGTERM` → `SIGKILL` by `pgid`) |

---

## Agent CLI Integration (Codex CLI & Claude Code)

This repository includes ready-to-use agent guidance and skills:
- **`AGENTS.md`** — Repository & usage instructions for **OpenAI Codex CLI**.
- **`CLAUDE.md`** — Repository & usage instructions for **Claude Code CLI**.
- **`skills/wsl-bridge/SKILL.md`** (with `agents/openai.yaml`) — Reusable skill installable into `~/.codex/skills/wsl-bridge` and `~/.claude/skills/wsl-bridge`.

### Claude Code

- System env (set in `HKLM`): `CLAUDE_CODE_GIT_BASH_PATH=C:\Program Files\wsl-bridge\bash.exe`
- `~/.claude/settings.json`:
  ```json
  {
    "env": {
      "CLAUDE_CODE_GIT_BASH_PATH": "C:\\Program Files\\wsl-bridge\\bash.exe"
    }
  }
  ```
- `~/.claude.json`:
  ```json
  {
    "mcpServers": {
      "wsl-bridge": {
        "command": "C:\\Program Files\\wsl-bridge\\wsl-bridge.exe",
        "args": ["mcp"]
      }
    }
  }
  ```

### OpenAI Codex (`~/.codex/config.toml`)

```toml
[mcp_servers.wsl_bridge]
command = "C:\\Program Files\\wsl-bridge\\wsl-bridge.exe"
args = ["mcp"]
```

### OpenCode / Gemini CLI / Cursor

```json
{
  "mcpServers": {
    "wsl-bridge": {
      "command": "C:\\Program Files\\wsl-bridge\\wsl-bridge.exe",
      "args": ["mcp"]
    }
  }
}
```

### Proxy an MCP Server Running Inside WSL

```json
{
  "mcpServers": {
    "linux-mcp": {
      "command": "C:\\Program Files\\wsl-bridge\\wsl-bridge.exe",
      "args": [
        "mcp-proxy",
        "--cwd", "C:\\Users\\Amamiya\\Dev-ws",
        "--",
        "/usr/bin/python3", "/home/amamiya/server.py"
      ]
    }
  }
}
```

---

## Verification & Testing

Run the full 40-test suite (14 encoding/binary tests + 26 functional/MCP/PGID/proxy tests):

```powershell
# Encoding, CJK/Emoji/4-byte UTF-8, raw 256-byte binary stdio, Chinese CWD, MCP & mcp-proxy UTF-8 (14 tests)
python test_encoding.py

# Shell pass-through, cygpath, >25KB scripts, WSLENV, sudo, MCP tools, timeout PGID cleanup, keepalive (26 tests)
python verify_wsl_bridge.py

# Quick health check (works under both NT AUTHORITY\SYSTEM and interactive users)
wsl-bridge status
```

Expected results:
- Interactive user session: **40/40 PASS** (`14/14` + `26/26`).
- `NT AUTHORITY\SYSTEM` direct session (via `C:\ProgramData\wsl-bridge\broker.json`): `test_encoding.py` **14/14 PASS**, `verify_wsl_bridge.py` **25/26 PASS** (only `keepalive` requires an interactive user hive; WSL lifetime is already maintained by `DropbearWin` / `WslBridgeDaemon`).
