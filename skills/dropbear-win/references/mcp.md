# Embedded MCP reference

DropbearWin serves both MCP endpoints directly from the Windows executable. No separate runtime, unpacked helper files, or HTTP listener is required.

| Endpoint | Local stdio | Remote stdio over authenticated SSH |
| --- | --- | --- |
| `dropbear-win` | `dropbear-win-x64.exe --mcp` | `ssh -T user@host __dropbear_win_mcp_serve__` |
| `cua_repl` | `dropbear-win-x64.exe --cua-mcp --session 2` | `ssh -T user@host "__dropbear_win_cua_mcp_serve__ --session 2"` |

Use OpenSSH host-key verification and normal SSH credentials. Keep stdin and stdout connected to the MCP client and do not allocate a PTY. See [the deployment guide](../../../docs/agent-mcp.md) for a client configuration example.

The manifest reports `storage: "in-binary"` and SHA-256 values. Read it using `__dropbear_win_manifest__` or `dropbear://manifest`. Discover tools with `tools/list` and read documentation with `resources/read` (`dropbear://skill`, `dropbear://wsl-skill`, and `dropbear://guide`).

## Execution

1. Use `dropbear_qjs` for JavaScript, files, networking, and exact argv process execution. Supply `code`, `expr`, or `file`; `cwd`, `args`, and `stdin` are optional. The host exposes `fs`, `proc`, `env`, `hash`, `base64`, `net`, and `http`.
2. Use `dropbear_wsl` with an `args` array for Linux tools, for example `{"args":["exec","--","git","status"]}`.
3. Use `dropbear_exec` for commands that require a Windows shell. Pass `command`, optionally `cwd` and `shell` (`cmd` or `powershell`).

`dropbear_context` reports the Windows user, token and session. An SSH username does not select a Windows user. `dropbear_runas_user` and `dropbear_bg_start` accept the native command's argument string in `args`; `{"args":"--list"}` on the former enumerates WTS sessions. `dropbear-exec-v1` is an independent SSH subsystem with DBX1/DBX2 framing, not an MCP tool.

## Desktop

Use `dropbear_cua` for native actions or `dropbear_cua_repl` for persistent JavaScript via the general endpoint. The dedicated endpoint provides `js`, `js_reset`, `js_add_node_module_dir`, and `turn_ended`. Scope it to the intended WTS session and verify the session owner. For coordinate actions, use the current screenshot from the same App binding and pass its `screenshotId`.

`dropbear_session_screenshot` can return a PNG or baseline JPEG. For compact native image content, pass `{"session_id":2,"format":"jpeg","quality":70,"max_width":1280,"include_overlay":true,"return_image":true}`.
