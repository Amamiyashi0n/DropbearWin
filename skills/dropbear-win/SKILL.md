---
name: dropbear-win
description: Operate DropbearWin Windows SSH hosts (pure Rust) — prioritize built-in qjs (QuickJS-NG, zero cmd.exe, zero temp files) for scripting, file/JSON/base64/hash, TCP/UDP (net), and HTTP/HTTPS (http) tasks; also probe identity/capabilities, run Windows/WSL commands, transfer files (compressed SCP -z / SFTP), switch users (runas-user), detach jobs (bg), and drive full-equivalent pure-Rust CUA + cua_repl desktop/browser sessions.
---

# DropbearWin

Never hardcode credentials; use connection env or secret store.

## 1. Discovery (check on connect)
- Banner & SSH ident advertise discovery endpoints; reload Skill/MCP only when SHA-256 changes.
- SSH commands: `__dropbear_win_probe__`, `__dropbear_win_manifest__`, `__dropbear_win_guide__`, `__dropbear_win_skill__`, `__dropbear_win_mcp__`.
- MCP servers:
  - General DropbearWin MCP: `dropbear-win-x64.exe --mcp` or `ssh user@host __dropbear_win_mcp_serve__` (includes `dropbear_qjs`, `dropbear_cua_repl`, `dropbear_cua`, `dropbear_session_screenshot`, `dropbear_runas_user`, `dropbear_wsl`, etc.).
  - Dedicated drop-in `cua_repl` MCP (`serverInfo.name = "cua_repl"`): `dropbear-win-x64.exe --cua-mcp` (`cua-repl.cmd`) or `ssh user@host __dropbear_win_cua_mcp_serve__` — exposes `js` (`{ code, title?, timeout_ms? }`), `reset` (`{}`), and `turn_ended` (`{}`), returning native multimodal MCP `{ type: "text" }` + `{ type: "image", mimeType: "image/png" }` content blocks and honoring `CUA_REPL_ENABLED_SURFACES`, `CUA_REPL_BROWSER_ENV`, and `NODE_REPL_JS_BANNER`.
- **Identity rule**: SSH username is an auth label; ordinary exec inherits the server Windows token (`LocalSystem` / Session 0 when running as a service). Always read live `windows_user`, `access_token`, `session_id`, `shell`, `sftp_default_dir`, `tools`, `wsl_bridge`.

## 2. Built-in Read-Only Queries
Run standalone via SSH exec: `uname [-a|-n|-r|-v|-m|-o]`, `sysinfo`, `cpuinfo`, `meminfo`, `diskinfo`, `toolsinfo`.
Server refreshes merged `HKLM`+`HKCU` `PATH` on every connection and exposes discovered paths in `probe.tools`.

## 3. Execution & Scripting (Prefer `qjs`)
- **Prefer built-in `qjs` (QuickJS-NG) whenever writing/running scripts or editing files**: pipe multi-line scripts via `qjs - [args...]` (zero temp files, instant startup, UTF-8 safe) or run `qjs [-C <dir>] -e "<js>"` / `qjs -p "<expr>"` / `qjs --stdin -e "<js>"` / `qjs <file>` (runs in-process, bypassing the 8 KB `cmd.exe` limit) instead of spawning PowerShell/Python or dropping temporary `.ps1`/`.py`/`.cmd` scripts. Globals: `print`, `console.{log,info,warn,error}`, `exit(code)`, `ARGS`, `STDIN`, `nodeRepl.{env,write,emitImage}`, `cua`, `fs.{read,write,append,readBytes,writeBytes,readJson,writeJson,copy,rename,exists,ls,stat,mkdir,rm}`, `base64.{encode,decode,decodeText}`, `env.{get,all,cwd,temp}`, `hash.{sha256,sha256File}`, `net.{resolve,tcpPing,tcpRequest,udpSend}`, `http.{request,get,post,put,delete}`.
- Default shell is `cmd.exe` (non-PTY raw bytes); avoid PTY for automation.
- **Auto-staging (>7.5 KB)**: Commands >7.5 KB without top-level `& | > <` are automatically unwrapped and staged to temp scripts.
- **Structured exec (`dropbear-exec-v1`, DBX1/DBX2)**: Zero shell escaping, exact argv/cwd/UTF-8 env, lossless binary stdin/stdout.

## 4. File Transfer (Compressed SCP `-z` Recommended for Low Bandwidth, SFTP v3 & Legacy SCP)
- **RECOMMENDED (Low Bandwidth): Compressed SCP (`scp -z` / `-C`, compress-to-disk before transfer)** — always prefer compressed SCP over raw SFTP/SCP when link bandwidth is limited:
  - **Download (`scp -z -f <path>`, `-zr` for dirs)**: Server gzip-compresses each file to a staged temp `.gz` on disk first, streams exact compressed bytes (`<name>.gz`), and auto-cleans the stage file.
  - **Upload (`scp -z -t <dest>`, `-zd` for dirs)**: Client sends gzip-compressed payload; server stages `.gz` to disk, validates `1f 8b` magic, atomically decompresses to `<dest>` (stripping `.gz` in dir mode), and removes the temp stage file.
  - **Standard OpenSSH client**: Pass `-O -C` (`scp -O -C ...`) to enable SSH transport-layer zlib compression.
