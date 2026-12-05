# DropbearWin — Agent Operational Guide (Codex CLI / Claude Code)

DropbearWin is a single-binary native Windows x64 SSH2 / SFTP v3 / SCP server built in pure Rust (`russh` + `tokio` + `windows-sys`) with zero external runtime dependencies:
- **Embedded QuickJS-NG (`qjs`)**: `-e`, `-p`, `<file>`, `-` (stdin zero-temp), `--stdin`, with host globals `print`, `console`, `setTimeout`, `clearTimeout`, `ARGS`, `STDIN`, `fs`, `base64`, `net`, `http`, `env`, `hash`, `nodeRepl`, and `cua` (`probe.qjs == true`).
- **100% Pure-Rust CUA & `cua_repl` MCP (`--cua-mcp`)**:
  - Dedicated drop-in `cua_repl` stdio/SSH MCP (`dropbear-win-x64.exe --cua-mcp [--session <id>]` or `ssh HOST "__dropbear_win_cua_mcp_serve__ [--session <id>]"`), exposing `js`, `js_reset`, `js_add_node_module_dir`, and `turn_ended` with multimodal `{ type: "text" }` + `{ type: "image", mimeType: "image/png" }` blocks.
  - Pixel-exact 1:1 visual overlay (`--cua-overlay-daemon`): OKLab/WCAG `#339CFF` / `#0073D2` / `#AFDEFF` palette, `126x126` 8-segment Bezier concave AI dart cursor with `sigma=16` Gaussian fog, top `y=56px` `r=8px` status card (`"Codex is using your computer"` `2.0s` shimmer + `"Esc to cancel"`), and `96px` 4-stop breathing screen-edge fades (`3.0s`).
  - Pure-Rust flat C API `uiautomationcore.dll` 18-level bilingual AX tree (`<indent><idx> <role_en> (<role_zh>) <Name>`), KnownFolder GUID / UWP `launch_app`, `PrintWindow(PW_RENDERFULLCONTENT)` multi-region screenshots, `--elevated` cross-session UIPI bypass, and RFC 6455 WebSocket CDP `browser` surface.
- **Embedded General Stdio MCP & In-Binary Skills**: Zero disk extraction; run `--mcp` locally or `ssh HOST __dropbear_win_mcp_serve__` remotely (`manifest.storage == "in-binary"`).
- **Zero-Downtime Rolling Hot-Upgrade**: Supervisor + Named-Pipe Worker architecture (`--hot-upgrade <exe>`, `--hot-reload`, `--hot-status`).
- **3-Tier SFTP/SCP Default Transfer Dir & Compressed SCP (`scp -z`)**: Active/logged-on user `AppData\Local\Temp` -> built-in Administrator (`RID -500`) Temp -> ephemeral `<exe_dir>\temp`.
- **Built-ins & Companion `wsl-bridge`**: `runas-user`, `bg`, `screenshot`, `cua`, `--desktop-launch`, `dropbear-exec-v1` (DBX1/DBX2), and embedded Rust-mux `wsl-bridge` (`vendor/wsl-bridge`) for WSL1 & WSL2.

> Engineering handover, build/deploy runbooks, and CUA parity constants are tracked in `.agent/` (`HANDOVER.md`, `OPERATIONS.md`, `CUA-PARITY.md`).

## Operating a Remote DropbearWin Host

1. **Discover capabilities first**:
   - `ssh HOST __dropbear_win_probe__` (live JSON: `implementation: "rust"`, `qjs: true`, `cua: true`, `cua_overlay: true`, `cua_repl_mcp: true`, `logged_on_sessions`)
   - `ssh HOST __dropbear_win_guide__` | `__dropbear_win_skill__` | `__dropbear_win_manifest__` | `__dropbear_win_mcp__`
   - `ssh HOST __dropbear_win_mcp_serve__` or `ssh HOST "__dropbear_win_cua_mcp_serve__ --session 2"`
2. **Prefer `qjs` whenever writing scripts or editing files** (zero temp files, instant startup, UTF-8 safe):
   - Pipe multi-line scripts via `ssh HOST qjs - [args...]` or run `ssh HOST qjs -e "..."` / `qjs -p "..."` using `fs`/`env`/`hash`/`net`/`http`/`ARGS`/`STDIN`.
3. **Use `wsl-bridge` when `wsl_bridge` is `true`** (WSL1 & WSL2, zero Python/Perl):
   - `ssh HOST wsl-bridge status` | `wsl-bridge skill` | `wsl-bridge exec -- <cmd>` | `wsl-bash -c "<script>"`

## Building from Source

```bash
cargo test --bins
./scripts/build-cross.sh --architecture x64 --no-wsl-bridge
```
Outputs clean `dist/dropbear-win-x64.exe` and `dist/build-manifest.json` linking only standard Windows OS DLLs.
