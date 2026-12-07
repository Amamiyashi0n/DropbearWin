# DropbearWin 阶段交接与进度台账（更新：2026-12-06）

> 当前状态：**M2–M17 已全部完成、双机在线生效并同步推送 `origin/main`**（现网版本 `DropbearWin-2026.99.6`，仓库与 WSL 编译缓存已统一收敛至唯一 `~/.cache/dropbear-win/target` 并释放约 `8.0 GB` 重复缓存/膨胀垃圾，详情见第十一至十八节）。

## 一、已完成并在线上生效的内容（Completed & Live）

### 1. `v2026.96.0`（已提交并推送 `origin/main`，Commit `7e6b5cb`）
- **纯 Rust 1:1 `cua` + `cua_repl` 引擎**：
  - `--cua-mcp [--session <id>]` 与 `__dropbear_win_cua_mcp_serve__` 完整对齐官方 4 工具（`js`、`js_reset`、`js_add_node_module_dir`、`turn_ended`）。
  - 内置持久化 QuickJS REPL（词法感知顶层 `let/const/var` 提升、`if/else` 与正则安全重写、`setTimeout/__pumpTimers`、`require()`）。
  - 18 层双语 UIAutomation 无障碍树、`RichEdit` 文本回退、KnownFolder GUID 与 `shell:AppsFolder\` UWP 启动。
- **像素级 1:1 CUA 视觉叠加层（`src/cua_overlay.rs`）**：
  - OKLab + WCAG 调色板（`#339CFF`、`#0073D2`、`#AFDEFF`）、`126x126` 8 段三次贝塞尔凹尾箭头 + `sigma=16` 高斯雾化光标、顶部 `y=56px` 流光胶囊（`"Codex is using your computer · Esc to cancel"`）与四边 `96px` 呼吸渐变。
  - 通过 **50 / 50** 单元测试，并在 `192.168.30.110` `Session 2`（`zcode`）跑通 **18 / 18** 实机 E2E（耗时 `9.10s`）。

### 2. `v2026.96.1`（已通过 54/54 单测并完成双机零停机热升级，工作区源码已合入）
- **历史双机运行进程状态（M2 前）**：
  - `192.168.30.144`：Active Worker `DropbearWin-2026.96.1`（`generation: 24`，`pid: 32764`）
  - `192.168.30.110`：Active Worker `DropbearWin-2026.96.1`（`generation: 15`，`pid: 9152`，二进制 SHA-256 `A176360E1ED3AB753F35A268BB0C16384637DBA55EDC079B2D0CF90AAFB04FE9`）
- **已落地的截图体积收敛与叠加层合成能力**：
  1. **零外部依赖纯 Rust Baseline JPEG 编码器（`src/screenshot.rs`）**：实现 JFIF 1.01 `SOF0` 4:4:4 YCbCr 编码器 `encode_rgb_jpeg`，支持 `--format <png|jpeg>`（及 `.jpg/.jpeg` 后缀自动推断）与 `--quality <1-1-100>`（默认 `75`），实测 PSNR `38.17 dB`，缩放图体积由 `146 KB` PNG 降至 `~31 KB` JPEG。
  2. **双路径 `--include-overlay` 实时视觉叠加层合成（`src/cua_overlay.rs` + `src/screenshot.rs`）**：
     - 查明无头/最小化 RDP 会话（如 `110` `Session 2`）截图自动回退至 `composited_windows`（`PrintWindow`），无法直接抓到 `UpdateLayeredWindow` 分层透明窗口；
     - 在叠加层守护进程（UDP `127.0.0.1:49720+sid`）新增 `"snapshot"` 状态查询，并实现 `composite_live_overlay_onto_bgra` 软件预乘 Alpha 合成（1:1 复现四边 `96px` 渐变、顶部流光胶囊与贝塞尔雾化光标）。
  3. **原生 MCP `image` 内容块去膨胀（`src/mcp.rs` / `src/cua.rs` / `src/qjs.rs`）**：
     - `dropbear_session_screenshot` 新增 `format`、`quality`、`include_overlay`、`return_image`、`raw_base64_in_text`；开启 `return_image: true` 时直接返回原生 MCP `[text(meta), image(data, mimeType)]`，剔除文本块内的冗余 Base64（已在 `110` 实测确认 `mcpBlocks=2`、`mcpTextBytes=411`）。

## 二、`v2026.97.0` 五项改进实现

对照新增规范 `.agent/AGENT-FEEDBACK-2026-12-05.md`（原文件保持未改动），以下实现已编译并部署，实机指标见第三节。

1. **【改进项 1 — Tier 1 `qjs` 核心补强与三级执行栈】**（`src/qjs.rs`、`src/win_runas.rs`、`src/agent.rs`、`src/agent-mcp.json`、`src/mcp.rs`、`skills/dropbear-win/SKILL.md`、`docs/agent-mcp.md`）：
   - `globalThis.fs` 已补齐零开销同义别名与原子写：`readFile`、`writeFile`（自动兼容 `string` 与 `Uint8Array/ArrayBuffer`）、`writeAtomic`（Windows 下优先调用 `kernel32!ReplaceFileW` 保留目标 NTFS DACL，替换失败显式报错）、`appendFile`、`readdir`、`remove`、`unlink`。
   - 新增 `globalThis.proc`（`proc.exec(file, args?, opts?)`、`proc.spawn(file, args?, opts?)`、`proc.sessions()`，并支持 `require('proc')`），底层直连 `src/win_runas.rs` 的 `run_native_proc`（`WTSQueryUserToken` + `CreateEnvironmentBlock` 环境合并 + `CreateProcessAsUserW` 精确 `argv` 构造，支持 `cwd/env/stdin/user/session/active/elevated/bg/timeoutMs/stdoutPath/stderrPath`，全程零 `cmd.exe`）。
   - `__dropbear_win_guide__` 首屏、`--mcp` 工具描述与 `SKILL.md` 已统一确立并标注：`[TIER 1 — PRIMARY] dropbear_qjs` > `[TIER 2 — SECONDARY] dropbear_wsl` > `[TIER 3 — FALLBACK ONLY] dropbear_exec`。
2. **【改进项 2 — P0 `.codex/config.toml` `notify` 指数级套娃清理】**（`src/service.rs`、`src/hot_upgrade.rs`、`src/main.rs`）：
   - 已实测查明 `C:\Users\Amamiya\.codex\config.toml`（`80,341 B`）第 23 行包含 **12 层** `cua-amiya-helper.exe --previous-notify` 嵌套，且剥离后最内层为 `[]`。
   - 已在 `src/service.rs` 实现 TOML 数组解析与递归幂等剥离函数 `sanitize_codex_config_toml_str`（若最内层含真实用户钩子则保留还原，若为空则干净移除污染行）及就地截断写回 `sanitize_codex_config_file`（保持用户文件属主与 ACL 不变），已挂载至 `--install-autostart`、`--hot-upgrade`、Supervisor 启动自检及独立命令 `--cleanup-codex-config`。
3. **【改进项 3 — P1 `runas-user` / `bg` 子进程可达性】**（`src/main.rs`、`src/win_runas.rs`、`src/service.rs`、`src/hot_upgrade.rs`、`src/sysinfo.rs`）：
   - `src/main.rs` 已新增 `invoked_shim_stem()`（按 `argv[0]` 识别 `runas-user`/`bg`/`qjs`/`cua`/`cua-repl`/`screenshot`）及 `--runas-user`、`--bg` 主 CLI 参数（Windows 下提取原始 `GetCommandLineW()` 尾部以无损保留复杂引号）。
   - `ensure_cli_shims_in_dir` 在 `C:\Program Files\DropbearWin` 自动生成零磁盘开销 NTFS 硬链接 `runas-user.exe`、`bg.exe`、`qjs.exe` 及配套 `.cmd`，且 `sysinfo::live_path()` 已确保安装目录始终位于会话 `PATH` 首位，使 `CreateProcess("runas-user", ...)` 原生可达。
4. **【改进项 4 — P1 非 PTY `exec` 前导 `cd` 与内建重定向尾缀兼容】**（`src/exec.rs`、`src/qjs_io.rs`、`src/mcp.rs`）：
   - 已实现 `extract_leading_cd_and_system` + `normalize_win_cwd_string`，自动识别前导 `cd [--|/d] '<path>' && <rest>`（兼容 `C:\...`、`\\?\C:\...`、`C:/...`、`/mnt/c/...`）并转为原生 `current_dir`。
   - 已实现 `strip_trailing_builtin_redirs` + `apply_builtin_redirs`，在 `cua`、`screenshot`、`runas-user`、`bg` 等虚拟内建命令分发前自动剥离并兑现 `2>&1`、`1>&2`、`2>nul`、`2>/dev/null`、`>nul`、`&>nul`。
