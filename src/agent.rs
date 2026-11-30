use crate::sysinfo;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::env;

pub const SERVER_VERSION: &str = concat!("DropbearWin-next-", env!("CARGO_PKG_VERSION"));
pub const EMBEDDED_SKILL_MD: &str = include_str!("../skills/dropbear-win/SKILL.md");
pub const EMBEDDED_WSL_SKILL_MD: &str =
    include_str!("../vendor/wsl-bridge/skills/wsl-bridge/SKILL.md");
pub const EMBEDDED_MCP_JSON: &str = include_str!("agent-mcp.json");

fn sha256_hex(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

fn bundle_directory() -> String {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()))
        .unwrap_or_else(|| r"C:\Program Files\DropbearWin".to_string())
}

pub fn agent_banner() -> String {
    let tools = sysinfo::tools_summary_line();
    let wsl_avail = sysinfo::wsl_bridge_available();
    let wsl_distro = sysinfo::wsl_distro_name();
    let wsl_line = if wsl_avail {
        format!(
            "  - Built-in WSL bridge ({}): `wsl-bridge <status|exec|bash|path|skill|mcp>` or `wsl-bash -c \"<cmd>\"` (rust-mux WSL1/WSL2, zero Python/Perl, ~1-27ms)\r\n",
            wsl_distro
        )
    } else {
        String::new()
    };
    let wsl_query = if wsl_avail {
        "  ssh HOST wsl-bridge status           (live WSL user/sudo/tools/mounts JSON)\r\n\
         ssh HOST wsl-bridge skill            (embedded wsl-bridge SKILL.md 鈥?read for Linux/WSL usage)\r\n"
    } else {
        ""
    };

    format!(
        "\r\n[DropbearWin Agent discovery ({})]\r\n\
Server capabilities:\r\n\
  - Runtime: Pure Rust SSH2/SFTP server (next branch, no embedded qjs)\r\n\
  - File transfer: SFTP v3 (`sftp`) and SCP (`scp`) supported natively (default transfer dir: user AppData\\Local\\Temp)\r\n\
  - Long commands: up to 64 KB per SSH exec (automatically bypasses Windows 8 KB cmd.exe limit)\r\n\
{}\
  - Live PATH: System + User PATH refreshed automatically on every connection\r\n\
  - User switch: `runas-user --list`, `runas-user [--admin] [--in-session] <user|--active> <cmd>`, `runas-user --session <id> <cmd>`, or `runas-user -p <pwd> <user> <cmd>`\r\n\
  - Detached background: `bg [--log <file>] [--active|--user <u|id>|--admin|--in-session] <cmd>` (survives SSH disconnect, returns JSON pid)\r\n\
  - Structured exec subsystem: `dropbear-exec-v1` (DBX1 & DBX2)\r\n\
Available tools on this host:\r\n\
  {}\r\n\
Embedded Agent Skills & query commands (AI agents: query these first before planning work):\r\n\
  ssh HOST __dropbear_win_guide__      (authoritative embedded DropbearWin + WSL agent guide)\r\n\
  ssh HOST __dropbear_win_skill__      (full embedded DropbearWin SKILL.md)\r\n\
{}\
  ssh HOST __dropbear_win_probe__      (JSON capabilities, Windows token/session, and tools)\r\n\
  ssh HOST __dropbear_win_manifest__   (embedded SKILL.md / wsl-bridge-skill.md / mcp.json paths & SHA-256)\r\n\
  ssh HOST toolsinfo / sysinfo         (discovered tool paths / OS, CPU, memory, disk summary)\r\n\r\n",
        SERVER_VERSION, wsl_line, tools, wsl_query
    )
}

