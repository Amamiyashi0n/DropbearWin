# DropbearWin Agent Handover — v2026.96.0 (Pure-Rust 1:1 CUA & Pixel-Exact Overlay Milestone)

## 1. Milestone Verdict
- **Version**: `DropbearWin-2026.96.0`
- **Binary Artifact**: `dist/dropbear-win-x64.exe` (`7,127,552` bytes, SHA-256 `47B6BC9ECC56C1DE66639DA4F5A85C65868170166C4E5691A44A1F432591E3D8`, stripped x64 PE, standard Windows OS DLLs only).
- **Unit Tests**: **50 / 50 PASSED** (`cargo test --bins`, zero compiler warnings).
- **Live E2E Suite (`192.168.30.110` `Session 2`, user `zcode`)**: **18 / 18 PASSED in `9.10s`** (zero Node.js/Python/`codex.exe`/`cua-amiya-helper.exe` inside the CUA server).
- **Dual-Host Rolling Upgrade**:
  - `192.168.30.144`: `generation 23` (`DropbearWin-2026.96.0`)
  - `192.168.30.110`: `generation 14` (`DropbearWin-2026.96.0`, `synced_installed: true`)

## 2. Key Architectural Fixes in `v2026.96.0`
1. **4-Tool Official `--cua-mcp` Parity (`src/mcp.rs`, `src/exec.rs`)**:
   - Exact tools: `js`, `js_reset`, `js_add_node_module_dir`, `turn_ended`.
   - Lock-free `io::stdout()` writer per JSON-RPC frame + `run_desktop_launch_quiet` in `src/win_runas.rs` eliminating cross-thread `stdout` mutex deadlocks and keeping MCP stdio 100% pure JSON-RPC.
2. **Persistent QuickJS `cua_repl` (`src/qjs.rs`)**:
   - Lexer-aware two-candidate code transformer (`rewrite_repl_code_candidates`) supporting top-level `const`/`let`/`var` hoisting, `if (...) ...; else { ... }` continuations, regex literals, `setTimeout`/`__pumpTimers` event loop, and CommonJS `require()` (`is_file` guarded) across `js_add_node_module_dir` paths.
3. **Windows UIA AX & App Launch Parity (`src/cua_ax.rs`, `src/cua.rs`)**:
   - `MAX_UIA_TREE_DEPTH = 18`, `MAX_UIA_TREE_ELEMENTS = 1200`, official lowercase English + localized role format (`<indent><idx> <role_en> (<role_loc>) <name>`), `TextPattern` + `WM_GETTEXT` RichEdit fallback, `KnownFolder` GUID & `shell:AppsFolder\\` AUMID resolution with window-ready polling, `.exe` process names, and IME noise filtering.
4. **Pixel-Exact Multi-Monitor Visual Overlay (`src/cua_overlay.rs`)**:
   - Perceptual OKLab + WCAG palette (`#339CFF`, `#0073D2`, `#AFDEFF`), `126x126` 8-segment cubic-Bezier concave AI dart cursor with `sigma=16` Gaussian fog, top `y=56px` `r=8px` `2.0s` shimmer status card (`"Codex is using your computer · Esc to cancel"`), `96px` 4-stop `3.0s` breathing screen-edge fades, `MonitorFromPoint` multi-monitor active cursor bounds, and `SetHandleInformation` + `Stdio::null()` non-inheriting daemon spawn.

## 3. Verbatim 18/18 Live E2E Pass Log (`192.168.30.110` `Session 2`)
- `1. tools/list 4-tool parity`: PASS (`js,js_add_node_module_dir,js_reset,turn_ended`)
- `2. observe real window (bind+AX+shot)`: PASS (`R|OK ax=2878`, `0.73s`)
- `3. image parts returned`: PASS (`1 image(s)`)
- `4. image magic valid`: PASS (`mime=image/png`)
- `5. launch paint`: PASS (`R|OK`, `0.31s`)
- `6. bind+shot paint`: PASS (`R|bound+32441180`, `0.59s`)
- `7. click text tool`: PASS (`R|clicked [34]`, `0.84s`)
- `8. unicode typeText + AX verify`: PASS (`R|VERIFIED`, `1.28s`)
- `9. pressKey ctrl+z undo`: PASS (`R|UNDONE`, `0.90s`)
- `10. scroll + drag + zero overlay leak`: PASS (`R|scrolled+dragged leak=0`, `1.04s`)
- `11. close paint (alt+F4/alt+n)`: PASS (`R|closed`, `1.77s`)
- `12. second launch + clean close`: PASS (`R|OK`, `1.54s`)
- `13. js_add_node_module_dir callable`: PASS (`ok`)
- `14. js_reset accepted`: PASS (`ok`)
- `15. cua + module dir alive after reset`: PASS (`R|object,function,ans=42`)
- `16. turn_ended callable`: PASS (`ok`)
- `17. no residual cua-amiya-helper.exe`: PASS (`count=0`)
- `18. no residual mspaint.exe in Session 2`: PASS (`count=0`)
