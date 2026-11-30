# DropbearWin — Agent Operational Guide (Codex CLI / Claude Code)

DropbearWin is a native Windows x64 SSH2 / SFTP v3 / SCP server built in Rust (`russh` + `tokio` + `windows-sys`) with:
- **Embedded QuickJS-NG (`qjs`)**: `-e`, `-p`, `<file>`, `-` (stdin zero-temp), `--stdin`, with host globals `print`, `console`, `ARGS`, `STDIN`, `fs`, `env`, `hash` (`probe.qjs == true`).
- **Embedded Stdio MCP & In-Binary Skills**: Zero disk extraction; run `--mcp` locally or `ssh HOST __dropbear_win_mcp_serve__` remotely (`manifest.storage == "in-binary"`).
- **3-Tier SFTP/SCP Default Transfer Dir**: Active/logged-on user `AppData\Local\Temp` -> built-in Administrator (`RID -500`) Temp -> ephemeral `<exe_dir>\temp`.
- **Smart Long-Command Unwrapping (>7.5 KB)**: Transparently stages `powershell`/`pwsh -Command` (UTF-8 BOM `.ps1`), `python -c` (`.py`), `node -e` (`.js`/`.mjs`), `wsl-bash -c` (LF `.sh`), or fallback `.cmd` (`chcp 65001`).
- **Built-ins & Companion `wsl-bridge`**: `runas-user`, `bg`, `--desktop-launch`, `dropbear-exec-v1` (DBX1/DBX2), and embedded Rust-mux `wsl-bridge` (`vendor/wsl-bridge`) for WSL1 & WSL2.

## Operating a Remote DropbearWin Host

1. **Discover capabilities first**:
   - `ssh HOST __dropbear_win_probe__` (live JSON: `implementation: "rust"`, `qjs: true`, `sftp_default_dir`, `wsl_bridge`, `tools`, Windows token/session)
   - `ssh HOST __dropbear_win_guide__` | `__dropbear_win_skill__` | `__dropbear_win_manifest__` | `__dropbear_win_mcp__`
   - `ssh HOST __dropbear_win_mcp_serve__` (native stdio MCP server over SSH)
2. **Prefer `qjs` whenever writing scripts or editing files** (zero temp files, instant startup, UTF-8 safe):
   - Pipe multi-line scripts via `ssh HOST qjs - [args...]` or run `ssh HOST qjs -e "..."` / `qjs -p "..."` using `fs`/`env`/`hash`/`ARGS`/`STDIN` instead of PowerShell/Python temp scripts.
   - Fall back to PowerShell/Python/WSL only when Windows-specific APIs (SCM/WMI/COM) or external toolchains are needed.
3. **Use `wsl-bridge` when `wsl_bridge` is `true`** (WSL1 & WSL2, zero Python/Perl):
   - `ssh HOST wsl-bridge status` | `wsl-bridge skill` | `wsl-bridge exec -- <cmd>` | `wsl-bash -c "<script>"`

## Building from Source

```bash
cargo test --bins
./scripts/build-cross.sh --architecture x64
```
Outputs clean `dist/dropbear-win-x64.exe`, `dist/wsl-bridge.exe`, and `dist/build-manifest.json`.