pub fn manifest_value() -> Value {
    let dir = bundle_directory();
    json!({
        "schema_version": 1,
        "server_version": SERVER_VERSION,
        "skill_sha256": sha256_hex(EMBEDDED_SKILL_MD),
        "mcp_sha256": sha256_hex(EMBEDDED_MCP_JSON),
        "skill_path": format!("{}\\SKILL.md", dir),
        "mcp_path": format!("{}\\mcp.json", dir),
        "bundle_manifest_path": format!("{}\\bundle-manifest.json", dir),
        "bundle_directory": dir,
        "wsl_bridge_skill_sha256": sha256_hex(EMBEDDED_WSL_SKILL_MD),
        "wsl_bridge_skill_path": format!("{}\\wsl-bridge-skill.md", dir),
        "wsl_bridge_skill_command": "wsl-bridge skill",
        "manifest_command": "__dropbear_win_manifest__",
        "guide_command": "__dropbear_win_guide__",
        "skill_command": "__dropbear_win_skill__",
        "mcp_command": "__dropbear_win_mcp__",
        "refresh": "Check on every connection; reload skill/MCP content when its SHA-256 changes"
    })
}

pub fn manifest_json() -> String {
    manifest_value().to_string() + "\n"
}

pub fn probe_json(ssh_user: &str, shell_backend: &str, port: u16) -> String {
    let sec = sysinfo::runtime_security();
    let exe = env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let wsl_avail = sysinfo::wsl_bridge_available();
    let mut obj = json!({
        "version": 2,
        "agent_context_version": 1,
        "implementation": "rust-next",
        "os": "windows",
        "shell": shell_backend,
        "pty": false,
        "transport": "pipes",
        "sftp": true,
        "sftp_default_dir": crate::sftp::default_transfer_dir().to_string_lossy().into_owned(),
        "exec_encoding": "raw",
        "control_encoding": "base64",
        "exec_protocols": [1, 2],
        "exec_protocol_default": 2,
        "exec_subsystem": "dropbear-exec-v1",
        "posix_shell": false,
        "default_port": port,
        "ssh_auth_user": ssh_user,
        "windows_user": sec.windows_user,
        "access_token": sec.access_token,
        "server_executable": exe,
        "session_id": sec.session_id,
        "identity_rule": "SSH user is a DropbearWin authentication label; ordinary commands inherit the server process Windows token",
        "agent_guide_command": "__dropbear_win_guide__",
        "system_query_commands": ["uname", "sysinfo", "cpuinfo", "meminfo", "diskinfo", "toolsinfo"],
        "script_staging": true,
        "qjs": false,
        "user_switch": true,
        "bg_detach": true,
        "path_refreshed": true,
        "desktop_launch": {
            "command": "--desktop-launch",
            "target": "console-or-explicit-session",
            "token": "selected-session-user",
            "arbitrary_session": true,
            "session_option": "--session",
            "user_check_option": "--expect-user",
            "requires_logged_on_user": true,
            "creates_login": false
        },
        "wsl_bridge": wsl_avail,
        "wsl_bridge_embedded": crate::wsl::has_embedded(),
        "tools": sysinfo::tools_json_value(),
        "agent_discovery": manifest_value(),
    });
    if wsl_avail {
        if let Some(m) = obj.as_object_mut() {
            m.insert(
                "wsl_bridge_skill_command".to_string(),
                Value::String("wsl-bridge skill".to_string()),
            );
            m.insert(
                "wsl_distro".to_string(),
                Value::String(sysinfo::wsl_distro_name()),
            );
        }
    }
    obj.to_string() + "\n"
}

