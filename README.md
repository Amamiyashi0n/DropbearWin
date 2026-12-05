# DropbearWin

`DropbearWin` 是使用 **Rust**（`russh` + `tokio` + `windows-sys`）构建的原生 Windows x64 单二进制 SSH2 / SFTP v3 / SCP 服务端，内置 QuickJS-NG（`qjs`）、原生 Rust stdio MCP（`--mcp` / `__dropbear_win_mcp_serve__`）、单二进制内嵌 Skill（零磁盘拆包）、三级用户 Temp 默认目录、长指令智能解包以及零依赖 Rust-mux `wsl-bridge`（WSL1/WSL2）。（原 C 版代码已归档在 `legacy` 分支。）

---

## 内置 qjs 运行时

`qjs -e` / `-p`、脚本文件和 stdin 都在同一套宿主绑定上运行。没有脚本时，终端打开行式 REPL，管道按脚本读取到 EOF。传 `-i` 可在主入口之后进入 REPL，`-I FILE` 按指定次序预加载，`--std` 挂载 `std`、`os`、`bjson`。默认堆上限 256 MiB，`--memory-limit` / `--stack-size` 接受字节数或 K/M/G 后缀。

- `.mjs` 默认按 ESM 执行，`-m` / `--script` 可显式选择模式。ESM 支持顶层 `await` 和动态 `import()`。`require()` 支持相对路径、JSON、`node_modules` 和循环 CommonJS 引用。
- 内置 `path` 同时提供 `posix` / `win32`。可导入 `qjs:std`、`qjs:os`、`qjs:bjson`，以及 `fs`、`path`、`proc`、`child_process`、`net`、`http` / `https`、`crypto`、`url`、`util`、`events`。
- 二进制文件直接以字节视图传递。大文件用 `fs.open/read/write/seek/close` 分块处理，另有 `fstat/fsync`、`stat/lstat`、`realpath`、`walk/glob`。`env.chdir/set/unset` 仅更改本运行时，后续 I/O 和子进程使用更新后的目录或环境。
- 定时器和 Promise 在独立脚本中也会推进。全局提供 UTF-8 `TextEncoder/TextDecoder`、`URL/URLSearchParams`、基于 WinHTTP 的异步 `fetch`、`Headers/Response` 及 SHA-256、HMAC、随机数和 UUID。
- SSH 子系统 `dropbear-qjs-v1` 的 `QJS1` JSON 头可传 `module`、`script`、`std`、`include`（数组）、`interactive`、`memory-limit` 和 `stack-size`。非 PTY 命令也可直接使用相同的 qjs 命令行参数。


## 核心特性

- **单二进制 Rust 异步服务端（内置 `qjs` + 内置 MCP + 零拆包 Skill）**：
  - 基于 `russh` + `tokio` 实现 SSH2 服务端、密码认证、公钥认证、`exec`/`shell`、`direct-tcpip` 端口转发及原生 **SFTP v3**。
  - 内置 **QuickJS-NG（`qjs`）**（`"qjs": true`，支持 `-e`/`-p`/`<file>`/`-` stdin 零落盘及 `fs`/`env`/`hash` 宿主 API）与原生 **stdio MCP 服务端**（`--mcp` / `__dropbear_win_mcp_serve__`），所有 Skill 与 MCP 均内嵌于单 exe 中，不在磁盘拆包释放冗余文件。
- **SSH 账号与密钥**：
  - 使用 `account.conf` 两行格式：用户名 + `pbkdf2-sha256$<iterations>$<salt_hex>$<digest_hex>`（默认 100,000 次迭代，带并发 `Semaphore` 限流）。
  - 支持 `authorized_keys`（OpenSSH 公钥格式）认证，自动加载或生成 `hostkey_ed25519_openssh`。
- **Windows 原生运维能力**：
  - **Windows SCM 服务**：内置 `--service [name]`、`--install-autostart`、`--uninstall`、`--service-name`。
  - **实时注册表 `PATH` 刷新**：每次命令执行动态合并 `HKLM` 与 `HKCU` 环境变量 `Path`。
  - **长命令自动暂存**：超过 7.5 KB 的 `cmd`/`powershell` 命令自动落盘至临时脚本执行，绕过 Windows `cmd.exe` 8 KB 命令行上限。
  - **静默用户切换与脱离启动**：内置 `runas-user`（`--list`、`--active`、`--session <id>`、`--admin`/`--elevated`、`--in-session`、`-p <pwd>`）、`bg`（`CREATE_BREAKAWAY_FROM_JOB`，断连不退出并返回 JSON `pid`）及本地 `--desktop-launch`。
  - **结构化执行子系统**：内置 `dropbear-exec-v1`（支持 DBX1 与 Base64 编码的 DBX2，传递精确 argv、工作目录、环境和原始二进制 `stdin`）。
- **内嵌 Agent 自发现与 Skill**：
  - 编译期内嵌 Skill 与 MCP 描述。发现端点直接返回内容及 SHA-256，不释放到磁盘。MCP 客户端连接方式见 [原生 MCP](docs/agent-mcp.md)。
  - SSH 登录横幅列出运行版本、可用工具和发现命令，并提供 `__dropbear_win_probe__`、`__dropbear_win_guide__`、`__dropbear_win_skill__`、`__dropbear_win_manifest__`、`__dropbear_win_mcp__` 及只读查询命令 `uname`/`sysinfo`/`cpuinfo`/`meminfo`/`diskinfo`/`toolsinfo`。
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

构建仅需 Rust 工具链（`x86_64-pc-windows-gnu` 与 `x86_64-unknown-linux-musl`）及 `mingw-w64` 交叉编译工具链，不再依赖 Autoconf / Makefile / 旧版 C Dropbear。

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

## 原生回环回归

Windows 端准备 Python 和 `paramiko` 后运行：

```powershell
C:\Python314\python.exe tests\e2e_native.py dist\dropbear-win-x64.exe
```

测试只启动临时数据目录下的回环实例，不使用在用的 22 端口，也不执行桌面操作。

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
| `skills/` | Agent Skill 与原生 MCP 参考 |
| `tests/`、`docs/` | 回归测试与说明文档 |

许可与版权见 [LICENSE](LICENSE)；目标仓库初始化时的 [MPL 2.0 许可文本](LICENSES/MPL-2.0.txt) 单独保留。