- Native SFTP v3 (`sftp`) and Legacy SCP (`scp -O`, `-r`) built in. Use `/` paths (`C:/...` or `/C:/...`) from POSIX clients.
- **Default transfer dir** (`probe.sftp_default_dir`): 3-tier priority -> (1) active/logged-on user `AppData\Local\Temp`, (2) built-in Administrator (`RID -500`) `AppData\Local\Temp`, (3) ephemeral `<exe_dir>\temp` (wiped on startup/shutdown).

## 5. Silent User Switching (`runas-user` / `dropbear_runas_user`)
Use when a task needs a user's `USERPROFILE`, `HKCU`, Git/SSH keys, or Credential Manager:
- `runas-user --list` — JSON list of logged-on WTS sessions (`session_id`, `domain`, `username`, `state`)
- `runas-user [--admin] [--in-session] [--detach] [--log <f>] --active <cmd>`
- `runas-user [--admin] [--in-session] [--detach] [--log <f>] <user> <cmd>`
- `runas-user [--admin] [--detach] [--log <f>] --session <id> <cmd>`
- `runas-user [--admin] [--detach] [--log <f>] -p <pwd> <user> <cmd>` (force-logon non-logged-in user)

## 6. Detached Background (`bg` / `dropbear_bg_start`)
- `bg [--log <file>] [--active|--user <u|id>|--admin|--in-session] <cmd>` — uses `CREATE_BREAKAWAY_FROM_JOB`, survives SSH disconnect, returns `{"detached":true,"pid":...}`.

## 7. Full-Equivalent Pure-Rust CUA & Session Screenshot (`--cua-mcp` / `dropbear_cua_repl` / `cua` / `screenshot`)
- **100% Pure-Rust CUA + `cua_repl`** (`--cua-mcp` [`js`/`reset`/`turn_ended`], MCP `dropbear_cua_repl`, `qjs` `globalThis.cua` + `globalThis.nodeRepl`, CLI/SSH `cua`):
  - Zero Node.js or external crates; links standard Windows OS DLLs (`uiautomationcore.dll`, `user32.dll`, `gdi32.dll`) + pure-Rust HTTP/RFC 6455 WebSocket CDP client, silently hopping from Session 0 into the active interactive WTS desktop.
  - **Windows Native (`computer`)**: `cua.initialize()`, `cua.rewriteDocumentation()`, `cua.getState()`, `cua.listApps()`, `cua.listWindows()`, `cua.getApp({ windowId })` or `cua.getApp("App Name")`, `cua.computer.launch_app({ app })`. `app.getAXState()` always returns full AX trees with exposed UIA `actions=[...]`; `app.getScreenshot()` returns `Uint8Array` (1 region) or `ScreenshotRegion[]` (`>1` regions with popups/menus; rejects `emit: false`); `app.getAXStateAndScreenshot()` returns `{ state, screenshot }` or `{ state, screenshots }`; `app.click(idx | [x, y], { mouseButton?, clickCount?, screenshotId? })`, `app.drag([x0, y0], [x1, y1], { screenshotId? })`, `app.scroll([x, y], dir, { pixels, screenshotId? })`, `app.paste(text, { format?: "text" })`, `app.pressKey(xdotoolCombo)`, `app.typeText(text, idx?)`, `app.setValue(idx, value)`, `app.performSecondaryAction(idx, exposedAction)` (`selectText` throws on Windows native apps).
  - **Browser (`browser`)**: `cua.listBrowsers()`, `cua.getBrowser({ id?, url? })` (`"cdp"`/`"chrome"`/`"edge"`/`"brave"`/`"iab"`/`"dot"`), `cua.listTabs({ browser? })`, `cua.createBrowserTab(browserId, url?)`, `cua.getTab(tabId | { url } | { mention }, { browser })` (`{ url }` requires `browser` and exact 1 match; `chrome://newtab` guarded). `Tab` supports stateful AX diffing (`disableDiffing` + post-screenshot full-tree reset), `click` with `key` + `durationMs`, `scroll` in `pages`, `paste` (`"text"|"md"|"html"`), and `selectText` (`prefix`/`suffix`/`selectionType`).
- **Session Screenshot (`screenshot` / `--session-screenshot` / MCP `dropbear_session_screenshot`)**: `screenshot [--active|--session <id>|--user <u>] [--out <file.png>] [--primary|--region x,y,w,h] [--max-width <px>] [--base64]` (use `--max-width 1280` + `scp -z` for low bandwidth).
- Persistent GUI app: `--desktop-launch [--session <id>] [--expect-user <u>] <prog> [args...]`.

## 8. Embedded `wsl-bridge` (WSL1/WSL2 Rust-Mux)
When `probe.wsl_bridge == true`, `DropbearWin` embeds and auto-supervises `wsl-bridge.exe` (zero Python/Perl, ~1-27ms):
- `wsl-bridge status` (live distro/user/tools/mounts JSON) | `wsl-bridge skill` (Linux/WSL guide)
- `wsl-bridge exec -- <cmd> [args...]` | `wsl-bash -c "<script>"` | `wsl-bridge path -w|-u <p>`
