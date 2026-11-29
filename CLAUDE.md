# DropbearWin — Agent Operational Guide (Codex CLI / Claude Code)

DropbearWin is a native Windows SSH server (C / MinGW-w64) with built-in QuickJS-ng (`qjs`), silent user switching (`su`), detached background launcher (`bg`), MCP tooling (`tools/dropbear_mcp.py`), and an embedded zero-dependency **Rust-mux `wsl-bridge`** (`vendor/wsl-bridge`) for WSL1 & WSL2.

## Operating a Remote DropbearWin Host

1. **Discover capabilities**: Check the `[DropbearWin Agent discovery]` banner or run `ssh HOST __dropbear_win_probe__` / `dropbear_probe`.
2. **Use embedded `wsl-bridge` when WSL is available** (works on WSL1 & WSL2, zero Python/Perl required in WSL, default `--user auto`):
   - `ssh HOST wsl-bridge status`
   - `ssh HOST wsl-bridge exec [--cwd <dir>] [--env K=V] [--sudo] -- <cmd> [args...]`
   - `ssh HOST wsl-bash -c "<script>"`
   - MCP equivalents: `dropbear_wsl_status`, `dropbear_wsl_exec`, `dropbear_wsl_bash`.
3. **Windows-native operations**:
   - Use `qjs -e "<code>"` or `qjs -` (reads stdin) for zero-dependency file/JSON scripting without PowerShell quoting issues.
   - Use `su --active <cmd>` or `su [--admin] [--in-session] <user> <cmd>` when running commands that require an interactive desktop user session or `HKCU` registry hive.
   - Use `bg [--log <file>] <cmd>` for long-running processes that must survive SSH disconnect (including self-updating the `DropbearWin` Windows service).
   - Use SFTP/SCP directly for binary file transfers.

## Repository Layout & Build

- `src/windows/`: Native Windows server layer (`win-wsl.c` auto-detects WSL, extracts embedded `wsl-bridge.exe`, and supervises `wsl-bridge daemon --distro <D> --user auto`).
- `vendor/wsl-bridge/`: Embedded Rust `wsl-bridge` (`src/broker_linux.rs` → static `x86_64-unknown-linux-musl` ELF; `src/broker_server.rs` → Windows daemon TCP + persistent `wsl.exe` stdio multiplexer).
- `vendor/dropbear/` & `vendor/quickjs-ng/`: C SSH core and embedded JS runtime.
- `skills/dropbear-win/`: Agent skill (`SKILL.md`, `references/mcp.md`, `agents/openai.yaml`).
- `tools/dropbear_mcp.py`: MCP server wrapping SSH, SFTP, desktop session, and `wsl-bridge` tools.

### Cross-Compile (Debian WSL or Linux container)
```bash
# Requires mingw-w64 + Rust targets: x86_64-pc-windows-gnu and x86_64-unknown-linux-musl
./scripts/build-cross.sh --architecture x64
# Or full x64 + x86 release build:
./scripts/build-cross.sh --architecture all
```
Outputs go to `dist/` with `dist/build-manifest.json` recording SHA-256 of both `dropbear-win-x64.exe` and the embedded `wsl-bridge.exe`.

### Release Pipeline
Pushing a `v*` tag (e.g. `v2026.94-win.5`) triggers `.github/workflows/release.yml`, which compiles `x86_64-unknown-linux-musl` + `x86_64-pc-windows-gnu` + MinGW `x64`/`x86` inside `debian:trixie` and publishes the GitHub Release.
