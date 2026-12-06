---
name: dropbear-win
description: Operate DropbearWin Windows SSH hosts with Tier-1 QuickJS-NG (dropbear_qjs) for ES modules with top-level await, CommonJS, streaming and atomic file I/O, exact-argv processes, and Web APIs such as async fetch and crypto. Discover host identity, run Linux tooling via wsl-bridge, transfer files via SCP/SFTP, switch users with runas-user, or use native CUA and cua_repl for desktop and browser sessions.
---

# DropbearWin

Never hardcode credentials; use connection env or secret store.

## 1. Discovery (check on connect)
- Banner & SSH ident advertise discovery endpoints; reload Skill/MCP only when SHA-256 changes.
- SSH commands: `__dropbear_win_probe__`, `__dropbear_win_manifest__`, `__dropbear_win_guide__`, `__dropbear_win_skill__`, `__dropbear_win_mcp__`.
- MCP is served from the Rust executable over stdio; no exported launcher or interpreter is required.
- MCP servers:
  - General DropbearWin MCP: `dropbear-win-x64.exe --mcp` or `ssh user@host __dropbear_win_mcp_serve__` (includes `dropbear_qjs`, `dropbear_cua_repl`, `dropbear_cua`, `dropbear_session_screenshot`, `dropbear_runas_user`, `dropbear_wsl`, etc.).
  - Dedicated drop-in `cua_repl` MCP (`serverInfo.name = "cua_repl"`): `dropbear-win-x64.exe --cua-mcp [--session <id>] [--user <name>]` or `ssh user@host "__dropbear_win_cua_mcp_serve__ [--session <id>]"` — exposes `js` (`{ code, title?, timeout_ms? }`), `js_reset` (`{}`), `js_add_node_module_dir` (`{ dir }`), and `turn_ended` (`{ hook_event_name?, session_id?, turn_id? }`), returning native multimodal MCP `{ type: "text" }` + `{ type: "image", mimeType: "image/png" }` content blocks and honoring `CUA_SESSION`, `CUA_USER`, `CUA_REPL_ENABLED_SURFACES`, `CUA_REPL_BROWSER_ENV`, `CUA_DISABLE_OVERLAY`, and `NODE_REPL_JS_BANNER`.
- **Identity rule**: SSH username is an auth label; ordinary exec inherits the server Windows token (`LocalSystem` / Session 0 when running as a service). Always read live `windows_user`, `access_token`, `session_id`, `shell`, `sftp_default_dir`, `tools`, `wsl_bridge`.

## 2. Built-in Read-Only Queries
Run standalone via SSH exec: `uname [-a|-n|-r|-v|-m|-o]`, `sysinfo`, `cpuinfo`, `meminfo`, `diskinfo`, `toolsinfo`.
Server refreshes merged `HKLM`+`HKCU` `PATH` on every connection and exposes discovered paths in `probe.tools`.

