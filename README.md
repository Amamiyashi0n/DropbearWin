# DropbearWin (`next` — Pure Rust)

`DropbearWin` (`next` 分支) 是使用 **纯 Rust**（`russh` + `tokio` + `windows-sys`）完全重写的原生 Windows x64 SSH2 / SFTP v3 服务端，移除了旧版 C Dropbear 与 QuickJS-ng（`qjs`）依赖，同时保持对既有账号格式、Agent 自发现协议、`dropbear-exec-v1`（DBX1/DBX2）子系统、Windows SCM 服务、`runas-user`/`bg`/`--desktop-launch` 以及 `wsl-bridge`（Rust-mux）的兼容。

---

## 核心特性

- **100% 纯 Rust 异步服务端（无内置 `qjs`）**：
  - 基于 `russh` + `tokio` 实现 SSH2 服务端、密码认证、公钥认证、`exec`/`shell`、`direct-tcpip` 端口转发及原生 **SFTP v3**。
  - 默认**不内置 QuickJS-ng（`qjs`）**（`__dropbear_win_probe__` 上报 `"qjs": false`），以保持单文件轻量（~2.9 MB）与纯 Rust 构建栈；文件传输优先使用原生 SFTP v3，复杂参数/UTF-8 执行优先使用 `dropbear-exec-v1`（DBX2）或 `wsl-bridge`/`wsl-bash`。
- **向下兼容既有账号与密钥**：
  - 直接兼容既有 `account.conf`（也兼容旧 `account`）两行格式：用户名 + `pbkdf2-sha256$<iterations>$<salt_hex>$<digest_hex>`（默认 100,000 次迭代，带并发 `Semaphore` 限流）。
  - 支持 `authorized_keys`（OpenSSH 公钥格式）认证，自动加载或生成 `hostkey_ed25519_openssh`。
- **Windows 原生运维能力**：
  - **Windows SCM 服务**：内置 `--service [name]`、`--install-autostart`、`--uninstall`、`--service-name`。
  - **实时注册表 `PATH` 刷新**：每次命令执行动态合并 `HKLM` 与 `HKCU` 环境变量 `Path`。
  - **长命令自动暂存**：超过 7.5 KB 的 `cmd`/`powershell` 命令自动落盘至临时脚本执行，绕过 Windows `cmd.exe` 8 KB 命令行上限。
  - **静默用户切换与脱离启动**：内置 `runas-user`（`--list`、`--active`、`--session <id>`、`--admin`/`--elevated`、`--in-session`、`-p <pwd>`）、`bg`（`CREATE_BREAKAWAY_FROM_JOB`，断连不退出并返回 JSON `pid`）及本地 `--desktop-launch`。
  - **结构化执行子系统**：内置 `dropbear-exec-v1`（兼容 DBX1 与 Base64 编码的 DBX2，支持原始二进制 `stdin` 透传），与 `tools/dropbear_mcp.py` / `tools/windows_exec.py` 无缝配合。
- **内嵌 Agent 自发现与 Skill**：
  - 编译期直接通过 `include_str!` 内嵌 `SKILL.md`、`wsl-bridge` `SKILL.md` 与 `agent-mcp.json`，启动时自动原子释放到同目录（`publish_bundle()`）并生成 `bundle-manifest.json`。
  - SSH 登录横幅自动展示 `[DropbearWin Agent discovery]`，并提供 `__dropbear_win_probe__`、`__dropbear_win_guide__`、`__dropbear_win_skill__`、`__dropbear_win_manifest__`、`__dropbear_win_mcp__` 及只读查询命令 `uname`/`sysinfo`/`cpuinfo`/`meminfo`/`diskinfo`/`toolsinfo`。
- **配套 Rust-mux `wsl-bridge.exe`（WSL1 & WSL2）**：
  - `vendor/wsl-bridge` 随构建脚本一同编译产出 `dist/wsl-bridge.exe`（内嵌静态 `x86_64-unknown-linux-musl` Linux Broker，WSL 内零 Python/Perl 依赖）。
  - 检测到 `wsl-bridge.exe` 后，SSH 侧自动开放 `wsl-bridge <status|exec|bash|path|skill|mcp>` 与 `wsl-bash -c "<script>"` 绕过 `cmd.exe` 直通。

---

## 快速开始

### 1. 初始化账号与前台启动

```powershell
# 初始化或更新账号（默认写入数据目录的 account.conf）
.\dropbear-win-x64.exe --data-dir C:\ProgramData\DropbearWin --set-account <user> <password>

# 前台监听（默认 0.0.0.0:22）
.\dropbear-win-x64.exe -p 22222 -b 127.0.0.1 --data-dir C:\ProgramData\DropbearWin
```

### 2. 安装 / 卸载 Windows 服务

```powershell
# 以管理员权限安装并启动 DropbearWin 自动服务（默认端口 22）
.\dropbear-win-x64.exe --install-autostart

# 指定自定义端口或服务名
.\dropbear-win-x64.exe --service-name DropbearWin --port 22 --install-autostart

# 停止并卸载服务（保留 C:\ProgramData\DropbearWin 下的账号与主机密钥）
.\dropbear-win-x64.exe --uninstall
```

### 3. 连接与常用内置命令