5. **【改进项 5 — P2 可选桌面用户默认令牌策略与 `--system`】**（`src/exec.rs`、`src/win_runas.rs`、`src/main.rs`）：
   - 新增 `default_token_policy()`（默认 `"system"` 保持向后兼容；支持 `--default-user-session <mode>`、环境变量 `DROPBEAR_DEFAULT_USER_SESSION` 或 `ProgramData\DropbearWin\exec_policy.conf` 设为 `match-ssh-user` / `auto` / `active` / `<username>`），并支持前导 `--system <cmd>`（或 `runas-system <cmd>`）显式强制使用 `LocalSystem`。

## 三、M2 双机热升级与 SSH 验收（2026-12-06，M2 快照）

最终构建为 `DropbearWin-2026.97.0`，WSL 宿主机单测 **60/60**，Windows x64 交叉构建 **零告警**。本地产物、两台机器的安装 EXE 和 Active Worker staged EXE 的 SHA-256 均为 `440E49E230DD8F9EE602F9897B09F8F4701BF35F0DA6893714D906332507CC67`（`7,739,392 B`）。产物记录见 `dist/build-manifest.json`。

| 主机 | 常驻 Supervisor | 最终 Active Worker | EXE 与三个硬链接的共同 NTFS File ID |
| --- | --- | --- | --- |
| `192.168.30.144` | `2026.94.4`，PID `26924` | g`28`，PID `33644` | `0x000000000000000000160000000d9eb0` |
| `192.168.30.110` | `2026.94.8`，PID `21128` | g`17`，PID `7596` | `0x00000000000000000126000000026c0f` |

两机最终升级均返回 `synced_installed: true`。升级前建立的同一 SSH ControlMaster 在切换前后 PID 未变，命令均返回 `8544`，新连接报告 v2026.97.0。两个最终 Worker 的 `service.log` 安装维护记录均为 `ok: true`，无 shim 错误。

- **qjs**：两机用 SSH stdin 执行，`fs.readFile` 读回 `fs.writeAtomic` 原子替换的 12 B UTF-8 内容。`proc.exec` 将 21 B 原样写入指定 `stdoutPath`，指向不存在目录时报错。临时测试目录已在用例退出时删除。
- **Codex 配置**：144 的 g27（PID `44504`）自动剥离 12 层，`80,341 B → 4,977 B`。最终 g28 下 Python `tomllib` 解析通过，不再含历史 helper 或 `notify`，独立 `--cleanup-codex-config` 返回 `{"cleaned":[],"ok":true}`。配置文件 File ID `0x000000000000000000190000000241a7` 前后相同。实测升级前属主已是 `BUILTIN\Administrators`，升级后保持不变，并非预期中的 `Amamiya`，未更改权属。
- **CLI shims**：两机 `runas-user.exe`、`bg.exe`、`qjs.exe` 与安装 EXE 为同一 NTFS File ID，六个 `.cmd` 包装均指向正式安装文件。新进程直接 `CreateProcess` 调用 `runas-user --list` 退出码为 0。
- **非 PTY exec**：双机实际 SSH 上 `cd -- '<dir>' && runas-user --list 2>&1` 正常，`uname >nul` stdout 为 0 B。144 另启动子进程读回工作目录 `C:\Users\Amamiya\Dev-ws\repos\DropbearWin`。144 走 `127.0.0.1`，110 经 SSH direct-tcpip 在远端走真实 `127.0.0.1:22` 并重新认证，新连接均报告 v2026.97.0。
- **令牌策略**：未修改生产策略。两机探针显示默认 `system`，`--system whoami` 返回 `nt authority\system`。`proc.exec` 选用 WTS Session 后分别得到 `desktop-2g8k68q\amamiya` 和 `win10-nv4070\zcode`。未改变在线 Worker 默认策略来测试可选模式。

验收中修复了两个与本轮直接相关的问题。旧版 144 Supervisor 的固定 `.exe.prev` 目标冲突导致首次只切换 Worker（g25），将已有备份原样移到唯一名称后，安装同步成功。第一次协调维护还发现配置候选路径中的双反斜杠触发别名误判，统一按路径组件拼接后，g27 成功自动清理。为遵守 110 的 Session 2 边界，`--cua-mcp --session 2` 的 `turn_ended` 已限定到 Session 2，不再广播到其它 WTS 会话。

### 110 Session 2 CUA（仅 `zcode`）

已确认 WTS Session 2 属于 `zcode`，基线实测 `mspaint.exe = 0`、`CodexComputerUse* = 0`。临时启动 Paint（PID `7356`，HWND `27657604`），MCP 成功返回 1938×1048 的画布截图与 `screenshotId=win-27657604`。用同一 App 绑定重新观测后，拖拽通过截图 ID 校验，但系统返回 `SendInput(mouse) failed`。同会话只读 Win32 查询显示线程和输入桌面均为 `Default`，`GetForegroundWindow=0`。画布前后观测未见画笔痕迹，本项未通过，待恢复可交互的 Session 2 前台后新开临时窗口补验，不以窗口消息或替代输入冒充真实拖拽。（已于第七节 M6 在 Session 2 恢复交互式前台桌面后完成真实 `SendInput(mouse)` 拖拽补验闭环。）

独立验证了 `--session-screenshot --session 2 --max-width 1280 --format jpeg --quality 70 --include-overlay`。产物 `dist/m2-s2-overlay.jpg` 为 JFIF 1.01 Baseline JPEG，`1280×720`（原始 `1920×1080`），`61,716 B`，SHA-256 `B3E783737253792B0BF3687608DB450E4ED28351656EACB354AECBFB3BA7D980`。模式为 `composited_windows`，肉眼确认状态条、边缘光晕和光标叠加可见，画布为空白。

已针对 PID `7356`／HWND `27657604` 正常关闭本轮临时 Paint，再调用目标为 Session 2 的 `turn_ended`，返回 `ok`。随后由 Session 2 的 Win32 `EnumWindows` 按窗口类名前缀独立枚举，并查询进程，结果 `mspaint.exe = 0`、`CodexComputerUse* = 0`。

本轮仅在 110 Session 2 验收 GUI，144 未执行 GUI/CUA。未提交或推送 Git。

## 四、M3 清理旧入口与原生回环回归（2026-12-06）

从工作树移除了 8 个外置桥接文件、17 个历史测试脚本及 5 份过时文档。README、服务说明和 MCP 参考现以单 EXE 的内置 stdio 入口及内嵌 Skill 为准。移除旧 keepalive 开关、旧账号文件名回退和旧安装数据目录回退。已实测拒绝旧 keepalive、地址与端口混写及旧本地结构化执行入口。安装迁移仍处理原生 `account.conf`、OpenSSH 主机密钥及授权密钥，历史数据名只留在显式 `--uninstall --purge-data` 的删除名单中。Rust Supervisor 握手、SFTP v3 / SCP 及 SSH DBX1/DBX2 保留。未改动 Cargo 依赖或锁文件。

- **构建**：`bash scripts/build-cross.sh --architecture x64 --jobs 6 --test --no-wsl-bridge` 成功，宿主机单测 **60/60**，交叉编译零告警。
- **Windows 原生 E2E**：`C:\Python314\python.exe tests\e2e_native.py dist\dropbear-win-x64.exe` **9/9 通过**（Python 3.14.7，Paramiko 5.1.0）。最终使用临时 `--data-dir` 和 `127.0.0.1:62219`，结束时已回收进程和目录。覆盖 SSH2 正确/错误密码及短命令、qjs 文件/进程/写入错误、前导目录和两种重定向顺序、`match-ssh-user` 无匹配时的错误及 `--system`、SFTP v3、DBX1、DBX2、通用和专用 MCP。专用 MCP 只执行协议与纯 JS，不发送桌面或叠加层动作。
- **最终产物**：`dist/dropbear-win-x64.exe`（`7,736,320 B`），SHA-256 `F3260B11BE24E9184C537158C13298AAC01D94A475606C8309805880409DA6C3`，与构建清单、双机安装 EXE、双机 Active Worker staged EXE 均一致。

| 主机 | 保持运行的 Supervisor | M3 Active Worker |
| --- | --- | --- |
| `192.168.30.144` | `2026.94.4`，PID `26924` | `2026.97.0` g`29`，PID `36416` |
| `192.168.30.110` | `2026.94.8`，PID `21128` | `2026.97.0` g`18`，PID `23404` |

