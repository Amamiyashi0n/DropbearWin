# DropbearWin — Agent Operational Guide

DropbearWin is a single-binary native Windows SSH2 / SFTP v3 / SCP server written in Rust (`russh` + `tokio` + `windows-sys`):
- **Embedded QuickJS-NG (`qjs`)**: ESM (`-m`/`.mjs`, top-level `await`), CJS `require`, `fs` (streaming + ACL-preserving `writeAtomic`), `proc` (exact-argv cross-session exec/spawn), `fetch`, `crypto`, `net`, `http`, `env`, `hash`, `sky` (`@oai/sky`), `cua` (`@oai/cua`), and `nodeRepl`.
- **Native Cross-Session CUA & `--cua-mcp`**:
  - Serves `[mcp_servers.node_repl]` / `cua_repl` directly from `dropbear-win-x64.exe --cua-mcp [--session <id>] [--user <name>]` (`js`, `js_reset`, `js_add_node_module_dir`, `turn_ended`) with zero Node.js or external helper binaries and zero unrequested banner output.
  - Dynamic WTS session targeting & cold-boot loopback RDP login (`cua.ensureSession(opts?)`, DPAPI `rdp save-profile|get-profile|clear-profile` zero-session auto-bootstrap, CLI `rdp ensure|status|disconnect`, `cua.setTarget`), 18-level UIAutomation AX trees, compact Baseline JPEG (`quality=78`) multi-region window capture (`{ emit: false }` & `format: "png"` supported), HTML/Markdown/text clipboard paste, CDP browser control, and layered visual overlay (`"Cua is using your computer · Esc to cancel"`).
- **Embedded MCP & Skills**: `--mcp` or `ssh HOST __dropbear_win_mcp_serve__` (`manifest.storage == "in-binary"`).
- **Rolling Hot-Upgrade**: Supervisor + Named-Pipe Worker (`--hot-upgrade <exe>`, `--hot-reload`, `--hot-status`).
- **Built-ins & `wsl-bridge`**: `runas-user`, `bg`, `rdp`, `cua`, `screenshot`, `--desktop-launch`, `scp -z`, `dropbear-exec-v1` (DBX1/DBX2), and embedded `wsl-bridge`.

> Handover, operations, and CUA specs live in `.agent/` (`HANDOVER.md`, `OPERATIONS.md`, `CUA-PARITY.md`).

## Operating a Host
1. **Discover**: `ssh HOST __dropbear_win_probe__` | `__dropbear_win_guide__` | `__dropbear_win_manifest__`
2. **Tier 1 (`qjs`)**: `ssh HOST qjs -` or `dropbear_qjs` for file edits, JSON/TOML, HTTP, and exact-argv process control.
3. **Tier 2 (`wsl-bridge`)**: `ssh HOST wsl-bash -lc "..."` or `dropbear_wsl` for `git`, `cargo`, and POSIX pipelines.

## Build & Test (Single Unified Cache: `~/.cache/dropbear-win/target`)
Always build and test via `scripts/build-cross.sh` (or `scripts/build-via-wsl.ps1`) so host unit tests, `wsl-bridge`, `x64`, and `x86` share one Cargo target directory without creating duplicate NTFS `./target` caches:
```bash
./scripts/build-cross.sh --test-only   # Host unit tests only
./scripts/build-cross.sh --test        # Host unit tests + full x64/x86/wsl-bridge release build
```