```sh
# 基础命令执行与 SFTP v3 文件传输
ssh user@windows-host whoami
sftp user@windows-host

# Agent 自发现与内嵌 Skill 查询
ssh user@windows-host __dropbear_win_probe__
ssh user@windows-host __dropbear_win_guide__
ssh user@windows-host __dropbear_win_skill__
ssh user@windows-host __dropbear_win_manifest__

# 只读系统信息
ssh user@windows-host sysinfo
ssh user@windows-host toolsinfo

# 用户切换与后台脱离进程
ssh user@windows-host runas-user --list
ssh user@windows-host runas-user --active whoami
ssh user@windows-host bg --log C:\Windows\Temp\job.log cmd /c "echo ok"

# WSL1/WSL2 直通（需配套部署 wsl-bridge.exe）
ssh user@windows-host wsl-bridge status
ssh user@windows-host wsl-bridge skill
ssh user@windows-host wsl-bash -c "whoami && uname -r"
```

### 4. CLI 参数一览

| 参数 | 说明 |
| --- | --- |
| `-p, --port <port>` | 监听端口（默认 `22`） |
| `-b, --bind <addr>` | 绑定地址（默认 `0.0.0.0`） |
| `--data-dir <dir>` | 指定数据目录（优先级高于 `DROPBEAR_WIN_DATA_DIR` / 默认目录） |
| `--set-account <user> <pass>` | 生成/更新 PBKDF2-HMAC-SHA256 `account.conf` 并退出 |
| `--service [name]` | 以 Windows SCM 服务模式运行（默认 `DropbearWin`） |
| `--install-autostart` / `--uninstall` | 安装并启动 / 停止并删除 Windows 服务 |
| `--service-name <name>` | 指定 Windows 服务名 |
| `--desktop-launch [--session ID] [--expect-user USER] <prog> [args...]` | 在目标交互桌面会话中以用户令牌启动程序（拒绝 Session 0） |
| `--dropbear-win-probe\|guide\|skill\|manifest\|mcp` | 本地打印对应 Agent 自发现信息并退出 |

---

## 构建（Pure Rust 交叉编译）

`next` 分支不再依赖 Autoconf、Makefile、C Dropbear 或 QuickJS-ng，仅需 Rust 工具链与 `mingw-w64` 链接器。

### 构建依赖（Debian WSL / Linux 容器）

```bash
sudo apt-get update && sudo apt-get install -y python3 file gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64
rustup target add x86_64-pc-windows-gnu x86_64-unknown-linux-musl
```

### 一键交叉编译

```bash
./scripts/build-cross.sh --architecture x64
```

脚本按 3 步完成构建并输出到 `dist/`：
1. `rustc --target x86_64-unknown-linux-musl` 编译静态 Linux Broker（`vendor/wsl-bridge/src/broker-linux.bin`）。
2. `cargo build --release --target x86_64-pc-windows-gnu` 编译配套 `dist/wsl-bridge.exe`。
3. `cargo build --release --target x86_64-pc-windows-gnu` 编译 `dist/dropbear-win-x64.exe`，校验 PE 导入表并生成 `dist/build-manifest.json`（`buildPipeline: "rust-cross-mingw"`）。

Windows 侧也可通过 `scripts/build-via-wsl.ps1` 委托 WSL 执行构建；推送 `v*` Tag 会触发 `.github/workflows/release.yml` 在 `debian:trixie` 容器中自动构建并发布 GitHub Release。

---

## 仓库结构与许可

| 路径 | 说明 |
| --- | --- |
| `Cargo.toml` / `Cargo.lock` | 纯 Rust 工程配置与锁文件 |
| `src/main.rs` | CLI 参数解析与运行入口 |
| `src/server.rs` | 基于 `russh` 的 SSH2 服务端与子系统分发 |
| `src/account.rs` | PBKDF2-HMAC-SHA256 `account.conf`、`authorized_keys` 与 Ed25519 主机密钥 |
| `src/sftp.rs` | 原生异步 SFTP v3 子系统（默认传输目录优先级：已登录用户 `AppData\Local\Temp` → 内置管理员（RID `-500`）`AppData\Local\Temp` → `<exe_dir>\temp`（重启自动清空不保留）） |
| `src/scp.rs` | 原生 Legacy SCP（`scp -t`/`-f`/`-r`）文件与递归目录传输（相对路径默认落盘至三级临时目录（已登录用户 → 内置管理员 → `<exe_dir>\temp`）） |
| `src/dbx.rs` | `dropbear-exec-v1`（DBX1/DBX2）结构化执行子系统 |
| `src/exec.rs` | 命令执行、>7.5 KB 暂存、`runas-user`/`bg`/`wsl-bridge` 直通 |
| `src/win_runas.rs` | `runas-user` / `bg` / `--desktop-launch` Windows 令牌与会话引擎 |
| `src/service.rs` | Windows SCM 服务生命周期与安装/卸载 |
| `src/agent.rs` / `src/agent-mcp.json` | 内嵌 Skill、发现横幅与 `__dropbear_win_*` 接口 |
| `src/sysinfo.rs` | 注册表实时 `PATH` 刷新、工具发现与系统信息查询 |
| `src/wsl.rs` / `build.rs` | 编译期内嵌 `wsl-bridge.exe` 与 `WslSupervisor` 自动探测/监管器（WTS-Session0 / MSV1_0 S4U） |
| `vendor/wsl-bridge/` | 配套零依赖 Rust-mux WSL1/WSL2 桥接器与静态 musl Linux Broker |
| `scripts/` | `build-cross.sh` 与 `build-via-wsl.ps1` |
| `tools/`、`skills/` | `dropbear_mcp.py`、`windows_exec.py`、桌面会话脚本与 Agent Skill |
| `tests/`、`docs/` | 回归测试与说明文档 |

许可与版权见 [LICENSE](LICENSE)；目标仓库初始化时的 [MPL 2.0 许可文本](LICENSES/MPL-2.0.txt) 单独保留。
