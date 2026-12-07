# Embedded MCP reference

DropbearWin serves both MCP endpoints directly from the Windows executable. No separate runtime, unpacked helper files, or HTTP listener is required.

| Endpoint | Local stdio | Remote stdio over authenticated SSH |
| --- | --- | --- |
| `dropbear-win` | `dropbear-win-x64.exe --mcp` | `ssh -T user@host __dropbear_win_mcp_serve__` |
| `cua_repl` | `dropbear-win-x64.exe --cua-mcp [--user <name>\|--session <id>]` | `ssh -T user@host "__dropbear_win_cua_mcp_serve__ --user <name>"` |

Use OpenSSH host-key verification and normal SSH credentials. Keep stdin and stdout connected to the MCP client and do not allocate a PTY. See [the deployment guide](../../../docs/agent-mcp.md) for a client configuration example.

The manifest reports `storage: "in-binary"` and SHA-256 values. Read it using `__dropbear_win_manifest__` or `dropbear://manifest`. Discover tools with `tools/list` and read documentation with `resources/read` (`dropbear://skill`, `dropbear://wsl-skill`, and `dropbear://guide`).

## Execution

1. Use `dropbear_qjs` for JavaScript, files, networking, and exact-argv process execution. See its parameters and runtime APIs below.
2. Use `dropbear_wsl` with an `args` array for Linux tools, for example `{"args":["exec","--","git","status"]}`.
3. Use `dropbear_exec` for commands that require a Windows shell. Pass `command`, optionally `cwd` and `shell` (`cmd` or `powershell`).

`dropbear_context` reports the Windows user, token and session. An SSH username does not select a Windows user. `dropbear_runas_user` and `dropbear_bg_start` accept the native command's argument string in `args`; `{"args":"--list"}` on the former enumerates WTS sessions. `dropbear-exec-v1` is an independent SSH subsystem with DBX1/DBX2 framing, not an MCP tool.

## `dropbear_qjs` parameters

Supply `code`, `expr`, or `file` as the entry point. All other fields are optional.

| Parameter | Type | Behavior |
| --- | --- | --- |
| `code` | string | JavaScript source. Use `print()` for stdout from an ES module. |
| `expr` | string | Evaluate an expression and print its result in classic mode. |
| `file` | string | Script file. `.mjs` defaults to ESM. Use `-` to read source from `stdin`. |
| `cwd` | string | Initial working directory. |
| `args` | string[] | Script arguments exposed as `ARGS`. |
| `stdin` | string | Input exposed as `STDIN` and `std.in`, or the source if `file` is `-`. |
| `module` | boolean | `true` forces ESM with top-level `await` and dynamic `import()`. `false` forces classic mode. |
| `script` | boolean | `true` forces classic mode and takes precedence over `module`. |
| `std` | boolean | `true` exposes `std`, `os`, and `bjson` as globals. |
| `include` | string[] | Script paths executed in order before the entry point, relative to the current working directory. |
| `env` | object of string values | Environment overrides visible to `env.get()` and child processes. Non-string values are rejected. |
| `memory_limit` | integer or string | QuickJS heap limit in bytes or a size such as `128M`. Default 256 MiB. |
| `stack_size` | integer or string | QuickJS stack limit in bytes or a size such as `2M`. Default 2 MiB. |

Limit strings accept `K`, `M`, or `G` suffixes. Use underscores for MCP fields. The CLI uses `--memory-limit` and `--stack-size`, and the SSH `QJS1` header uses `memory-limit` and `stack-size`.

```json
{"module":true,"env":{"NAME":"world"},"code":"import {sprintf} from 'qjs:std'; await new Promise(r => setTimeout(r, 1)); print(sprintf('hello %s', env.get('NAME')));"}
```

Successful calls return `exit_code`, `stdout`, and `stderr` as JSON inside a text content block. Invalid arguments or a nonzero script exit set the tool result's `isError` flag.

**Runtime APIs**

- Modules include `fs`, `path` (`posix`/`win32`), `proc`, `child_process`, `http`/`https`, `net`, `crypto`, `url`, `util`, `events`, `qjs:std`, `qjs:os`, and `qjs:bjson`. Core modules accept `node:` aliases. CommonJS `require()` also resolves relative files, `.json`, and `node_modules`.
- Host globals include `fs` for atomic writes, raw bytes, `open/read/write/seek/fstat/fsync/close`, `walk` and `glob`, `proc` for `exec`, `spawn`, `sessions`, `pid`, and `kill`, and `env` for `get/set/unset/cwd/chdir`. Also available are `hash`, `base64`, `net`, `http`, `cua`, `nodeRepl`, `sleep`, and timers.
- Web APIs include concurrent async `fetch` via WinHTTP, `Headers`/`Response`, `URL`/`URLSearchParams`, UTF-8 `TextEncoder`/`TextDecoder`, and `crypto` for random values, UUIDs, SHA-256, and HMAC-SHA-256.

## Desktop

Use `dropbear_cua` for native actions, `dropbear_rdp` for headless `127.0.0.1` loopback RDP desktop bootstrap and DPAPI profile management (`ensure`, `status`, `disconnect`, `save-profile`, `get-profile`, `clear-profile`), or `dropbear_cua_repl` for persistent JavaScript (`sky` / `@oai/sky`, `cua` / `@oai/cua`, `nodeRepl`) via the general endpoint. The dedicated `--cua-mcp` endpoint provides `js`, `js_reset`, `js_add_node_module_dir`, and `turn_ended`. Scope it to the intended WTS user (`--user <name>`) or session (`--session <id>`). When a DPAPI profile is sealed once via `rdp save-profile --user <name> --password-stdin`, zero-session cold boots self-heal automatically. For coordinate actions, use the current screenshot from the same App binding and pass its `screenshotId`.

`dropbear_session_screenshot` can return a PNG or baseline JPEG. For compact native image content, pass `{"session_id":2,"format":"jpeg","quality":70,"max_width":1280,"include_overlay":true,"return_image":true}`.
