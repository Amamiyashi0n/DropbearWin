---
name: dropbear-win
description: Operate DropbearWin Windows SSH hosts (pure Rust) — prioritize built-in qjs (QuickJS-NG, zero cmd.exe, zero temp files) for scripting, file/JSON/base64/hash, TCP/UDP (net), and HTTP/HTTPS (http) tasks; also probe identity/capabilities, run Windows/WSL commands, transfer files (SFTP/SCP), switch users (runas-user), detach jobs (bg), and manage desktop sessions.
---

# DropbearWin

Never hardcode credentials; use connection env or secret store.

## 1. Discovery (check on connect)
- Banner & SSH ident advertise discovery endpoints; reload Skill/MCP only when SHA-256 changes.
- SSH commands: `__dropbear_win_probe__`, `__dropbear_win_manifest__`, `__dropbear_win_guide__`, `__dropbear_win_skill__`, `__dropbear_win_mcp__`.
- MCP tools: `dropbear_manifest`, `dropbear_context`, `dropbear_guide` (or resources `dropbear://context`, `dropbear://guide`; prompt `dropbear_onboarding`).
- **Identity rule**: SSH username is an auth label; ordinary exec inherits the server Windows token (`LocalSystem` / Session 0 when running as a service). Always read live `windows_user`, `access_token`, `session_id`, `shell`, `sftp_default_dir`, `tools`, `wsl_bridge`.
- **Single-binary embedded Skill & MCP**: `SKILL.md`, `wsl-bridge-skill.md`, `mcp.json`, and the stdio MCP server are compiled directly into the EXE (no files extracted beside the EXE). Run local MCP via `dropbear-win-x64.exe --mcp` or over SSH via `ssh user@host __dropbear_win_mcp_serve__`.

## 2. Built-in Read-Only Queries
Run standalone via SSH exec: `uname [-a|-n|-r|-v|-m|-o]`, `sysinfo`, `cpuinfo`, `meminfo`, `diskinfo`, `toolsinfo`.
Server refreshes merged `HKLM`+`HKCU` `PATH` on every connection and exposes discovered paths in `probe.tools`.

## 3. Execution & Scripting (Prefer `qjs`)
- **Prefer built-in `qjs` (QuickJS-NG) whenever writing/running scripts or editing files**: pipe multi-line scripts via `qjs - [args...]` (zero temp files, instant startup, UTF-8 safe) or run `qjs [-C <dir>] -e "<js>"` / `qjs -p "<expr>"` / `qjs --stdin -e "<js>"` / `qjs <file>` (runs in-process, bypassing the 8 KB `cmd.exe` limit even with `cd <dir> && qjs ... 2>&1`) instead of spawning PowerShell/Python or dropping temporary `.ps1`/`.py`/`.cmd` scripts. Globals: `print`, `console.{log,info,warn,error}`, `exit(code)`, `ARGS`, `STDIN`, `fs.{read,write,append,readBytes,writeBytes,readJson,writeJson,copy,rename,exists,ls,stat,mkdir,rm}`, `base64.{encode,decode,decodeText}` (`b64encode`/`b64decode`), `env.{get,all,cwd,temp}`, `hash.{sha256,sha256File}`, `net.{resolve,tcpPing,tcpRequest,udpSend}` (TCP/UDP sockets), `http.{request,get,post,put,delete}` (native WinHTTP with HTTPS/TLS 1.2+ & system proxy). Supports direct in-process I/O redirections (`<`, `>`, `>>`, `2>`, `2>>`, `2>&1`, `1>&2`, `&>`, `&>>`, `NUL`, `/dev/null`) without invoking `cmd.exe` plus native Rust pipes `|`, `&&`/`||`/`;`/`&`/newlines, `cd`, `set`/`K=V`, `runas-user`/`bg`/`wsl-bash` chains, and dedicated SSH subsystem `ssh -s HOST qjs` (`dropbear-qjs-v1`, raw JS or `QJS1\n<json>\n<stdin>` with live streaming stdout/stderr) — `qjs` never falls back to `cmd.exe`, including under `dropbear_exec`, DBX1/DBX2, `runas-user`, and `bg`. Fall back to PowerShell/Python/WSL only for Windows-only APIs (COM/WMI/SCM) or external toolchains.
- Default shell is `cmd.exe` (non-PTY raw bytes); avoid PTY for automation.
- **Auto-staging (>7.5 KB)**: Commands >7.5 KB without top-level `& | > <` are automatically unwrapped and staged to temp scripts:
  - `powershell`/`pwsh -Command` -> UTF-8 BOM `.ps1` (`-ExecutionPolicy Bypass -File`)
  - `python`/`python3 -c` -> `.py` (extra argv preserved)
  - `node -e/--eval` -> `.js` / `.mjs`
  - `wsl-bash -c` -> LF `.sh` (`/mnt/<drive>/...`)
  - Other long commands -> `.cmd` with `chcp 65001 >nul`
- **Structured exec (`dropbear-exec-v1`, DBX1/DBX2)**: Zero shell escaping, exact argv/cwd/UTF-8 env, lossless binary stdin/stdout (used by `dropbear_exec` / `dropbear_run_script`).