两机 `synced_installed: true`，新 Worker 安装维护均记录 `ok: true`。同一 SSH ControlMaster 在切换前后仍由旧 Worker 服务，并返回 `2123`；新连接命中新 Worker。144 的固定旧备份先原样保留到唯一名称，再由原 Rust Supervisor 发布安装文件。两机 SCM `ImagePath` 仍为 `"C:\Program Files\DropbearWin\dropbear-win-x64.exe" "--service" "DropbearWin"`，未改动 22 端口运行服务配置。两机均未执行 GUI/CUA 动作，M2 待补的 110 鼠标拖拽未在本轮重验。未提交或推送。

## 五、M4 内置 `qjs` 运行时全量缺口闭环与双机同步（2026-12-06）

- **统一宿主状态与零新增外部依赖**：新增 `src/qjs_host.rs`、`src/qjs_modules.rs`、`src/qjs_path.js`、`src/qjs_runtime.js`、`src/qjs_web.js`，消除独立 `qjs` 与持久 `cua_repl` 双份绑定漂移；仅启用 `rquickjs = { version = "0.15", features = ["loader"] }` 纯内部特性，`Cargo.lock` 零变动；默认堆上限提升至 `256 MiB`，CLI、SSH 管道与 `QJS1` 对称支持 `-m|--module`、`--script`、`--std`、`-I|--include`、`-i|--interactive`、`--memory-limit`、`--stack-size`。
- **模块系统与上游标准库兼容层**：实现完整 `path` 模块（`win32`/`posix`），修复 `require('path')` 断链并补齐 `child_process`/`os`/`crypto`/`url`/`util`/`events`、相对路径、`package.json`、`.json` 及循环引用缓存；接入 `rquickjs` ESM `Resolver`/`Loader`（支持 `.mjs`、顶层 `await`、`import.meta.url` 及顶层拒绝非零退出码）；基于原生 `JS_ParseJSON2(JS_PARSE_JSON_EXT)` 与 `JS_WriteObject`/`JS_ReadObject` 落地 `qjs:std`、`qjs:os`、`qjs:bjson`（含流式 `std.popen`）。
- **事件循环、流式大文件 I/O、可变环境与 Web 原语**：打通独立 `qjs` 下 `__pumpTimers()` 与基于 `Condvar` 的真并发 `WinHTTP` `fetch` 协同等待队列及同步 `sleep(ms)`；二进制文件接口去 Base64 化并新增 `fs.open/read/write/seek/fstat/fsync/close` 流式描述符（兼容既有 `fs.read(path)`/`fs.write(path, data)`）、扩展 `stat/lstat/realpath/symlink/readlink/chmod/walk/glob`；补齐可变 `env.set/unset/chdir`（含向 `win_runas` 子进程传递覆盖与 `unset` 墓碑）、`proc.pid/kill`，以及 `TextEncoder`/`TextDecoder`、`URL`/`URLSearchParams`、`Headers`/`Response`/`fetch`、`crypto`。
- **验证与双机部署**：WSL 宿主机单测 **63/63 通过**，x64 交叉构建零告警，`tests/e2e_native.py` **9/9 通过**，独立对抗探针验证 `--memory-limit 32M` 下流式读写 `48 MiB` 二进制成功、3 路 `120 ms` 并发 `fetch` 合计 `144 ms` 完成。最终产物 `dist/dropbear-win-x64.exe`（`7,971,328 B`），SHA-256 `C992A0D0C68EF64DE87C30D37B2F5644692420748F03BBE05A80109481E1709C`，与 `192.168.30.144`（Worker `g30` PID `38940`）和 `192.168.30.110`（Worker `g19` PID `22992`）的安装 EXE、Active Worker staged EXE 及硬链接 shims 六方一致。

## 六、M5 `dropbear-win` 全套 Skill、内嵌指南与 `dropbear_qjs` MCP 对称收口（2026-12-06）

- **Skill 全套文件与文档对齐**：更新 `skills/dropbear-win/SKILL.md`（含顶部 frontmatter `description`、`proc.pid/kill` 及 MCP 参数）、`skills/dropbear-win/references/mcp.md`、`skills/dropbear-win/agents/openai.yaml` 及 `docs/agent-mcp.md`。
- **内嵌二进制指南与 MCP 工具对称**：`src/mcp.rs` 中 `dropbear_qjs` Schema 与分发逻辑对称支持 `module`、`script`、`std`、`include`、`env`、`memory_limit`、`stack_size`（非法 `env` 执行前报错）；`src/agent.rs` 的 `guide_markdown`（`1,525 B < 2,200 B`）与内嵌 `EMBEDDED_SKILL_MD` 同步重编。宿主机单测 **64/64 通过**，Windows 原生 E2E **9/9 通过**。
- **双机热升级与 6 处落盘 Skill 同步**：二进制（SHA-256 `F774A088F51666E82D3C1910DCF85F498BCF424826D8A2BA54912274CC42829B`）已零停机升级至 `192.168.30.144`（Worker `g31` PID `29984`）与 `192.168.30.110`（Worker `g20` PID `22924`）；三份 Skill 文件已通过 `writeAtomic` 同步至 144（`Amamiya` 的 `.codex/.claude`）和 110（`amamiya` 与 `zcode` 的 `.codex/.claude`）共 6 处目录，并与双机在线 `__dropbear_win_skill__` SHA-256（`1B413E897755C2624A990456B20BAC71F69CA4E17E7910BC1DDD8A55D644317B`）逐字节一致。

## 七、M6 `192.168.30.110` `Session 2` 真实鼠标拖拽补验与实时叠加层闭环（2026-12-06）

- **严格主机与会话隔离**：全程未在 `192.168.30.144` 执行任何 GUI/CUA 操作；所有操作严格限定于 `192.168.30.110` 的 WTS `Session 2`（`WIN10-NV4070\zcode`）。预检确认 `Session 2` 已处于交互式 `Active` 前台输入桌面（`chrome.exe` `hwnd=9111810` `focused=true`），基线 12 个用户窗口原样不动，`mspaint.exe = 0`、`CodexComputerUse* = 0`。
- **真实 `SendInput(mouse)` 连续拖拽绘制（`DropbearWin-2026.97.0 --cua-mcp --session 2`）**：
  - 通过 KnownFolder GUID `{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\mspaint.exe` 启动临时画图窗口（`windowId = 330370`，标题 `"无标题 - 画图"`）。
  - 拖拽前画布观测：`screenshotId = "win-330370"`，PNG `58,861 B`，SHA-256 `0FE980AE21EE5829E3FC5E6D5F9977FBD924CFCDC5C8CCF5463ED3E1B3203EA1`。
  - 携带 `{ screenshotId: "win-330370" }` 连续执行 4 次真实 `SendInput(mouse)` 拖拽（`isError: false`，零报错）：
    1. 画笔交叉对角线（`X`）：`app.drag([240, 320], [520, 600])` 与 `app.drag([520, 320], [240, 600])`；
    2. 点击 UIA 无障碍树索引 `61`（`五角星`）并拖拽 `app.drag([600, 300], [950, 630])`；
    3. 点击 UIA 无障碍树索引 `53`（`菱形`）并拖拽 `app.drag([1020, 300], [1370, 630])`。
  - 拖拽后画布观测：PNG `67,145 B`（净增 `+8,284 B`），SHA-256 `2140539443603CFDF3607FA7AC4E257C28126798B2C3E1C01196F923168FF131`（`canvasChanged = true`）。
- **带实时叠加层紧凑 JPEG 抓取与视觉核验**：
  - 执行 `--session-screenshot --session 2 --max-width 1280 --format jpeg --quality 62 --include-overlay`，命中交互桌面原生 `BitBlt` 路径（`mode: "virtual_desktop"`），直接捕获硬件合成的 `UpdateLayeredWindow` 分层透明叠加层。
  - 产物规格：JFIF Baseline JPEG，`1280×720`（原始 `1920×1080`），`67,223 B`，SHA-256 `E0E5629941321993CABCEA397277F328C78276189E9FD478255B04BB0255D100`。
  - 肉眼核验确认：画布左侧交叉斜线 `X`、中部五角星、右侧菱形（含 `351 × 331` 选区虚线框）清晰完整；屏幕四边 `96px` `#339CFF` 呼吸渐变、顶部 `y=56px` `#0073D2` 胶囊状态条（`"Codex is using your computer · Esc to cancel"`）及停驻在菱形右下拖拽控制点处的贝塞尔凹尾箭头 + 高斯雾化光晕光标全部准确同框。
