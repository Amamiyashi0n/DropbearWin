# DropbearWin Agent Handover — v2026.96.0 (Pure-Rust 1:1 CUA & Overlay Milestone)

## Milestone Summary (`v2026.96.0`)
- **Zero-External-Dependency Single Binary**: Pure-Rust `dropbear-win-x64.exe` (~7.13 MB stripped, standard Windows OS DLLs only; zero Node.js, Python, `codex.exe`, or `cua-amiya-helper.exe` dependencies).
- **100% 1:1 `--cua-mcp` Protocol Parity**:
  - Exposes exact 4 official `cua_repl` MCP tools: `js`, `js_reset`, `js_add_node_module_dir`, `turn_ended`.
  - Supports `--cua-mcp [--session <id>] [--user <name>]` and `__dropbear_win_cua_mcp_serve__ [--session <id>]` for remote multi-session targeting.
  - Lexer-aware two-candidate persistent QuickJS REPL (`rewrite_repl_code_candidates`) handling top-level `const`/`let`/`var` hoisting, `if (...) ...; else { ... }` continuations, `setTimeout`/`__pumpTimers` async timers, and CommonJS `require()` across registered module directories.
- **100% 1:1 Windows CUA & UIA AX Engine**:
  - Official `src/cua_ax.rs` formatter (`MAX_UIA_TREE_DEPTH = 18`, `MAX_UIA_TREE_ELEMENTS = 1200`) emitting exact lowercase English roles + localized role names (e.g. `37 button (按钮) 文本`), `TextPattern` + `WM_GETTEXT` RichEdit fallback, Secondary Actions, and IDs.
  - `resolve_windows_app_launch` supporting `KnownFolder` GUID AUMIDs (`{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\mspaint.exe`) and `shell:AppsFolder\\` UWP targets with post-launch window-ready polling, `.exe` app names, and IME noise filtering.
- **Pixel-Exact Visual Overlay (`src/cua_overlay.rs`)**:
  - Perceptual OKLab + WCAG palette (`#339CFF`, `#0073D2`, `#AFDEFF`), `126x126` 8-segment cubic-Bezier concave AI dart cursor with `sigma=16` Gaussian fog, top `y=56px` `r=8px` shimmer status card (`"Codex is using your computer · Esc to cancel"`), `96px` 4-stop breathing screen-edge fades, `MonitorFromPoint` multi-monitor active bounds, and non-inheriting `SetHandleInformation` + `Stdio::null()` daemon spawn.
- **Verification & Dual-Host Deployment**:
  - **50/50** Cargo unit tests passing, zero compiler warnings.
  - Hot-upgraded on `192.168.30.144` and `192.168.30.110`; live E2E verified exclusively on `192.168.30.110` `Session 2` (`zcode`).
