# DropbearWin 阶段交接与进度台账（更新：2026-12-06）

> 当前状态：**v2026.97.0 已在 144、110 上热升级生效**。构建、五项 SSH 验收与 110 Session 2 的 GUI 实测状态见第三节，尚未提交或推送。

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

## 三、M2 双机热升级与 SSH 验收（2026-12-06）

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

已确认 WTS Session 2 属于 `zcode`，基线实测 `mspaint.exe = 0`、`CodexComputerUse* = 0`。临时启动 Paint（PID `7356`，HWND `27657604`），MCP 成功返回 1938×1048 的画布截图与 `screenshotId=win-27657604`。用同一 App 绑定重新观测后，拖拽通过截图 ID 校验，但系统返回 `SendInput(mouse) failed`。同会话只读 Win32 查询显示线程和输入桌面均为 `Default`，`GetForegroundWindow=0`。画布前后观测未见画笔痕迹，本项未通过，待恢复可交互的 Session 2 前台后新开临时窗口补验，不以窗口消息或替代输入冒充真实拖拽。

独立验证了 `--session-screenshot --session 2 --max-width 1280 --format jpeg --quality 70 --include-overlay`。产物 `dist/m2-s2-overlay.jpg` 为 JFIF 1.01 Baseline JPEG，`1280×720`（原始 `1920×1080`），`61,716 B`，SHA-256 `B3E783737253792B0BF3687608DB450E4ED28351656EACB354AECBFB3BA7D980`。模式为 `composited_windows`，肉眼确认状态条、边缘光晕和光标叠加可见，画布为空白。

已针对 PID `7356`／HWND `27657604` 正常关闭本轮临时 Paint，再调用目标为 Session 2 的 `turn_ended`，返回 `ok`。随后由 Session 2 的 Win32 `EnumWindows` 按窗口类名前缀独立枚举，并查询进程，结果 `mspaint.exe = 0`、`CodexComputerUse* = 0`。

本轮仅在 110 Session 2 验收 GUI，144 未执行 GUI/CUA。未提交或推送 Git。