- **清理与无残留独立复核**：
  - 实测记录：画布脏状态下发送 `Alt+F4` 会弹出独立保存确认模态框，继续向主窗口发送裸 `"n"` 不会触发模态框“不保存”（纯 UI 关闭需发送 `Alt+n` 或点击模态框 `不保存` 按钮，故本次 `gracefulClosed = false`，由限定 `SessionId -eq 2` 的受控回退回收该临时 `mspaint` 进程）；随后调用 `--session 2` 的 `turn_ended` 返回 `"ok"`，并删除临时截图文件。
  - 经 `Session 2` 内独立 `Get-Process` 与 Win32 `EnumWindows` 复核确认：`mspaint_s2 = 0`、`CodexComputerUse* = 0`，用户全部原有工作窗口（`chrome.exe`、`explorer.exe`、`lceda-pro.exe`、`Adobe*`、`WindowsTerminal.exe` 等）完好无损。

## 八、M7 视觉叠加层顶部状态条文案调整为 `"Cua is using your computer · Esc to cancel"`（`v2026.97.1`，2026-12-06）

- **双渲染路径与文档统一收敛**：
  - 在 `src/cua_overlay.rs` 新增公开常量 `DEFAULT_USING_TEXT = "Cua is using your computer"` 与 `DEFAULT_CANCEL_TEXT = "Esc to cancel"`（保留内部 Win32 窗口类名前缀 `OVERLAY_CLASS_PREFIX = "CodexComputerUse"` 不变以兼容既有零残留枚举契约），统一覆盖实时 `UpdateLayeredWindow` 守护循环（`run_overlay_daemon_loop`）与最小化/无头会话 UDP `"snapshot"` 软件预乘 Alpha 合成路径（`composite_live_overlay_onto_bgra`），并补齐单测断言。
  - 同步更新 `Cargo.toml`（`2026.97.1`）、`skills/dropbear-win/SKILL.md`（编译期内嵌 `EMBEDDED_SKILL_MD`）、`AGENTS.md`、`CLAUDE.md` 与 `.agent/CUA-PARITY.md`。
- **构建、单测与双机零停机热升级**：
  - 宿主机单测 **64/64 通过**，Windows x64 Release 交叉编译零告警，`tests/e2e_native.py` **9/9 通过**。
  - 全量四阶段多架构产物（`dist/build-manifest.json`）：`dist/dropbear-win-x64.exe`（`7,992,320 B`，内嵌重编后的 `wsl-bridge.exe`，SHA-256 `115BCD4A2FF49F44A55D78CF7E3E605F68876FF889D3BDD868406913444DAA64`）、`dist/dropbear-win-x86.exe`（`7,964,160 B`，SHA-256 `C216BC4E8749387157255B44AFD45AE79BD2E2803512B5C2FE3B5D9EC5142377`）、`dist/wsl-bridge.exe`（`1,238,528 B`，SHA-256 `5F678106F28291FFCCEB14E631F1F72C13011C729971C4F6C687A2412CB41D13`）。
  - 双机零停机 `--hot-upgrade`：`192.168.30.144` 切换至 Active Worker `DropbearWin-2026.97.1`（`generation 33`，PID `35724`）；`192.168.30.110` 切换至 Active Worker `DropbearWin-2026.97.1`（`generation 22`，PID `8756`）；`skills/dropbear-win/SKILL.md`（`12,642 B`，SHA-256 `390E76B1C00B47DFD9EB54844F4667A1EEA042CC23FFF06A4362D613CCF52A0A`）已同步覆盖双机全部 6 处技能目录并与在线 `__dropbear_win_skill__` 一致。
- **`192.168.30.110` `Session 2`（`zcode`）实机视觉核验与零残留闭环**：
  - 全程未在 `192.168.30.144` 执行任何 GUI/CUA 动作；在 `110` `Session 2` 基线确认 `mspaint=0`、`overlay_daemon=0` 后启动临时最大化干净画板并激活叠加层。
  - 实时查询 `127.0.0.1:49722` UDP `"snapshot"` 返回 `active: true`、`using_text: "Cua is using your computer"`、`cancel_text: "Esc to cancel"`、`cur_x: 960`、`cur_y: 540`、`master_op: 1`。
  - 执行 `screenshot --session 2 --max-width 1280 --format jpeg --quality 65 --include-overlay`（`mode: "composited_windows"`），产物 `1280×720`（原始 `1920×1080`），`58,486 B`，SHA-256 `A43C782B0F110E33B83E9B0079A76E5F536BB79B0045DEC7C054A35766769F18`；肉眼核验确认顶部 `y=56px` `#0073D2` 胶囊卡片清晰呈现 **`"Cua is using your computer · Esc to cancel"`**，四边 `96px` `#339CFF` 呼吸渐变与中央贝塞尔雾化光标完整无遮挡。
  - 优雅关闭临时画板、执行 `cua --session 2 turn-ended` 返回 `ok` 并清理临时截图后复核确认：`mspaint=0`、`overlay_daemon=0`。

## 九、M8 原生内置 `@oai/sky`、易用性增强与双机 `node_repl` 彻底替换（`v2026.97.2`，2026-12-06）

- **内存级内置 `@oai/sky` 与人性化 `cua` 增强（不再照搬上游繁琐桎梏）**：
  - `src/qjs_modules.rs` / `src/qjs_runtime.js` / `src/qjs.rs`：原生内置 `@oai/sky`（`import { sky } from "@oai/sky"`、`require("@oai/sky")`、`globalThis.sky` 完整 `window2` 接口）与 `@oai/cua`，零外部 Node.js 或 Swift helper 依赖。
  - `src/cua.rs` / `src/qjs.rs`：`cua.launchApp("mspaint.exe")` / `cua.computer.launch_app` / `sky.launch_app` 直接返回已绑定的窗口句柄，无需二次 `getApp`；新增 `app.focus()`、`app.maximize()`、`app.minimize()`、`app.restore()`、`app.close()`（及 `sky.*_window`）；截图后自动按窗口记忆并续接最新 `screenshotId`；`app.scroll` 支持默认 `120px`；补齐 `Numpad_0..9`、`greater/less/colon` 等按键别名及 CLI `cua launch/focus/maximize/close/key/type` 位置参数简写。

- **构建、单测与双机热升级（`DropbearWin-2026.97.2`）**：
  - 宿主机单测 **65/65 通过**（含新增 `test_sky_module_and_ergonomic_cua_helpers`），Windows 原生 `tests/e2e_native.py` **9/9 通过**。
  - 全架构产物（`dist/build-manifest.json`）：`dropbear-win-x64.exe`（`8,009,728 B`，SHA-256 `B42DD1759936F2B4339DFB8BEFCBC2285D67C52DECEF0505BFDBFBC991D9DC20`）、`dropbear-win-x86.exe`（`7,983,616 B`，SHA-256 `1F531A9893424D1489FD7C5CB1904937AB1387BA772DFE247C37ABF2AB896C8F`）、`wsl-bridge.exe`（`1,238,528 B`，SHA-256 `5F678106F28291FFCCEB14E631F1F72C13011C729971C4F6C687A2412CB41D13`）。
  - 双机零停机热升级与 6 处 `SKILL.md` 同步：`192.168.30.144` 切换至 `g34`（PID `24052`），`192.168.30.110` 切换至 `g23`（PID `9076`）。

- **双机旧 `node_repl` 彻底清理替换与 `110` `Session 2` 实机验证**：
  - 已从 `144` 与 `110` 的 `.codex/config.toml` 中彻底移除旧版 `cua_node\bin\node_repl.exe` 及全部 `[mcp_servers.node_repl.env]` 随机管道依赖，将 `[mcp_servers.node_repl]` 与 `[mcp_servers.cua_repl]`（连同 `.claude.json` 与 `144` `.dsh` `@local/cua-amiya`）统一指向 `DropbearWin --cua-mcp`。
  - 在 `110` `Session 2`（`zcode`）实机通过 `--cua-mcp --session 2` 连续跑通 `import("@oai/sky")`（`launch_app` -> `maximize_window` -> `get_window_state` -> `close_window`）与 `cua.launchApp`（`maximize` -> `close`）及 `turn_ended`，复核 `s2MspaintWindows = 0`。

## 十、M9 面向跨会话架构的控制重构与冗余裁剪（`v2026.98.0`，2026-12-06）

- **移除上游无效枷锁与废话输出**：
  - `src/qjs.rs` / `src/cua.rs` / `src/cua_cdp.rs`：删除 `CUA_REPL_ENABLED_SURFACES` 表面拦截、首轮 `js` 自动注入的长篇说明与 `getBrowser` 自动文档推送（保留显式 `cua.help()`）；放开 `getScreenshot` / `getAXStateAndScreenshot` 的 `{ emit: false }` 静默采集；放开 `app.paste` 的 `text | md | html` 剪贴板写入、`app.scroll` 按 UIA `elementIndex` 或 `[x, y]` 滚动、`app.click` / `pressKey` 的修饰键保持与 `durationMs` 时长，以及免 `browser` 参数的 `cua.getTab({ url })`；删除废弃 `selectText` 抛错桩；精简 `SKILL.md`、`AGENTS.md`、`CLAUDE.md`、`mcp.rs`、`agent.rs` 冗余描述。