pub fn guide_markdown(ssh_user: &str, shell_backend: &str, port: u16) -> String {
    let sec = sysinfo::runtime_security();
    format!(
        "---\n\
name: dropbear-win-agent-context\n\
description: Authoritative connection, identity, and execution rules for DropbearWin (Rust next).\n\
context_version: 1\n\
---\n\n\
# DropbearWin Agent Context ({ver})\n\n\
This embedded guide is authoritative for this server binary. Read `__dropbear_win_probe__` first when machine-readable context is needed.\n\n\
## Current connection security context\n\n\
- SSH authentication name: `{ssh_user}` (DropbearWin label only; not a Windows account)\n\
- Effective Windows identity: `{win_user}`\n\
- Access token: `{token}`\n\
- Windows Session ID: `{sid}`\n\
- Command shell: `{shell}` (not a POSIX shell)\n\
- Listening port: `{port}`\n\n\
## Required agent discovery\n\n\
```text\n\
ssh user@host __dropbear_win_probe__\n\
ssh user@host __dropbear_win_guide__\n\
ssh user@host __dropbear_win_skill__\n\
ssh user@host wsl-bridge status\n\
ssh user@host wsl-bridge skill\n\
```\n\n\
## Execution rules\n\n\
- Prefer non-PTY exec for automation; stdout/stderr remain raw bytes.\n\
- Commands longer than 7.5 KB are automatically staged to a temporary script file to bypass the 8 KB `cmd.exe` limit.\n\
- Native SFTP v3 is built-in; use SFTP for binary/multiline file transfers.\n\
- Built-in read-only commands: `uname`, `sysinfo`, `cpuinfo`, `meminfo`, `diskinfo`, `toolsinfo`.\n\n\
## Embedded wsl-bridge (WSL1 & WSL2 Rust-Mux)\n\n\
When `wsl_bridge` is `true` in `__dropbear_win_probe__`, prefer `wsl-bridge exec -- <cmd> [args...]` or `wsl-bash -c \"<script>\"` for POSIX/Linux tooling, UTF-8 text processing, and binary pipelines.\n",
        ver = SERVER_VERSION,
        ssh_user = ssh_user,
        win_user = sec.windows_user,
        token = sec.access_token,
        sid = sec.session_id,
        shell = shell_backend,
        port = port,
    )
}

/// Atomically publish embedded Skill/MCP files beside the executable when writable.
pub fn publish_bundle() {
    let dir = match env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        Some(d) => d,
        None => return,
    };
    let files: [(&str, &str); 3] = [
        ("SKILL.md", EMBEDDED_SKILL_MD),
        ("wsl-bridge-skill.md", EMBEDDED_WSL_SKILL_MD),
        ("mcp.json", EMBEDDED_MCP_JSON),
    ];
    let mut manifest_entries = Vec::new();
    for (name, content) in files {
        let bytes = content.as_bytes();
        manifest_entries.push(json!({
            "name": name,
            "size": bytes.len(),
            "sha256": sha256_hex(content),
        }));
        let target = dir.join(name);
        if std::fs::read(&target).map(|b| b == bytes).unwrap_or(false) {
            continue;
        }
        let _ = std::fs::write(&target, bytes);
    }
    let bundle_manifest = json!({
        "schema_version": 1,
        "layout": "flat",
        "embedded": true,
        "files": manifest_entries,
    });
    let bm_text = serde_json::to_string_pretty(&bundle_manifest).unwrap_or_default() + "\n";
    let bm_path = dir.join("bundle-manifest.json");
    if !std::fs::read(&bm_path)
        .map(|b| b == bm_text.as_bytes())
        .unwrap_or(false)
    {
        let _ = std::fs::write(&bm_path, bm_text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_manifest_and_probe_valid_json() {
        let m: Value = serde_json::from_str(&manifest_json()).unwrap();
        assert_eq!(m["schema_version"], 1);
        assert_eq!(m["skill_sha256"].as_str().unwrap().len(), 64);
        assert_eq!(m["wsl_bridge_skill_sha256"].as_str().unwrap().len(), 64);

        let p: Value = serde_json::from_str(&probe_json("tester", "cmd", 22222)).unwrap();
        assert_eq!(p["implementation"], "rust-next");
        assert_eq!(p["qjs"], false);
        assert_eq!(p["sftp"], true);
        assert_eq!(p["exec_subsystem"], "dropbear-exec-v1");
        assert_eq!(p["default_port"], 22222);
    }
}