## 4. File Transfer (Compressed SCP `-z` Recommended for Low Bandwidth, SFTP v3 & Legacy SCP)
- **RECOMMENDED (Low Bandwidth): Compressed SCP (`scp -z` / `-C`, compress-to-disk before transfer)** -- always prefer compressed SCP over raw SFTP/SCP when link bandwidth is limited:
  - **Download (`scp -z -f <path>`, `-zr` for dirs)**: Server gzip-compresses each file to a staged temp `.gz` on disk first, streams exact compressed bytes (`<name>.gz`), and auto-cleans the stage file.
  - **Upload (`scp -z -t <dest>`, `-zd` for dirs)**: Client sends gzip-compressed payload; server stages `.gz` to disk, validates `1f 8b` magic, atomically decompresses to `<dest>` (stripping `.gz` in dir mode), and removes the temp stage file.
  - **Standard OpenSSH client**: Pass `-O -C` (`scp -O -C ...`) to enable SSH transport-layer zlib compression.
- Native SFTP v3 (`sftp`) and Legacy SCP (`scp -O`, `-r`) built in. Use `/` paths (`C:/...` or `/C:/...`) from POSIX clients.
- **Default transfer dir** (`probe.sftp_default_dir`): 3-tier priority -> (1) active/logged-on user `AppData\Local\Temp`, (2) built-in Administrator (`RID -500`) `AppData\Local\Temp`, (3) ephemeral `<exe_dir>\temp` (wiped on startup/shutdown). Never defaults to `C:\Windows\TEMP`.

## 5. Silent User Switching (`runas-user` / `dropbear_run_as_user`)
Use when a task needs a user's `USERPROFILE`, `HKCU`, Git/SSH keys, or Credential Manager:
- `runas-user --list` — JSON list of logged-on WTS sessions (`session_id`, `domain`, `username`, `state`)
- `runas-user [--admin] [--in-session] [--detach] [--log <f>] --active <cmd>`
- `runas-user [--admin] [--in-session] [--detach] [--log <f>] <user> <cmd>`
- `runas-user [--admin] [--detach] [--log <f>] --session <id> <cmd>`
- `runas-user [--admin] [--detach] [--log <f>] -p <pwd> <user> <cmd>` (force-logon non-logged-in user)
- `--admin` elevates split UAC token via `TokenLinkedToken`; `--in-session` binds to user WTS session silently.

## 6. Detached Background (`bg` / `dropbear_bg_start`)
- `bg [--log <file>] [--active|--user <u|id>|--admin|--in-session] <cmd>`
- Uses `CREATE_BREAKAWAY_FROM_JOB`, survives SSH disconnect, returns `{"detached":true,"pid":...}`.

## 7. Desktop Sessions & GUI (MCP / `--desktop-launch`)
- **Full-Equivalent Pure-Rust CUA (`cua` / `--cua-repl` / `qjs` `globalThis.cua` / MCP `dropbear_cua_repl` & `dropbear_cua`)**: 100% pure-Rust Win32 + `uiautomationcore.dll` + `CF_HTML` clipboard + CDP WebSocket engine. Persistent JS `dropbear_cua_repl` supports top-level `await` & cross-turn variables (`cua.getState/listApps/listWindows/getApp/listBrowsers/getBrowser/createBrowserTab/getTab/computer.launch_app` + `App/Tab.{getAXState,getScreenshot,getAXStateAndScreenshot,click,drag,scroll,paste,pressKey,typeText,selectText,setValue,performSecondaryAction}`). CLI/SSH: `cua <state|apps|windows|ax|ax-shot|screenshot|focus|click|move|drag|scroll|paste|clipboard|type|key|set-value|select-text|secondary|launch|browsers|tabs> [opts]`.
- **Session Screenshot (`screenshot` / `--session-screenshot` / MCP `dropbear_session_screenshot`)**: `screenshot [--active|--session <id>|--user <u>] [--out <file.png>] [--primary|--region x,y,w,h] [--max-width <px>] [--base64]` -- captures lossless PNG of the target WTS desktop silently in-session (use `--max-width 1280` + `scp -z` for low bandwidth).
- Persistent GUI app: `dropbear_desktop_launch` / `--desktop-launch [--session <id>] [--expect-user <u>] <prog> [args...]`.
- Session tools: `dropbear_session_list`, `dropbear_session_exec`, `dropbear_session_screenshot` (virtual desktop PNG), `dropbear_session_display`, `dropbear_session_set_resolution` (verify `applied`/`verified`), `dropbear_session_worker_start`/`call`/`stop`, `dropbear_session_ui` (`windows`, `focus`, `click`, `text`, `keys`). Always verify target UI/app result after action.
- Full MCP schemas & env vars: see `references/mcp.md`.

## 8. Embedded `wsl-bridge` (WSL1/WSL2 Rust-Mux)
When `probe.wsl_bridge == true`, `DropbearWin` embeds and auto-supervises `wsl-bridge.exe` (zero Python/Perl, ~1-27ms):
- `wsl-bridge status` (live distro/user/tools/mounts JSON) | `wsl-bridge skill` (Linux/WSL guide)
- `wsl-bridge exec -- <cmd> [args...]` | `wsl-bash -c "<script>"` | `wsl-bridge path -w|-u <p>`