- **贴合单 EXE 跨 WTS 会话架构的原生控制升级**：
  - 新增 JS 侧动态跨会话切换：`await cua.sessions()`、`cua.target()`、`cua.setTarget(sessionId | user | null)`（同步暴露于 `sky.{sessions,get_target,set_target}`）。
  - 窗口截图默认采用紧凑 Baseline JPEG（`quality = 78`，支持 `format: "png"` 覆盖）。
  - 针对最小化 RDP / 无活动硬件输入汇的后台 WTS 会话（`SendInput` 返回 `0`），新增透明 Win32 窗口消息队列回退（`ChildWindowFromPointEx` + `ScreenToClient` + `AttachThreadInput/GetFocus` + `WM_PASTE`/`PostMessageW`），确保点击、拖拽、滚轮、剪贴板粘贴、按键与文本输入在后台会话同样可靠。
- **双机清理、热升级与验证**：
  - 宿主机单测 **65/65 通过**，`tests/e2e_native.py` **9/9 通过**；`dist/` 产物：`dropbear-win-x64.exe`（`8,009,728 B`，SHA-256 `D1FBE862AB509C255F5BDD7A84683A9717A0121F2728F7968880DC40E4E70705`）、`dropbear-win-x86.exe`（`7,985,152 B`，SHA-256 `921106B6E2BF3472A7DBC4C3F9FF513475B353EA0CADD3A4FA5B7DD4E0F2DFAF`）。
  - 清理 `144` 与 `110` 安装目录残留 `{` 及旧 `.prev.*` 文件；在双机 `.codex/config.toml` 中禁用重复的 `unified-computer-use@openai-bundled` 并移除重复 `[mcp_servers.cua_repl]` 块，统一收敛至单一 `[mcp_servers.node_repl]`（`dropbear-win-x64.exe --cua-mcp`）；同步全部 `SKILL.md`（SHA-256 `b1a8364b669669e5fd27321012682bfe178729ce97b9931174e97e45c76247e5`）。
  - `144` 热升级至 `g36`（PID `24328`），`110` 热升级至 `g25`（PID `8932`）；在 `110` `Session 2`（`zcode`）实机验证首轮零废话输出、`cua.setTarget(2)`、`{ emit: false }` 静默 JPEG、`paste({ format: "html" })`、`click` 修饰键长按、元素索引 `scroll`、`drag` 与 `close` 全部成功，残留 `mspaint = 0`、`overlay_daemon = 0`。

## 十一、M10 内置无头本地回环 RDP 登录与桌面保活模块（`v2026.99.0`，2026-12-06）