## 3. Three-Tier Execution Stack (`[TIER 1] qjs` > `[TIER 2] wsl-bridge` > `[TIER 3] Windows Shell`)
1. **[TIER 1 — PRIMARY] Built-in `qjs` (`dropbear_qjs` / `qjs -` stdin / `-e|-p|<file>`)**:
   - First-choice citizen for ALL file read/write & ACL-preserving atomic patching, JSON/TOML/text edits, SHA-256/Base64, TCP/UDP/HTTP, and exact-argv user/session subprocess orchestration — zero `cmd.exe`, zero quote mangling, zero temp files, no 8 KB limit.
   - **`fs` methods & Node-compatible aliases**: `read`/`readFile(p)`, `write`/`writeFile(p, s|Uint8Array)`, `writeAtomic(p, s|Uint8Array)` (uses `ReplaceFileW` on Windows to preserve the target file's NTFS DACL), `append`/`appendFile(p, s)`, `readBytes(p)`, `writeBytes(p, b)`, `readJson(p)`, `writeJson(p, v, indent?)`, `exists(p)`, `stat(p)`, `ls`/`readdir(p?)`, `mkdir(p)`, `rm`/`remove`/`unlink(p)`, `copy(s, d)`, `rename(s, d)`.
   - **`proc` native user-session process orchestration**: `proc.exec(file, args?, { cwd, env, stdin, user, session, active, elevated, inSession, timeoutMs, stdoutPath, stderrPath })`, `proc.spawn(file, args?, opts?)` (detached `bg: true`), `proc.sessions()`, `proc.pid` (host process ID), and `proc.kill(pid, signal?)`. Use `proc.exec` or `proc.spawn` for exact-argv calls without `cmd.exe`.
   - **Modules and runtime**: `.mjs` or `-m` supports ESM, dynamic imports and top-level await. `--script` forces classic mode. `require` supports relative CommonJS/JSON, `node_modules`, `path` / `node:path`, and built-ins including `qjs:std`, `qjs:os`, and `qjs:bjson`. `--std` exposes those three globals, `-I FILE` preloads a script (repeatable), and `-i` starts a line REPL. A bare terminal starts a REPL automatically, while piped stdin remains script input. Heap defaults to 256 MiB and `--memory-limit` / `--stack-size` accept bytes or K/M/G.
   - **`dropbear_qjs` MCP input**: Supply `code`, `expr`, or `file`, with optional `cwd`, `args`, and `stdin`. `module` selects ES module or classic mode, `script: true` forces classic mode, `std: true` enables the stdlib globals, and `include` lists files to run first. `env` is a string-to-string map. `memory_limit` and `stack_size` accept integer bytes or K/M/G strings. See [MCP reference](references/mcp.md).
   - **Streaming and Web APIs**: Use `fs.open/read/write/seek/fstat/fsync/close` for large files and `fs.lstat/realpath/symlink/readlink/chmod/walk/glob` for file traversal. Binary file data crosses the host boundary as raw bytes. `env.set/unset/chdir` update the current runtime and later subprocesses. `setTimeout/setInterval`, `sleep`, UTF-8 `TextEncoder/TextDecoder`, `URL/URLSearchParams`, async WinHTTP `fetch`, `Headers/Response` and `crypto` are available in standalone scripts.
   - **Other globals**: `print`, `console.{log,info,warn,error}`, `exit(code)`, `setTimeout`, `clearTimeout`, `ARGS`, `STDIN`, `base64.{encode,decode,decodeText}`, `env.{get,set,unset,all,cwd,chdir,temp}`, `hash.{sha256,sha256File,hmacSha256}`, `net.{resolve,tcpPing,tcpRequest,udpSend}`, `http.{request,get,post,put,delete}`, `cua`, `nodeRepl`.
2. **[TIER 2 — SECONDARY] `wsl-bridge` (`dropbear_wsl` / `wsl-bash -c "..."` / `wsl-bridge exec -- ...`)**:
   - Second-choice channel when full Linux/POSIX toolchains (`git`, `cargo`/`gcc`, `sshpass`, POSIX pipelines, or Linux daemons) are needed.
3. **[TIER 3 — FALLBACK ONLY] Windows Shell (`dropbear_exec` / `cmd.exe` / `powershell.exe`)**:
   - Last-resort fallback strictly for Windows-proprietary COM/WMI/SCM tools not covered by Tier 1 or Tier 2.
- **Upstream SSH non-PTY compatibility**: Non-PTY `exec` natively unwraps leading `cd [--|/d] '<path>' && <rest>` (supporting `C:\...`, `\\?\C:\...`, and `/mnt/c/...`) into process `current_dir`, and strips/honors trailing `2>&1`, `2>nul`, and `2>/dev/null` on built-ins (`cua`, `screenshot`, `runas-user`, `bg`).
- **Disk CLI Shims & Optional Default User Token Policy**: `C:\Program Files\DropbearWin` (on `PATH`) provides native PE `.exe` shims (`runas-user.exe`, `bg.exe`, `qjs.exe`) plus `--runas-user` / `--bg` flags so child `CreateProcess` calls resolve natively. Optional `--default-user-session <system|match-ssh-user|auto|active|user>` (`DROPBEAR_DEFAULT_USER_SESSION` / `exec_policy.conf`) binds default `exec` to the logged-on desktop user token while `--system <cmd>` explicitly uses the server token (normally `LocalSystem` for SCM).
- **Auto-staging (>7.5 KB)**: Commands >7.5 KB without top-level `& | > <` are automatically unwrapped and staged to temp scripts (`.ps1`, `.py`, `.js`/`.mjs`, `.sh`, or `.cmd`).
- **Structured exec (`dropbear-exec-v1`, DBX1/DBX2)**: Zero shell escaping, exact argv/cwd/UTF-8 env, lossless binary stdin/stdout.

## 4. File Transfer (Compressed SCP `-z` Recommended for Low Bandwidth, SFTP v3 & Legacy SCP)
- **RECOMMENDED (Low Bandwidth): Compressed SCP (`scp -z` / `-C`, compress-to-disk before transfer)** — always prefer compressed SCP over raw SFTP/SCP when link bandwidth is limited:
  - **Download (`scp -z -f <path>`, `-zr` for dirs)**: Server gzip-compresses each file to a staged temp `.gz` on disk first, streams exact compressed bytes (`<name>.gz`), and auto-cleans the stage file.
  - **Upload (`scp -z -t <dest>`, `-zd` for dirs)**: Client sends gzip-compressed payload; server stages `.gz` to disk, validates `1f 8b` magic, atomically decompresses to `<dest>` (stripping `.gz` in dir mode), and removes the temp stage file.
  - **Standard OpenSSH client**: Pass `-O -C` (`scp -O -C ...`) to enable SSH transport-layer zlib compression.
- Native SFTP v3 (`sftp`) and Legacy SCP (`scp -O`, `-r`) built in. Use `/` paths (`C:/...` or `/C:/...`) from POSIX clients.
- **Default transfer dir** (`probe.sftp_default_dir`): 3-tier priority -> (1) active/logged-on user `AppData\Local\Temp`, (2) built-in Administrator (`RID -500`) `AppData\Local\Temp`, (3) ephemeral `<exe_dir>\temp` (wiped on startup/shutdown). Never defaults to `C:\Windows\TEMP`.

## 5. Silent User Switching (`runas-user` / `dropbear_runas_user`)
Use when a task needs a user's `USERPROFILE`, `HKCU`, Git/SSH keys, or Credential Manager:
- `runas-user --list` — JSON list of logged-on WTS sessions (`session_id`, `domain`, `username`, `state`)
- `runas-user [--admin|--elevated] [--in-session] [--detach] [--log <f>] --active <cmd>`
- `runas-user [--admin|--elevated] [--in-session] [--detach] [--log <f>] <user> <cmd>`
- `runas-user [--admin|--elevated] [--detach] [--log <f>] --session <id> <cmd>`
- `runas-user [--admin|--elevated] [--detach] [--log <f>] -p <pwd> <user> <cmd>` (force-logon non-logged-in user)

## 6. Detached Background (`bg` / `dropbear_bg_start`)
- `bg [--log <file>] [--active|--user <u|id>|--admin|--in-session] <cmd>` — uses `CREATE_BREAKAWAY_FROM_JOB`, survives SSH disconnect, returns `{"detached":true,"pid":...}`.

## 7. Full-Equivalent Pure-Rust CUA, Pixel-Exact Overlay & Session Screenshot (`--cua-mcp` / `dropbear_cua_repl` / `cua` / `screenshot`)
- **100% Pure-Rust CUA + `cua_repl`** (`--cua-mcp [--session <id>]` [`js`/`js_reset`/`js_add_node_module_dir`/`turn_ended`], MCP `dropbear_cua_repl`, `qjs` `globalThis.cua` + `globalThis.nodeRepl`, CLI/SSH `cua`):
  - Zero Node.js or external helper binaries; links standard Windows OS DLLs (`uiautomationcore.dll`, `user32.dll`, `gdi32.dll`) + pure-Rust HTTP/RFC 6455 WebSocket CDP client, silently hopping from Session 0 into the target interactive WTS desktop (`--elevated` `TokenLinkedToken` bypassing UIPI).
  - **Pixel-Exact Visual Overlay (`--cua-overlay-daemon`)**: OKLab/WCAG palette (`#339CFF`, `#0073D2`, `#AFDEFF`), `126x126` 8-segment Bezier concave AI dart cursor with `sigma=16` Gaussian fog & `550ms` cubic press scale, top-centered `y=56px` `r=8px` status card (`"Cua is using your computer"` `2.0s` shimmer + `"Esc to cancel"`), and `96px` 4-stop breathing screen-edge fades (`3.0s`). Auto-hidden during screenshots, excluded from `listWindows`, aborts on physical `Esc`, and fades out on `turn_ended`.
  - **Drop-In `@oai/sky` + Ergonomic `cua` (`node_repl` & `cua_repl`)**: Built-in `@oai/sky` (`import { sky } from "@oai/sky"` / `globalThis.sky` `window2` API) and `@oai/cua` resolve in-memory with zero Node.js or external helper binaries, allowing both `[mcp_servers.node_repl]` and `[mcp_servers.cua_repl]` to bind directly to `dropbear-win-x64.exe --cua-mcp`.
  - **Windows Native (`computer`)**: `cua.initialize()`, `cua.rewriteDocumentation()`, `cua.getState()`, `cua.listApps()`, `cua.listWindows()`, `cua.getApp({ windowId })` or `cua.getApp("App Name")`, `cua.launchApp("mspaint.exe")` / `cua.computer.launch_app({ app })` (supports KnownFolder GUIDs like `{1AC14E77-...}\mspaint.exe`, `shell:AppsFolder\` UWP AUMIDs, and paths, returning a bound `App` handle directly when a window opens), plus `app.focus()`, `app.maximize()`, `app.minimize()`, `app.restore()`, `app.close()`, and automatic per-window `screenshotId` carryover after `getScreenshot()` / `getAXStateAndScreenshot()`. `app.getAXState()` returns 18-level bilingual AX trees (`<indent><idx> <role_en> (<role_zh>) <Name>` + `Value:`/`Document text:`/`Secondary Actions:`/`ID:`); `app.getScreenshot()` returns `Uint8Array` (1 region) or `ScreenshotRegion[]` (`>1` regions with popups/menus; rejects `emit: false`); `app.getAXStateAndScreenshot()` returns `{ state, screenshot }` or `{ state, screenshots }`; `app.click(idx | [x, y], { mouseButton?, clickCount?, screenshotId? })`, `app.drag([x0, y0], [x1, y1], { screenshotId? })`, `app.scroll([x, y], dir, { pixels, screenshotId? })`, `app.paste(text, { format?: "text" })`, `app.pressKey(xdotoolCombo)`, `app.typeText(text, idx?)`, `app.setValue(idx, value)`, `app.performSecondaryAction(idx, exposedAction)` (`selectText` throws on Windows native apps).
  - **Browser (`browser`)**: `cua.listBrowsers()`, `cua.getBrowser({ id?, url? })` (`"cdp"`/`"chrome"`/`"edge"`/`"brave"`/`"iab"`/`"dot"`), `cua.listTabs({ browser? })`, `cua.createBrowserTab(browserId, url?)`, `cua.getTab(tabId | { url } | { mention }, { browser })` (`{ url }` requires `browser` and exact 1 match; `chrome://newtab` guarded).
- **Session Screenshot (`screenshot` / `--session-screenshot` / MCP `dropbear_session_screenshot`)**: `screenshot [--active|--session <id>|--user <u>] [--out <file.png|file.jpg>] [--primary|--region x,y,w,h] [--max-width <px>] [--format <png|jpeg>] [--quality <1-100>] [--include-overlay] [--base64]` (MCP `return_image: true` emits a native `image` content block without raw Base64 JSON text bloat).
- Persistent GUI app: `--desktop-launch [--session <id>] [--expect-user <u>] <prog> [args...]`.

## 8. Embedded `wsl-bridge` (WSL1/WSL2 Rust-Mux)
When `probe.wsl_bridge == true`, `DropbearWin` embeds and auto-supervises `wsl-bridge.exe` (zero Python/Perl, ~1-27ms):
- `wsl-bridge status` (live distro/user/tools/mounts JSON) | `wsl-bridge skill` (Linux/WSL guide)
- `wsl-bridge exec -- <cmd> [args...]` | `wsl-bash -c "<script>"` | `wsl-bridge path -w|-u <p>`
