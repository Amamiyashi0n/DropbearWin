# DropbearWin 实战联调反馈与架构演进建议（2026-12-05）

> 来源：外部主控 Agent（通过 `web2cli` SSH 联调 `192.168.30.144` `DropbearWin-2026.96.0` 并编排本地 Codex CLI 子代理时的实证记录）

## 一、核心演进方向：确立三级执行栈优先级（Tier 1 `qjs` > Tier 2 `wsl-bridge` > Tier 3 Windows Shell）

后续 `DropbearWin` 的功能设计、内嵌 `SKILL.md` / `__dropbear_win_guide__` 引导文案以及 `--mcp` 工具声明，统一以 **`qjs` 作为首要维护的一等公民（Tier 1）**：

1. **Tier 1（首要维护 / 默认首选）— 内置 `qjs`（`dropbear_qjs` / `qjs -`）**
   - 具备零 Shell 转义、零临时文件、毫秒级冷启动与跨端一致的 JS 语义。
   - 凡涉及文件读写与原子补丁、JSON/TOML/文本处理、哈希/Base64 编解码、进程编排（精确 `argv` + `stdin` 传参）、状态轮询与主机信息查询，一律优先由 `qjs` 原生闭环承载。
2. **Tier 2（次选通道）— `wsl-bridge`（`wsl_exec` / `wsl_bash`）**
   - 当任务确需完整 Linux/POSIX 工具链（如 `git`、`sshpass`、交叉编译工具链、复杂 POSIX 管道或 Linux 后台服务）时作为第二顺位调用。
3. **Tier 3（末位兜底）— Windows 原生 Shell（`cmd.exe` / `powershell.exe`）**
   - 仅在必须调用特定 Windows 专有工具且 Tier 1 / Tier 2 无法覆盖时兜底使用；在文档与 MCP 工具描述中明确标为末位兜底，避免 Agent 默认落入 `cmd.exe` 双引号剥离与 `cp936` 编码陷阱。

## 二、具体改进项（按优先级排序）

### 1. 【Tier 1 核心补强】完善内置 `qjs` 的标准文件 API 别名与原生用户态进程编排（`src/qjs.rs` / `src/mcp.rs`）

- **实测现象**：
  1. 外部模型首次调用 `dropbear_qjs` 时常按通用 JS 直觉调用 `fs.readFile(p)` / `fs.writeFile(p, s)` 导致报错，需额外耗费一轮 `print(Object.keys(fs))` 才发现方法名为 `fs.read` / `fs.write`；
  2. 在 `qjs` 内部若需以指定已登录桌面用户（如 `Amamiya`）同步执行或后台拉起进程（精确传 `file + args + cwd + env + stdin` 且不经过 `cmd.exe`），目前缺少直连 `src/win_runas.rs` 的原生 JS 接口。
- **建议方案**：
  1. 在 `src/qjs.rs` 的 `fs` 对象上补齐零开销同义别名（`readFile` / `writeFile`、`exists` / `stat` / `readdir` / `mkdir` / `remove` / `writeAtomic`），并在 `__dropbear_win_guide__` 首屏直接列出完整方法签名；
  2. 在 `qjs` 内置模块新增 `proc.spawn` / `proc.exec(file, args, { cwd, env, stdin, user, session, bg, stdoutPath, stderrPath })`，底层直连 `src/win_runas.rs` 的 `WTSQueryUserToken` + `CreateProcessAsUserW` 与精确命令行构造，使 Tier 1 `qjs` 无需借道 `cmd.exe` 或外部 Python `ctypes` 即可完成全场景子进程控制；
  3. 在 `--mcp` 工具描述与内嵌 `SKILL.md` 中显式标注：`dropbear_qjs` 为 `[TIER 1 — PRIMARY]`，`wsl-bridge` 为 `[TIER 2 — SECONDARY]`，`dropbear_exec`（`cmd`/PS）为 `[TIER 3 — FALLBACK ONLY]`。

### 2. 【P0 历史配置污染修复】清理并根治 `.codex/config.toml` 中 `notify` 钩子的指数级套娃膨胀（80 KB Bug）