- **架构定位与零解码协议实现（`src/rdp.rs`）**：
  - 解决目标主机重启或注销后无交互式 WTS 桌面会话（`Session >= 1`）导致 CUA 无法运行的问题：基于 `ironrdp-connector` + `ironrdp-tokio` + `ironrdp-tls`（Windows 原生 `schannel` `native-tls`，仅链接系统标准 DLL，不引入图形编解码、剪贴板或音频虚拟通道）实现严格面向 `127.0.0.1` 的内置无头 RDP 客户端。
  - 完整处理冷启动首次登录的 `ServerDeactivateAll` 二次重激活序列；FastPath 画面帧零解码直接丢弃；CUA 执行期间保持 `AllowDisplayUpdates` 激活 `WinSta0\Default` 硬件输入汇，`turn_ended` 自动发送 `SuppressOutputPdu`（`suppress_output = true`）将空闲 DWM 编码 CPU 降至 `0%`。
  - 独立脱离守护进程 `--rdp-session-daemon`（跨 `--hot-upgrade` 与 SSH 断连存活）：密码仅经匿名 `stdin` 管道一次性传入并立即 `write_volatile` 清零内存，`C:\ProgramData\DropbearWin\rdp\` 状态文件零密码留存；内置物理 Console 防误踢保护（检测到物理控制台存在其他活跃用户时默认拒绝抢占，除非显式传 `--force` / `force: true`）。
- **对外接口收敛**：
  - CLI / SSH 内建命令：`rdp ensure --user <u> [--password-stdin | RDP_PASS] [--domain <d>] [--port <p>] [--size WxH] [--once] [--force]`、`rdp status`、`rdp suppress`、`rdp resume`、`rdp disconnect`。
  - JS / CUA 联动：`await cua.ensureSession({ user, password?, domain?, width?, height?, once?, force? })`（同步挂载 `sky.ensure_session`）登录或复用后自动执行 `cua.setTarget(session_id)`；MCP 新增 `dropbear_rdp`。
- **构建、双机热升级与真机零会话冷启动验证**：
  - 宿主机单测 **66/66 通过**，双架构交叉编译零警告，Windows 原生 `tests/e2e_native.py` **9/9 通过**；`dist/dropbear-win-x64.exe`（`12,368,384 B`，SHA-256 `B165280EE921AAEAAE2F380C4B6D326642DA58FAA47FCA1344EBB7EFCD1A6F49`）、`dist/dropbear-win-x86.exe`（`12,095,488 B`，SHA-256 `F7441916A3F063FE257F60D3F6DE57C260CF307E2F801954CFD106274BC4CE38`）。
  - `144` 热升级至 `g38`（PID `7456`）并实证物理 Console 防误踢拦截（保护 `Session 1` `Amamiya`）；`110` 热升级至 `g27`（PID `23992`）。
  - 在 `110` 对零登录状态的 `yunchuan` 账号实测 `cua.ensureSession`：成功通过 `127.0.0.1:3389` NLA 冷启动拉起全新 `1600×900` 交互式桌面会话（`created: true`、`state: "Active"`），完成 `mspaint.exe` 启动、截图、拖拽与关闭，验证 `turn_ended` 自动切换 `suppressAfterTurn: true` 且状态文件零密码字段，最后执行 `disconnect` + `logoff` 完整回收测试会话（`daemonCnt = 0`，`Session 2` 与 `Session 5` 原样未动）。

## 十二、M11 机器级 DPAPI 凭据保险库与零会话无感自愈闭环（`v2026.99.1`，2026-12-06）

- **机器绑定 DPAPI 自动引导凭据库（`src/rdp.rs`）**：
  - 新增 `rdp save-profile --user <u> --password-stdin [--domain <d>] [--size WxH]`、`rdp get-profile`、`rdp clear-profile`（同步暴露于 `dropbear_rdp` MCP 与零参 `rdp ensure` / `await cua.ensureSession()`）：调用系统 `crypt32.dll` `CryptProtectData` / `CryptUnprotectData`（`CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE` + 固定熵 `DropbearWin-RDP-AutoBootstrap-v1`）将引导凭据密封至 `C:\ProgramData\DropbearWin\rdp\profile.dpapi`，解密缓冲与 JSON 载荷在调用后立即 `write_volatile` 清零，避免在 AI 提示词或 `.codex/config.toml` 中暴露明文密码；新增 `fDenyTSConnections` 注册表前置探针。
- **透明零会话自愈接线与两处跨会话关键修复**：
  - `src/cua.rs` 与 `src/screenshot.rs`：在跨会话 CUA 派发、`launch_app` 及 `execute_screenshot_win` 入口接入 `maybe_auto_bootstrap_session`，当目标用户或整机无活跃 WTS 桌面且已配置 DPAPI 档案时，自动通过 `127.0.0.1` 回环 RDP 拉起交互式桌面会话后再执行原请求。
  - 修复常驻守护进程标准流句柄继承（`src/rdp.rs` / `src/cua_overlay.rs`）：派生 `--rdp-session-daemon` 与 `--cua-overlay-daemon` 前调用 `SetHandleInformation(..., HANDLE_FLAG_INHERIT, 0)` 剥离父进程 `STD_INPUT/OUTPUT/ERROR` 管道继承，彻底消除 `--cua-mcp` 退出后父宿主等待 `stdout` EOF 挂起。
  - 修复非物理控制台会话按用户名 `launch_app` 路由（`src/cua.rs`）：当目标用户已在线而请求仅带 `user` 未带 `sessionId` 时，自动从 `list_sessions()` 解析活跃 `session_id` 传给 `--desktop-launch`，避免回退物理 Console 会话触发 `--expect-user` 断言失败。
  - `src/service.rs` 与 `src/agent.rs`：注册 `rdp.cmd` CLI 垫片，并在探针新增 `rdp_autologon_configured` 状态位。
- **构建、双机热升级与 110 免密冷启动全链路实证**：
  - 宿主机单测 **66/66 通过**，Windows 原生 `tests/e2e_native.py` **9/9 通过**；全架构产物：`dropbear-win-x64.exe`（`12,390,912 B`，SHA-256 `6C833BF233A9E3BE6A7AC17BF46DBBF696D867A5335690A840FAACCEA70BD72C`）、`dropbear-win-x86.exe`（`12,119,040 B`，SHA-256 `BB35AD833C9D6BBB301964D8161E89BE99E577F4A6E9C88C8DC0C214514E271C`）。
  - 双机零停机热升级与 6 处 `SKILL.md` 同步：`192.168.30.144` 切换至 `g41`（PID `42952`，全程零 GUI/登录触发），`192.168.30.110` 切换至 `g30`（PID `31996`）。
  - 在 `110` 针对零会话状态下的 `yunchuan` 实测：密封 `profile.dpapi`（`310 B`，UTF-8/UTF-16LE 明文泄漏检查 `false`）后，直接以 `--cua-mcp --user yunchuan`（零明文密码、未调 `ensureSession`）运行标准 `@oai/sky`（`list_apps` -> `launch_app("mspaint.exe")` -> `get_window_state({ include_screenshot: true })` -> `close_window` -> `turn_ended`），`1.69s` 内自动拉起 `Session 9`（`1600×900` `Active`）、返回 `image/jpeg` 截图并自动切换 `suppress_output: true`；随后执行 `clear-profile` + `disconnect` + `logoff` 回收完毕（`rdpDaemons = 0`、`overlayDaemons = 0`，`Session 2` 与 `Session 5` 原样未动）。

## 十三、M12 无控制台桌面启动回退、旧父进程原子同步与双机工程卫生收敛（`v2026.99.2`，2026-12-06）

- **无物理控制台活跃会话回退与免会话号按用户启动（`src/win_runas.rs` / `src/agent.rs`）**：
  - `run_desktop_launch_inner` 在未传 `--session` 时：若带 `--expect-user` 直接匹配目标用户的 `Active` 会话；否则优先使用已有登录活跃用户的物理 Console 会话，当无头主机物理 Console 处于锁屏无用户态而仅存在回环/远端 RDP `Active` 会话时，自动回退至首个 `Active` 会话，彻底打通零参 `--cua-mcp` 与 `--desktop-launch` 在纯 RDP 无头主机上的应用拉起。
- **旧版 Supervisor 下 `Program Files` 原子发布与无锁 `.exe.prev*` 自动清扫（`src/hot_upgrade.rs`）**：
  - 新增 `base_installed_name` 同时兼容 `.exe.prev` 与 `.exe.prev.<rand>` 两种重命名镜像格式；在 `cli_hot_upgrade` 对接旧版 Supervisor（如 `144` 上的 `2026.94.4`）时兜底调用 `sync_installed_executable` + `install_maintenance`，确保 `C:\Program Files\DropbearWin\dropbear-win-x64.exe` 与 `runas-user.exe / bg.exe / qjs.exe` 硬链接即使在旧 `.prev` 被 MCP 进程锁定时也能立即原子更新到最新版本，并自动清扫已解锁的历史 `.exe.prev*` 备份。
- **双机目录卫生清理、客户端绑定优化与实机终验**：
  - 宿主机单测 **67/67 通过**，Windows 原生 `tests/e2e_native.py` **9/9 通过**；产物：`dropbear-win-x64.exe`（`12,395,008 B`，SHA-256 `9E58B03967AA14F3194CE39F57C6F03722A3D582298C5A9B14EE4BAADAC1E2F8`）、`dropbear-win-x86.exe`（`12,124,672 B`，SHA-256 `F1C1529C24632ED4BFF09B4131657F48FFAB4E3C272286B81EB0B421A1A31F49`）。
  - 清理 `144` `Program Files\DropbearWin\target` 及 `110` 安装目录 10 项历史残留/旧备份文件（释放约 36 MB），并将 `110` `.codex/config.toml` 中 `[mcp_servers.node_repl]` 由易漂移的 `--session 2` 升级为 `--user zcode`。
  - `144` 热升级至 `g42`（PID `9372`，实证 `Program Files` 下主程序与三枚 EXE 垫片全部原子更新至 `12,395,008 B` `v2026.99.2`）；`110` 热升级至 `g31`（PID `27688`），实机跑通零参 `rdp ensure` + 免 `--session` 的 `--desktop-launch --expect-user yunchuan mspaint.exe` + `@oai/sky` 关闭回收（`daemons = 0`，`Session 2` 与 `Session 5` 原样未动）。

## 十四、M13 双层端到端回归体系扩充与三项真机驱动缺陷根治（`v2026.99.3`，2026-12-06）

- **双层端到端测试架构落地（`tests/e2e_native.py` + `tests/e2e_cua_rdp_live.js`）**：
  - **第一层零界面本地契约回归（`tests/e2e_native.py`，扩充至 11 项）**：为 `src/rdp.rs` 增加 `DROPBEAR_RDP_STATE_DIR` 沙盒目录覆盖，新增 `--dropbear-win-probe` / `rdp.exe` 垫片 / `dropbear_rdp` MCP 只读契约校验、沙盒化真实 Win32 DPAPI `save-profile -> 二进制密文零明文泄漏检查 -> get-profile -> clear-profile` 闭环校验，以及 `--cua-mcp` 下 `@oai/sky` 与 `@oai/cua` 会话路由、首轮零废话输出和异常消息正文保留契约校验。
  - **第二层隔离测试机全链路真机交互回归（`tests/e2e_cua_rdp_live.js`，8 大场景）**：以 `RDP_E2E_PASS` 环境变量驱动零硬编码密钥测试，完整覆盖 ①冷启动 DPAPI 零会话免密自动引导、②回环幂等复用与 `Disconnected` 会话自动重挂恢复 `Active`、③记事本 UIAutomation + 中英统一码输入 + 剪贴板粘贴 + `Ctrl+S` 落盘字节校验、④画图窗口最大化 + 静默/回显 JPEG/PNG 格式魔数校验 + 画布拖拽绘制前后真实像素差分校验、⑤最小化窗口 Win32 HWND 消息回退粘贴与 `turn_ended` `SuppressOutput` 生命周期校验、⑥独立 `--session-screenshot` 跨会话等比缩放与 Baseline SOF0 头部校验、⑦Chrome CDP 浏览器发现/免 `browser` 参数 `getTab`/DOM 输入点击滚动更新标题与截图校验、⑧持久 `stdio` 毫秒级 EOF 退出及会话/守护进程零残留回收校验。
- **端到端实测驱动修复的三项真实缺陷**：
  - **应用启动命令行拆分（`src/cua.rs` / `src/qjs.rs`）**：`resolve_windows_app_launch` 新增带引号命令行拆分器 `split_windows_cmdline` 并支持 `{ app, args }` 显式参数数组，使 `cua.launchApp("notepad.exe C:\...\a.txt")` 等带参启动直接生效。
  - **QuickJS 异步拒绝错误正文保留（`src/qjs.rs`）**：修复 `fmt(Error)` 与 `eval_on_repl_context` 异步拒绝出口在 QuickJS-NG 下仅输出栈帧漏掉 `Error: <message>` 正文的问题。
  - **Chromium DevTools HTTP/1.1 长连接定界读取（`src/cua_cdp.rs`）**：修复 `http_request_local` 此前调用 `read_to_end` 在新版 Chrome 忽略 `Connection: close` 保持长连接时等待 `1.5s` 读超时报错被吞的问题，改为解析 `Content-Length` 与 `chunked` 终结符即时截断返回（响应耗时降至 `<1ms`）。
- **构建、双机热升级与双层全绿实证**：
  - 宿主机单测 **69/69 通过**，本地 `tests/e2e_native.py` **11/11 通过**，`192.168.30.110` 真机 `tests/e2e_cua_rdp_live.js` **8/8 一次全绿通过**（总耗时约 `22s`，收尾 `rdpDaemons = 0`、`overlayDaemons = 0`，`Session 2` 与 `Session 5` 原样未动）。
  - 全架构产物：`dropbear-win-x64.exe`（`12,398,592 B`，SHA-256 `7DA911C33FA227833E8F265050871801D4249796BCBDBF722FA0D8955AB4403C`）、`dropbear-win-x86.exe`（`12,128,768 B`，SHA-256 `234E3FAC0758FEDAD2B54DAAD7FFBD0AB6D9EC70586920CB6A0A454272402F3E`）；`144` 运行于 `g47`（PID `28552`），`110` 运行于 `g35`（PID `28892`）。

## 十五、M14 深水区全表面端到端扩充（12+12 项）与三项语法/交互一致性修复（`v2026.99.4`，2026-12-06）

- **端到端覆盖纵深推进（`12` 项本地契约 + `12` 项真机全表面交互）**：
  - `tests/e2e_native.py` 扩充至 **12/12**：新增持久 REPL 跨轮次并列声明（`let a = [10, 20], b, c = 3`）与嵌套对象/数组解构（`const { k1, nested: [k2 = 99, ...krest] } = ...`）提升回归。
  - `tests/e2e_cua_rdp_live.js` 扩充至 **12/12**：在原有 8 项基础上深入覆盖 ⑦UIAutomation 按 `elementIndex` 执行 `setValue`/`scroll` 及 Win32 剪贴板 `CF_HTML` v0.9（`Version:0.9` 字节偏移）与 Markdown 双格式实证、⑧CUA 视觉浮层（`Cua is using your computer · Esc to cancel`）渲染及主 `--mcp` `dropbear_session_screenshot(include_overlay: false vs true)` 实拍差分校验、⑨主 `--mcp`（`dropbear_cua` / `dropbear_rdp` / `dropbear_cua_repl`）与 `rdp.cmd` / `cua.cmd` 垫片跨会话联调、⑩Chrome CDP 多标签页创建（`createBrowserTab`）、`getTab({ mention })`、`setValue`、`selectText`、`contenteditable` 富文本 HTML 粘贴、历史导航（`goto/back/forward/reload`）与 `tab.close()` 计数递减校验、⑪错误凭据 `513ms` 快速失败与零明文泄漏/零孤儿守护进程安全护栏校验。
- **深水区实测捕获并根治的三项真实缺陷**：
  - **持久 REPL 并列声明与解构变量跨轮提升（`src/qjs.rs`）**：重写 `try_rewrite_top_level_decl` 词法扫描器，完整支持顶层逗号并列声明、无初值 `let/var` 及任意嵌套对象/数组/剩余元素解构自动挂载至 `globalThis`。
  - **CLI 动作后置会话参数兼容（`src/cua.rs`）**：`cli_tokens_to_request` 支持在 `<action>` 前后任意位置传入 `--session / --session-id` 与 `--user`（如 `cua windows --session 2`）。
  - **浏览器标签页 `tab.paste` 双签名兼容与失焦富文本注入（`src/qjs.rs` / `src/cua_cdp.rs`）**：兼容 `tab.paste(text, opts)` 两参调用与 `tab.paste(idx, text, opts)` 三参调用，并在无头/失焦会话下当 `execCommand("insertHTML")` 未生效时自动回退至 `insertAdjacentHTML + input 事件`。
- **构建、双机热升级与全绿终验**：
  - 宿主机单测 **70/70 通过**，本地 `tests/e2e_native.py` **12/12 通过**，`192.168.30.110` 真机 `tests/e2e_cua_rdp_live.js` **12/12 一次全绿通过**（收尾零守护进程残留，`Session 2` 与 `Session 5` 零扰动）。
  - 全架构产物：`dropbear-win-x64.exe`（`12,407,808 B`，SHA-256 `A6C6E3847F3F910013C6B422C4B1EED9C55D595277A0267F39D669AA138AB1B0`）、`dropbear-win-x86.exe`（`12,137,472 B`，SHA-256 `D0A6722AF5E6D3894898E44167932DA2F9B6F5ED73E3591D8376FFC7F5085A16`）；`144` 运行于 `g50`（PID `30864`），`110` 运行于 `g38`（PID `27644`）。

## 十六、M15 全模块缺口深度审计与七项安全/协议/运行态闭环（`v2026.99.5`，2026-12-06）

- **深度全栈审计识别并闭环的七项真实缺口**：
  1. **物理 `Esc` 急停 2.5 秒闩锁提前丢失与 `paste`/`type` 漏检（`src/cua_overlay.rs`、`src/cua.rs`）**：修复 `--cua-overlay-daemon` 在 `240ms` 淡出动画结束时直接 `break` 退出进程、导致内存中 `2500ms` `escaped_until` 急停闩锁随之失效并在后续动作中重建空白守护进程绕过用户取消的漏洞（改为 `240ms` 后 `SW_HIDE` 隐藏全部分层窗口保持零渲染开销 UDP 监听，直至阻断期满或收到 `turn_ended` `stop` 信号）；同时为 `cua.rs` 的 `paste` 与 `type` 补齐前置 `ensure_overlay` 校验与元素点击光标动画，确保全部输入动作 100% 响应物理 `Esc` 急停。
  2. **SSH 内建 `rdp --password-stdin` 通道流式透传与缓冲零化（`src/exec.rs`、`src/rdp.rs`）**：修复 SSH 通道直调 `rdp save-profile / ensure --password-stdin` 时此前读取守护进程空 `stdin` 而忽略 SSH `stdin_rx` 的缺口；新增 64 KiB 上限流式汇聚与字节即时清零，并在请求派发后自动对 `req["password"]` 执行 `write_volatile` 清零。
  3. **通用 MCP Schema 漂移与 `dropbear_cua` 字段归一化断层（`src/mcp.rs`、`src/agent-mcp.json`、`src/agent.rs`）**：在 `agent-mcp.json` 补齐漏列的 `dropbear_rdp` 并新增编译期单测永久锁定 `agent-mcp.json == tools_schema()`；在 `dropbear_cua_repl` `inputSchema`（`additionalProperties: false`）放行 `session_id` 与 `user`；将 `dropbear_cua` 扩充至完整 27 项动作枚举，新增 `normalize_cua_mcp_args` 将 `max_width`、`button`、`count`、`include_overlay`、`element_index`、`screenshot_id`、`duration_ms`、`secondary_action`、`browser_id` 映射至底层 camelCase 键，并自动将 `"x,y"` 字符串坐标解析为 `[x, y]` 数组。
  4. **无头 RDP 守护进程 PID 复用防误杀与失联兜底回收（`src/rdp.rs`）**：`is_pid_alive` 新增 `QueryFullProcessImageNameW` 映像基名校验（确认属于 `dropbear`/`rdp` 进程），防止操作系统重启或 PID 回绕后误认其他系统/用户进程；在 `rdp disconnect` 与旧守护替换时若 UDP 超时无响应，对经映像校验通过的守护 PID 执行 `TerminateProcess` 兜底回收，并自动清理超 60 秒的陈旧错误墓碑文件。
  5. **旧版 Supervisor 跨版本 `--hot-upgrade` 客户端补偿同步（`src/hot_upgrade.rs`）**：移除 `cli_hot_upgrade` 中要求 `resp["new_version"] == agent::SERVER_VERSION` 才触发补偿同步的限制，并在补偿发布安装镜像成功后自动清除遗留 `sync_warning`、跨版本时交由新代际 Worker 执行垫片维护，使直接运行已安装旧版 EXE 发起热升级同样零报错返回 `exitCode = 0`。
  6. **单元测试去重激活与发行版零警告（`src/cua.rs`、`src/cua_cdp.rs`、`src/rdp.rs`）**：清理两处重复 `#[test]` 属性，补回 `test_resolve_windows_app_launch_splits_cmdline_args` 漏挂的 `#[test]` 使其真正参与回归，消除 Windows x64/x86 Release 交叉编译全部警告。
  7. **全套内嵌 Skill 与仓库文档同步（`README.md`、`docs/agent-mcp.md`、`skills/dropbear-win/SKILL.md`、`skills/dropbear-win/references/mcp.md`、`AGENTS.md`、`CLAUDE.md`）**：补全无头回环 RDP、DPAPI 零会话冷启动自愈、`--cua-mcp --user`、`dropbear_rdp`、架构模块表与双层 E2E 运行指南，并原子同步双机全部 6 处落盘 `SKILL.md`（SHA-256 `966499878A1C0EE0576048E1E73AE24BFA271B93D084A27F53705EAF37329B08`）。
