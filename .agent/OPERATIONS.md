# DropbearWin — Operations, Build & Dual-Host Verification Runbook

## 1. Build & Unit Test Pipeline (`192.168.30.144`)

All compilation uses the WSL `x86_64-pc-windows-gnu` toolchain on `192.168.30.144` (`C:\Users\Amamiya\Dev-ws\repos\DropbearWin`):

```powershell
# 1. Run Linux host unit tests inside WSL
wsl -e bash -lc "cd /mnt/c/Users/Amamiya/Dev-ws/repos/DropbearWin && ~/.cargo/bin/cargo test --bins"

# 2. Cross-compile stripped single-file x64 release EXE & hot-upgrade 144 locally
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-via-wsl.ps1 -Architecture x64 -NoWslBridge -Deploy
```

## 2. Zero-Downtime Hot-Upgrade (`--hot-upgrade`)

Both `192.168.30.144` and `192.168.30.110` run `DropbearWin` in `Supervisor + Worker` mode:

```cmd
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-upgrade C:\path\to\dropbear-win-x64.exe
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-status
```

## 3. Standalone `cua_repl` MCP Server (`--cua-mcp`)

### Local / Target-Session Mode
```json
{
  "mcpServers": {
    "cua": {
      "command": "C:\\Program Files\\DropbearWin\\dropbear-win-x64.exe",
      "args": ["--cua-mcp", "--session", "2"]
    }
  }
}
```

### Remote Zero-Install SSH Stdio Mode
```json
{
  "mcpServers": {
    "cua-110": {
      "command": "ssh",
      "args": ["user@192.168.30.110", "__dropbear_win_cua_mcp_serve__ --session 2"]
    }
  }
}
```

## 4. Live E2E Verification Rules (`192.168.30.110` Session `2` ONLY)

1. Confirm active WTS sessions on `192.168.30.110` (`runas-user --list` or `qwinsta`) so `zcode`'s session ID (`2`) is verified before running UI tests.
2. Never disturb user work windows on `110` (`lceda-pro`, `Adobe Premiere Pro`, `Adobe Media Encoder`, `Adobe Audition`, `WindowsTerminal`). Only launch/close ephemeral test targets (`mspaint.exe`) and verify `0` residual `mspaint.exe` and `0` leaked `CodexComputerUse*` windows after `turn_ended`.
3. Never run GUI/mouse CUA tests on `192.168.30.144`.
