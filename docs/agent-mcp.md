# DropbearWin 原生 MCP

通用 MCP（`dropbear-win`）和专用桌面 REPL（`cua_repl`）都是 DropbearWin EXE 内的 stdio JSON-RPC 服务。无 HTTP 监听地址，也不需要另装脚本、解释器或 Python SDK。SSH 场景由 OpenSSH 在目标机上启动内置 stdio 入口。

| 服务 | Windows 本地进程 | SSH stdio 命令 |
| --- | --- | --- |
| 通用 MCP | `dropbear-win-x64.exe --mcp` | `ssh -T user@windows-host __dropbear_win_mcp_serve__` |
| 专用 CUA | `dropbear-win-x64.exe --cua-mcp --session 2` | `ssh -T user@windows-host "__dropbear_win_cua_mcp_serve__ --session 2"` |

支持 `mcpServers` 的客户端可参考以下配置。先核实并登记 SSH 主机密钥，使用客户端已有的认证配置。stdio 不要分配 PTY，也不要关闭 stdin。

```json
{
  "mcpServers": {
    "dropbear-win": {
      "command": "ssh",
      "args": ["-T", "user@windows-host", "__dropbear_win_mcp_serve__"]
    },
    "cua_repl": {
      "command": "ssh",
      "args": ["-T", "user@windows-host", "__dropbear_win_cua_mcp_serve__ --session 2"]
    }
  }
}
```

SSH 用户名只是认证标签。本地 MCP 继承启动进程的 Windows 身份，SSH MCP 默认继承服务端 Windows 身份。先查 `dropbear_context` 的 `windows_user`、`access_token` 和 `session_id`；需要桌面用户时，显式选择 WTS 用户或会话。

## 发现与工具

`__dropbear_win_manifest__` 的 `storage` 为 `in-binary`，包括内嵌 Skill 和 MCP 描述的 SHA-256。`__dropbear_win_skill__` 与 `__dropbear_win_mcp__` 直接返回对应内容，不写入磁盘。MCP 的 `resources/list` 和 `resources/read` 可查阅 `dropbear://context`、`dropbear://guide`、`dropbear://manifest`、`dropbear://skill`、`dropbear://wsl-skill`。

以服务端 `tools/list` 的参数 Schema 为准。

| 用途 | 工具 |
| --- | --- |
| 文件、哈希、网络、精确 argv 进程执行 | 首选 `dropbear_qjs`。传 `code`、`expr` 或 `file`，可选 `cwd`、`args`、`stdin` |
| Linux/POSIX 工具链 | `dropbear_wsl`，例如 `{"args":["exec","--","git","status"]}` |
| 专用 Windows Shell 命令 | `dropbear_exec`，传 `command`、可选 `cwd` 和 `shell`（`cmd` 或 `powershell`） |
| 系统、会话和后台进程 | `dropbear_context`、`dropbear_sysinfo`、`dropbear_runas_user`、`dropbear_bg_start`。后两者的 `args` 为内置命令的参数串 |
| Windows 桌面操作 | `dropbear_cua`、`dropbear_cua_repl` 或专用 `cua_repl` |
| 会话截图 | `dropbear_session_screenshot`，可指定 `session_id`、`format`、`quality`、`max_width`、`include_overlay`、`return_image` |

独立 SSH 客户端也可直接打开 `dropbear-exec-v1` 子系统，通过 DBX1（UTF-8 字段）或 DBX2（Base64 字段）发送程序、工作目录、环境、argv 和二进制 stdin。这不是 MCP 工具。

`cua_repl` 提供 `js`、`js_reset`、`js_add_node_module_dir`、`turn_ended`。操作前以 `runas-user --list` 核实 WTS 会话，像素坐标使用同一 App 绑定的最新截图及其 `screenshotId`。接口详见 [Skill](../skills/dropbear-win/SKILL.md) 和 [MCP 参考](../skills/dropbear-win/references/mcp.md)。
