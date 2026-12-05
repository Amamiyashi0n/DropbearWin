# DropbearWin — Pure-Rust 1:1 CUA Visual & Protocol Parity Specification

## 1. Visual Overlay Pixel-Exact Constants (`src/cua_overlay.rs`)

Reverse-engineered directly from `cua-amiya-helper.exe` `.rdata` (`0x14012c710..0x14012cc20`, `0x14013df90..0x14013e010`) and `.text`:

1. **OKLab + WCAG Perceptual Palette (`OverlayPalette::from_hex("#339cff")`)**:
   - `accent`: `#339CFF` (`rgb(51, 156, 255)`), fallback `#0169CC`.
   - `pill_bg`: `#0073D2` (`rgb(0, 115, 210)`, 20-step OKLab lightness binary search for `>= 4.80:1` WCAG contrast against `#FFFFFF`).
   - `pill_shadow`: `#AFDEFF` (`rgb(175, 222, 255)`, OKLab `L' = L + (1 - L) * 0.644`, `a' = 0.51 * a`, `b' = 0.51 * b`).
   - `fg_muted`: `rgba(255, 255, 255, 0.952)` (20-step alpha binary search for `>= 4.50:1` WCAG contrast vs `pill_bg`).
   - `fg_solid` / `cancel_fg`: `#FFFFFF`.
2. **Virtual Cursor (`CodexComputerUseCursorOverlay`)**:
   - Surface `126 x 126` at 96 DPI (`(dpi * 126 + 48) / 96`), hotspot `round(58.5 * scale)` (`(59, 59)`).
   - Fog cloud: `#339CFF` disk (`r = 28 * scale` at `(hotspot + 6*s, hotspot + 7*s)`) convolved with separable 2D Gaussian blur `sigma = 16.0 * scale`.
   - Vector pointer: 8-segment cubic-Bezier + line concave AI dart (`arrow_scale = 18.0 * scale`), 8x8 supersampled `rgba(8, 8, 8, 1.0)` fill + centered `2.0 * scale` `rgba(255, 255, 255, 0.80)` stroke.
   - Motion & press: `550ms` cubic ease-out press/release scale (`1.0 <-> 0.70`), `0.62`-smoothed velocity tilt (`[-20°, +20°]`), zero synthetic click ripples.
3. **Display Overlay (`CodexComputerUseDisplayOverlay` + `CodexComputerUseStatusPill`)**:
   - Four `96 * scale` screen-edge `#339CFF` linear gradients with 4 stops `(0.0 -> 0.58, 0.18 -> 0.36, 0.58 -> 0.12, 1.0 -> 0.0)`, Porter-Duff corner blending, and `3.0s` breathing opacity (`0.76..1.00`), tracking active cursor monitor bounds (`MonitorFromPoint`).
   - Top-centered status card at `y = 56 * scale` on active monitor, `height = 48 * scale`, `corner_radius = 8 * scale`, `18 * scale` centered `#AFDEFF` Gaussian drop shadow (`sigma = 6 * scale`), `16px` horizontal padding, `"Segoe UI Variable"` / `"Segoe UI"` `16px` 2x2-supersampled grayscale AA text, `"Codex is using your computer"` `2.0s` 4-stop (`0.0:0, 0.4:1, 0.6:1, 1.0:0`) shimmer + `12px` gap + `4px` `0.8a` dot + `12px` gap + `"Esc to cancel"`.
   - Auto-hidden during `screenshot` capture; `leakedOverlayCount = 0` in `cua.listWindows()`; physical `VK_ESCAPE` aborts CUA while synthetic `Escape` is suppressed; `turn_ended` triggers smooth `240ms` fade-out.

## 2. `cua_repl` MCP & AX Tree Parity Matrix (`v2026.96.0`)

| Area | Upstream Requirement (`MCP-INTERFACE.md` & `mcp-e2e-suite.mjs`) | Pure-Rust Implementation |
|---|---|---|
| MCP Tools | `js`, `js_reset`, `js_add_node_module_dir`, `turn_ended` | All 4 exposed in `cua_repl_tools_schema()` (`reset` retained as alias); `turn_ended` accepts `{ hook_event_name, session_id, turn_id }` and fades out overlay. |
| JS Async & Timers | Top-level `await`, `setTimeout`, persistent bindings, `if/else` & regex safety | `setTimeout`/`clearTimeout`/`setInterval`/`queueMicrotask` + Rust sleep pump; lexer-aware top-level `let`/`const`/`var` -> `globalThis.` + QuickJS parser-verified expression return. |
| Window `app` Name | `/explorer\.exe/i.test(x.app)` and `/mspaint/i.test(x.app)` | `WinEntry.app` preserves `.exe` (`explorer.exe`, `mspaint.exe`); `getApp("Calculator")` matches full path, `.exe`, stem, and title. |
| App Launch (`AUMID`) | `launch_app({ app: "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\mspaint.exe" })` | KnownFolder GUID prefix table (`System32`, `SysWOW64`, `Windows`, `ProgramFiles`, `ProgramFilesX86`) + `shell:AppsFolder\` UWP support + window-open readiness poll. |
| AX Tree Depth & Format | `/^[ \t]*(\d+)[ \t]+button \(按钮\) 文本[ \t]*$/m` | `MAX_DEPTH = 18`, `MAX_ELEMENTS = 1200`; format `<2sp*depth><idx> <en_lower> (<zh_cn>) <Name>...` matching official `cua-amiya-helper.exe`. |
| RichEdit Text Value | `typeText("中文输入测试 CUA-SUITE-777")` verified via `getAXState()` | `ValueValueProperty` -> `TextPattern` (`TextRange_GetText`) -> `WM_GETTEXT` fallback on `Edit`/`Document` nodes. |
| Cross-Session UIPI | Session 0 service controlling Session `2` alongside elevated terminals | `--elevated` (`TokenLinkedToken`) in `runas-user` cross-session CUA helper + `--cua-mcp --session <id>` (`CUA_SESSION`). |