- **双层 `13 + 13` 端到端全绿终验与双机部署**：
  - 宿主机去重真实单测 **69/69 通过**，本地零界面 `tests/e2e_native.py` **13/13 通过**（新增 SSH `rdp save-profile --password-stdin` 密文往返与在线 MCP Schema 一致性测试），`192.168.30.110` 隔离会话真机 `tests/e2e_cua_rdp_live.js` **13/13 全绿通过**（新增真实 `VK_ESCAPE` 注入触发 `type`/`paste`/`click` 三连阻断及冷却后恢复测试，收尾 `managed_daemons = []`、`Session 2` 与 `Session 5` 零扰动）。
  - 全架构产物：`dropbear-win-x64.exe`（`12,430,336 B`，SHA-256 `477C79FB05C42BF95791E500A33DE4DD5800DA65A1BEE394F429F728ED81CBE9`）、`dropbear-win-x86.exe`（`12,158,976 B`，SHA-256 `687AF717F65EB29B7EF68BC266F31DD7D46215BAA9C07E55EBEDDCD5044E4496`）、`wsl-bridge.exe`（`1,238,528 B`，SHA-256 `9188C4A9425878502BB45525B6F97323916846EA64C431FB979C9BF16AB922B7`）；`144` 运行于 `g53`（PID `36240`），`110` 运行于 `g41`。

