# DropbearWin 原生 MCP

通用 MCP（`dropbear-win`）和专用桌面 REPL（`cua_repl`）都是 DropbearWin EXE 内的 stdio JSON-RPC 服务。无 HTTP 监听地址，也不需要另装脚本、解释器或 Python SDK。SSH 场景由 OpenSSH 在目标机上启动内置 stdio 入口。

| 服务 | Windows 本地进程 | SSH stdio 命令 |
| --- | --- | --- |
| 通用 MCP | `dropbear-win-x64.exe --mcp` | `ssh -T user@windows-host __dropbear_win_mcp_serve__` |
| 专用 CUA | `dropbear-win-x64.exe --cua-mcp [--user <name>\|--session <id>]` | `ssh -T user@windows-host "__dropbear_win_cua_mcp_serve__ --user <name>"` |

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
| 脚本、文件、哈希、网络、精确 argv 进程执行 | 首选 `dropbear_qjs`，支持 CommonJS、ESM 与顶层 `await`，参数见下表 |
| Linux/POSIX 工具链 | `dropbear_wsl`，例如 `{"args":["exec","--","git","status"]}` |
| 专用 Windows Shell 命令 | `dropbear_exec`，传 `command`、可选 `cwd` 和 `shell`（`cmd` 或 `powershell`） |
| 系统、会话和后台进程 | `dropbear_context`、`dropbear_sysinfo`、`dropbear_runas_user`、`dropbear_bg_start`。后两者的 `args` 为内置命令的参数串 |
| 无头 RDP 登录与自愈 | `dropbear_rdp`（`ensure`、`status`、`disconnect`、`save-profile`、`get-profile`、`clear-profile`），支持机器级 DPAPI 零会话冷启动自动登录 |
| Windows 桌面与浏览器操作 | `dropbear_cua`、`dropbear_cua_repl`（内置 `@oai/sky`、`@oai/cua`、`nodeRepl`）或专用 `cua_repl` |
| 会话截图 | `dropbear_session_screenshot`，可指定 `session_id`、`format`、`quality`、`max_width`、`include_overlay`、`return_image` |

## `dropbear_qjs` 参数

从 `code`、`expr`、`file` 中选一个作为入口，其余字段可选。

| 参数 | 类型 | 用途 |
| --- | --- | --- |
| `code` | 字符串 | JavaScript 源码。ESM 中用 `print()` 写入 stdout。 |
| `expr` | 字符串 | 求值并在经典脚本模式下打印表达式结果。 |
| `file` | 字符串 | 脚本路径。`.mjs` 默认按 ESM 执行，`-` 从 `stdin` 读源码。 |
| `cwd` | 字符串 | 初始工作目录。 |
| `args` | 字符串数组 | 脚本参数，通过 `ARGS` 读取。 |
| `stdin` | 字符串 | 通过 `STDIN` 或 `std.in` 读取，`file` 为 `-` 时作为源码。 |
| `module` | 布尔值 | `true` 强制 ESM，支持顶层 `await` 和动态 `import()`，`false` 强制经典脚本。 |
| `script` | 布尔值 | `true` 强制经典脚本，优先于 `module`。 |
| `std` | 布尔值 | `true` 将 `std`、`os`、`bjson` 挂为全局对象。 |
| `include` | 字符串数组 | 在入口之前依次执行的脚本路径，按当前工作目录解析。 |
| `env` | 对象，值均为字符串 | 注入环境覆盖，供 `env.get()` 和子进程读取。非字符串值会报错。 |
| `memory_limit` | 整数或字符串 | QuickJS 堆上限，接收字节数或如 `128M` 的大小字符串，默认 256 MiB。 |
| `stack_size` | 整数或字符串 | QuickJS 栈上限，接收字节数或如 `2M` 的大小字符串，默认 2 MiB。 |

大小字符串接受 `K`、`M`、`G` 后缀。MCP 字段用下划线，CLI 选项为 `--memory-limit`、`--stack-size`，SSH 子系统 `QJS1` 头字段为 `memory-limit`、`stack-size`。

```json
{"module":true,"env":{"NAME":"world"},"code":"import {sprintf} from 'qjs:std'; await new Promise(r => setTimeout(r, 1)); print(sprintf('hello %s', env.get('NAME')));"}
```

执行结果的文本块包含 `exit_code`、`stdout` 和 `stderr`。参数非法或脚本退出码非零时，工具结果标记 `isError`。

- 内置模块包括 `fs`、`path`（`posix`/`win32`）、`proc`、`child_process`、`http`/`https`、`net`、`crypto`、`url`、`util`、`events`、`qjs:std`、`qjs:os`、`qjs:bjson`。核心模块支持 `node:` 别名，CommonJS `require()` 还支持本地相对路径、`.json` 和 `node_modules`。
- 宿主 API 包括 `fs` 原子写、原始字节、`open/read/write/seek/fstat/fsync/close`、`walk/glob`，`proc.exec/spawn/sessions/pid/kill`，以及 `env.get/set/unset/cwd/chdir`。另有 `hash`、`base64`、`net`、`http`、`cua`、`nodeRepl`、`sleep` 和定时器。
- Web API 包括基于 WinHTTP 的异步并发 `fetch`、`Headers`/`Response`、`URL`/`URLSearchParams`、UTF-8 `TextEncoder`/`TextDecoder`，以及 `crypto` 的随机值、UUID、SHA-256 和 HMAC-SHA-256。

## 独立 SSH 子系统与桌面 REPL

独立 SSH 客户端也可直接打开 `dropbear-exec-v1` 子系统，通过 DBX1（UTF-8 字段）或 DBX2（Base64 字段）发送程序、工作目录、环境、argv 和二进制 stdin。这不是 MCP 工具。

`cua_repl` 提供 `js`、`js_reset`、`js_add_node_module_dir`、`turn_ended`。操作前以 `runas-user --list` 核实 WTS 会话，像素坐标使用同一 App 绑定的最新截图及其 `screenshotId`。接口详见 [Skill](../skills/dropbear-win/SKILL.md) 和 [MCP 参考](../skills/dropbear-win/references/mcp.md)。
