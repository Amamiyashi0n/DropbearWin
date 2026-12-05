# Windows 服务与升级

`DropbearWin` 可以前台运行，也可以由 Windows SCM 作为服务运行。SSH 账号独立于 Windows 账号，服务默认以 LocalSystem 身份执行。用 `__dropbear_win_probe__` 核对实际 Windows 身份。

## 安装与配置

在管理员 PowerShell 中运行：

```powershell
.\dropbear-win-x64.exe --install-autostart
# 也可分开指定地址与端口
.\dropbear-win-x64.exe --install-autostart --bind 127.0.0.1 --port 22222
sc.exe qc DropbearWin
sc.exe query DropbearWin
```

内置安装把 EXE 放到系统盘的 `Program Files\DropbearWin`，将 `account.conf`、`hostkey_ed25519_openssh` 和 `authorized_keys` 迁移到 `%ProgramData%\DropbearWin` 后注册自动启动服务。已存在的不同数据不会被覆盖。无有效账号时，可先用 `--setup` 或 `--set-account <user> <pass>` 初始化。安装会生成 CLI shims 和 `uninstall-dropbear-service.cmd`。MCP 直接用 EXE 的 `--mcp` 或 `--cua-mcp`，无外置脚本。

交互控制台启动便携实例时，程序可能询问是否注册服务。拒绝后继续前台运行；重定向 stdin 的非交互进程不会提示安装。用 `--data-dir <dir>` 指定独立数据目录，前台监听可使用 `-b 127.0.0.1 -p 22222`。端口冲突会报错退出，不接管已有监听。

也可手工注册，由 SCM 以 `--service [name]` 启动。例如：

```powershell
New-Service -Name DropbearWin -DisplayName 'Dropbear for Windows' -BinaryPathName '"C:\Tools\DropbearWin\dropbear-win-x64.exe" --service DropbearWin --data-dir C:\ProgramData\DropbearWin' -StartupType Automatic
Start-Service DropbearWin
```

手工注册不迁移数据，请先初始化所选目录。排障时检查 SCM 状态及数据目录中的 `service.log`。

## 热升级与卸载

服务以 Supervisor + Worker 模式运行时：

```bat
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-status
"C:\Program Files\DropbearWin\dropbear-win-x64.exe" --hot-upgrade C:\Staging\dropbear-win-x64.exe
```

升级后新连接由新 Worker 处理，旧 Worker 继续处理已有连接。核对活动代数、PID、版本与 `synced_installed`，并用 SHA-256 确认安装文件已更新。旧版 Rust Supervisor 的安装维护结果由新 Worker 写入 `service.log`。

在本机管理员终端执行 `--uninstall` 停止并删除服务及安装文件，默认保留数据。明确希望删除账号、主机密钥和日志时才追加 `--purge-data`，它只清除允许列表中的文件，不递归清空数据目录。正在使用的文件可能需重启后才能删除。不要通过将被卸载的 SSH 服务执行此操作。

## 执行令牌与桌面会话

普通非 PTY 命令默认继承服务端令牌。`--default-user-session`、`DROPBEAR_DEFAULT_USER_SESSION` 或 `%ProgramData%\DropbearWin\exec_policy.conf` 可选择已登录用户令牌。SSH exec 前缀 `--system` 明确选择服务端令牌。对前台实例来说这是启动该实例的身份，不会提权成 LocalSystem。

启动桌面程序前用 `runas-user --list` 核实会话，再调用 `--desktop-launch --session <id> --expect-user <user> <exe> [args...]`。该命令不会创建新的登录会话或解锁桌面。客户端配置见 [原生 MCP](agent-mcp.md)。