## 十七、M16 二轮深水区跨会话管道、多用户隔离与垫片/卸载对称性闭环（`v2026.99.6`，2026-12-06）

- **二轮跨模块深度剖检识别并闭环的七项真实缺口**：
  1. **Session 0 跨会话 `--json-stdin` 无限长匿名管道与 `qjs` `proc.exec({ inSession: true })` 打通（`src/cua.rs`、`src/win_runas.rs`）**：将 `dispatch_cua_win` 的跨会话跳板由命令行 `--cua --json-b64 <b64>` 升级为 `NativeProcSpec` 匿名管道 `--cua --json-stdin`（并在子进程读取派发后立即 `write_volatile` 清零缓冲），彻底消除 Windows `CreateProcessAsUserW` `32,767` 字符命令行硬上限（`>23 KB` 富文本必崩）与 `Win32_Process.CommandLine` 输入文本暴露，同时使跨会话 CUA 动作总耗时下降约 18%；同步解除 `win_runas.rs` `prepare_token_session` 中对 `in_session: true` 的错误拦截（保留目标会话 `TokenSessionId`，利用 NT 内核 `bInheritHandles = 1` 原生跨会话继承匿名管道），打通 `SKILL.md` 声明的 `qjs` `proc.exec(..., { session, inSession: true })`。
  2. **`--cua-mcp --user <name>` 模式下 `turn_ended` 多用户会话越界广播修复（`src/mcp.rs`）**：修复 `call_cua_repl_tool("turn_ended")` 此前仅匹配显式 `session_id`、导致按 `--user zcode` 启动时落入全机广播分支（`notify_all_sessions_stop` / `notify_all_sessions_idle`）误停其他用户活跃会话的漏洞；新增 `resolve_cua_target_session_ids` 精确解析目标用户名名下的 WTS 会话列表（该用户无活跃会话时为空操作，绝不串扰其他用户）。
  3. **零磁盘开销 NTFS 硬链接 `.exe` 垫片补齐（`src/service.rs`、`src/agent.rs`、`skills/dropbear-win/SKILL.md`）**：将 `CLI_SHIM_EXES` 扩展为 `runas-user.exe`、`bg.exe`、`qjs.exe`、`cua.exe`、`rdp.exe`、`screenshot.exe`，使不经 `cmd.exe` 的 `CreateProcessW` / `proc.exec` 原生直调全部内建工具。
  4. **`--uninstall --purge-data` 密封 DPAPI 凭据彻底销毁（`src/service.rs`）**：在 `purge_known_data_files` 中补齐对 `rdp/profile.dpapi` 与 `rdp/session-*.json` 及 `rdp/` 子目录的清理与单测断言，确保带 `--purge-data` 卸载时不残留机器级密封密码。
  5. **跨会话截图 `DOMAIN\user` 临时路径净化与 UIPI 提权捕获（`src/screenshot.rs`）**：对 `--user DOMAIN\user` 生成默认临时截图文件名时调用 `sanitize_user_key` 剥离反斜杠分隔符防止路径不存在报错，并补齐 `--elevated` 以消除 UAC 高完整性窗口 `PrintWindow` 黑框。
  6. **拖拽中途按 `Esc` 左键释放兜底、遮罩受阻期指令隔离与 MCP `resources/templates/list` 补齐（`src/cua.rs`、`src/cua_overlay.rs`、`src/mcp.rs`、`src/main.rs`）**：`cua` `drag` 每 6 步轮询 `ensure_overlay` 并在任意中断或异常分支强制补发 `MOUSEEVENTF_LEFTUP` 防止鼠标左键卡死按下状态；`cua_overlay` 在 `escaped_until` 期间拦截 `drag_to/press/release/ripple` 状态更新；主 `--mcp` 新增 `resources/templates/list` 响应；`--help` 同步 `--cua-mcp [--user <u>|--session <id>]`。
  7. **本机回环 E2E 高位临时端口抢占竞态根治（`tests/e2e_native.py`）**：`wait_until_listening` 改为同时校验 `hostkey_ed25519_openssh` 落盘与套接字首包 `SSH-2.0-` 协议横幅。
- **双层 `14 + 14` 端到端全绿终验与双机部署**：
  - 宿主机单测 **69/69 通过**（双架构 Release 零警告），本地零界面 `tests/e2e_native.py` **14/14 通过**，`192.168.30.110` 隔离会话真机 `tests/e2e_cua_rdp_live.js` **14/14 全绿通过**（实证 `qjs` `inSession` 跨会话管道、`50 KB` 超长剪贴板跨会话往返、3 枚新增 `.exe` 硬链接直调及 `--user` `turn_ended` 多用户隔离零串扰，收尾零残留）。
  - 全架构产物：`dropbear-win-x64.exe`（`12,437,504 B`，SHA-256 `850BC5C4DFA38B9DB2C1F702139FDFEF1C2D31E5E906BC2AB49AB3AF29558D3B`）、`dropbear-win-x86.exe`（`12,165,120 B`，SHA-256 `F2B61DF8F62653F4C463E7E693D23549B8D27CF61C152B97C8CB8015EB121891`）、`wsl-bridge.exe`（`1,238,528 B`，SHA-256 `9F19E11E122BBE8213E6A2AE446ED292C3FC00E5D83867E0A4C0AF273484FB86`）；双机 6 处 `SKILL.md` SHA-256 `6DC5113BB7EC112AB729F54A0E091D0771C16DF9A519C1A9D3D2920AE8C5B8DE`；`144` 运行于 `g55`（PID `39392`），`110` 运行于 `g43`（PID `30340`）。

## 十八、M17 仓库目录深度清理与单一编译缓存构建体系规范化（2026-12-06）

- **重复缓存与历史膨胀清理（累计释放约 `8.0 GB` 磁盘占用）**：
  - 移除仓库根目录因早期裸跑 `cargo` 产生的 `4.8 GB` NTFS `./target` 重复缓存及 WSL 侧拆分的 `wsl-bridge-target` 缓存。
  - 流式截除本地未追踪参考目录 `vendor/cua/amiya-home/config.toml` 中因旧版 `cua-amiya-helper` 产生的 `2.3 GB` 指数级转义膨胀行（收敛至 `294 B`），并清除 `84 MB` `amiya-home/.tmp` 与 `.bak` 备份文件。
  - 修剪 `~/.cache/dropbear-win/target` 下因多次版本递增遗留的过期构建哈希子目录，使热增量单缓存稳定在 `3.9 GB`。
- **单一编译缓存流水线标准化（彻底杜绝多份缓存）**：
  - **唯一 `CARGO_TARGET_DIR`**：重构 `scripts/build-cross.sh`、`scripts/build-via-wsl.ps1` 与 `vendor/wsl-bridge/scripts/build-cross.sh`，废除原有的 `test-target`、`wsl-bridge-target` 与 `~/.cache/wsl-bridge-target` 拆分，使宿主机单测（`--test` / `--test-only`）、`vendor/wsl-bridge`、`dropbear-win` `x64` 与 `x86` 全部共享唯一 `${DROPBEAR_BUILD_ROOT:-~/.cache/dropbear-win}/target`。
  - **自动防回潮清扫与哈希修剪**：`scripts/build-cross.sh` 每次运行自动检测并清扫任何意外生成的 `./target`、`vendor/wsl-bridge/target` 及旧拆分目录，同时按每个包/配置仅保留最近 2 个构建哈希子目录；`build.rs` 新增 WSL 下误写 NTFS `./target` 时的编译告警。
  - **链接器与全平台零警告收口**：合并建立根目录 `.cargo/config.toml`（移除 `vendor/wsl-bridge/.cargo/config.toml` 重复副本），清理 `src/rdp.rs` 非 Windows 单测死代码警告，实测 `powershell -ExecutionPolicy Bypass -File scripts/build-via-wsl.ps1 -Test -Architecture all` 全链路（Linux 69/69 单测 + musl Broker + `wsl-bridge` + `x64` + `x86`）**全目标 `0 warnings`** 且全盘严格保持唯一 `target` 缓存目录。