- **实测现象**：
  `192.168.30.144` 上 `C:\Users\Amamiya\.codex\config.toml` 体积膨胀至 `80,341 B`。根因是历史版本 `cua-amiya-helper.exe` 在写入 `notify = [..., "turn-ended", "--previous-notify", "<json>"]` 时缺少幂等判重，每次注册都把已含自身的数组再次 JSON 序列化转义塞入 `--previous-notify`，导致反斜杠呈 `2^N` 翻倍。
- **建议方案**：
  1. 在 `--install-autostart` / `--hot-upgrade` 或运维自检入口中增加 `.codex/config.toml` `notify` 幂等清理逻辑：递归展开并剥离所有 `cua-amiya-helper.exe` 套娃层，还原最内层真实用户钩子（若最内层为空则恢复 `notify = []` 或移除残留项）；
  2. 今后任何对外部 TOML/JSON 配置文件的注入统一使用结构化解析 + 幂等去重，严禁盲目外包一层转义字符串。

### 3. 【P1 子进程可达性】为虚拟内建命令 `runas-user` / `bg` 补齐 CLI 子命令与磁盘转发入口（`src/exec.rs` / `src/win_runas.rs`）

- **实测现象**：
  `__dropbear_win_guide__` 引导使用 `runas-user` 与 `bg`，但二者仅在顶层 SSH `exec` 命令串入口做进程内匹配；磁盘无对应可执行文件，`dropbear-win-x64.exe --help` 也未开放 `--runas-user` / `--bg` 参数（目前仅开放 `--cua`、`--session-screenshot`、`--desktop-launch`、`--wsl-bridge`、`--qjs`）。一旦脚本或子进程通过 `CreateProcess` 调用 `runas-user` 或 `bg`，直接报 `FileNotFoundError: [WinError 2]`。
- **建议方案**：
  1. 在 `dropbear-win-x64.exe` 主 CLI 补齐 `--runas-user` 与 `--bg` 子命令；
  2. 在 `C:\Program Files\DropbearWin`（已注入会话 `PATH`）生成轻量转发入口，确保在任意子进程中调用 `runas-user` / `bg` 与顶层 SSH 行为完全一致。

### 4. 【P1 上游 SSH 客户端兼容】非 PTY `exec` 兼容前导 POSIX `cwd` 注入与内建命令重定向尾缀（`src/exec.rs`）

- **实测现象**：
  1. 通用跨平台 SSH/MCP 客户端（如 `web2cli`）传入 `cwd` 参数时会自动前置 `cd -- 'C:\path' && <cmd>`，落到默认 `cmd.exe` 时直接报 `文件名、目录名或卷标语法不正确。`；
  2. 顶层虚拟内建命令未剥离常见重定向尾缀，例如执行 `cua windows 2>&1` 会报错 `unknown cua option '2>&1'`。
- **建议方案**：
  1. 在 `src/exec.rs` 非 PTY 入口识别标准前导 `cd [--] '<path>' && <rest>`（兼容 `C:\...`、`\\?\C:\...` 与 `/mnt/c/...`），原生转为进程 `current_dir` 后再分发 `<rest>`；
  2. 在 `cua`、`screenshot`、`runas-user` 等虚拟内建命令解析参数前，自动剥离并兼容尾部的 `2>&1`、`2>nul`、`2>/dev/null`。

### 5. 【P2 默认令牌策略】支持可选的“按已登录桌面用户会话绑定默认执行上下文”

- **实测现象**：
  当前非交互 `exec` 固定继承服务端的 `Session 0 LocalSystem` 令牌（`systemprofile`）。当 Agent 跨路径读写桌面用户目录（如 `C:\Users\Amamiya\.codex` 的 SQLite 数据库或 Git 仓库）时，若漏写用户切换，会将 `-wal`/`-shm` 或锁文件刷成 `SYSTEM` 所有权，引发桌面端进程权限异常。
- **建议方案**：
  在保持现有默认行为向后兼容的基础上，支持通过服务端配置或按匹配已登录 WTS 会话用户名自动切换默认执行令牌与环境变量块（`CreateEnvironmentBlock`），并提供 `--system` 供确需 `LocalSystem` 权限的管理动作显式使用。
