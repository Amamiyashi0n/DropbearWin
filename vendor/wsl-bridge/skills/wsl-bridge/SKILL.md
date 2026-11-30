---
name: wsl-bridge
description: Execute Linux commands, POSIX bash scripts, path conversions, and detached Linux background processes on Windows via the zero-dependency Rust-mux wsl-bridge (WSL1 & WSL2 compatible, no Python/Perl required in WSL). Use when running Linux tools from Windows, Codex CLI, Claude Code, or DropbearWin SSH.
---

# wsl-bridge Skill

Use `wsl-bridge` instead of `cmd.exe`, MSYS2, or raw `wsl.exe` whenever you need fast, lossless UTF-8 / raw binary Linux execution on Windows (both WSL1 and WSL2).

## Verify Health

```powershell
wsl-bridge status
```

Confirm `"ok": true` and `"transport": "broker"`. Note `effective_user`, `sudo_nopasswd`, `mounts`, and `tools`.

## Preferred Invocation Patterns

1. **Direct binary execution (no shell quoting hazards)**:
   ```powershell
   wsl-bridge exec --cwd "C:\path\to\dir" -- <program> [args...]
   wsl-bridge exec --sudo -- <program> [args...]
   ```
2. **Shell pipelines and multi-line scripts**:
   ```powershell
   wsl-bridge bash -c "<posix-script>"
   ```
   Or over DropbearWin SSH:
   ```bash
   ssh HOST wsl-bash -c "<posix-script>"
   ssh HOST wsl-bridge exec --cwd "C:\path" -- <program> [args...]
   ```
3. **Path conversion**:
   ```powershell
   wsl-bridge path --to-linux "C:\Users\Amamiya\Dev-ws"
   wsl-bridge path --to-win "/mnt/c/Users/Amamiya/Dev-ws"
   ```
4. **MCP tools** (when `wsl-bridge mcp` is attached):
   - Use `wsl_status` for ~1 ms health inspection.
   - Use `wsl_exec` for exact argv / binary / `sudo` execution.
   - Use `wsl_bash` for multi-line scripts with PGID timeout cleanup.
   - Use `wsl_bg_start` and `wsl_bg_stop` for long-running Linux services (never leave blocking servers in foreground calls).

## Key Rules

- Default `--user` is `auto` (uses the WSL distro's `DefaultUid`); only pass `--user <name>` when overriding.
- No Python or Perl is required inside WSL (`backend: "rust-mux"` uses an embedded static musl Rust binary).
- If `wsl-bridge status` returns `"ok": false`, inspect `C:\ProgramData\wsl-bridge\daemon.log` and `C:\ProgramData\wsl-bridge\broker.json`.
