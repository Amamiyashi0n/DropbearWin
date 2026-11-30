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
    let wsl_cap = if wsl_avail {
        format!(" | wsl-bridge({})/wsl-bash", sysinfo::wsl_distro_name())
    } else {
        String::new()
    };
    let wsl_probe = if wsl_avail {
        " | wsl-bridge status|skill"
    } else {
        ""
    };

    format!(
        "\r\n[DropbearWin {ver}] rust-next | SFTP/SCP(user Temp) | >7.5KB auto-stage(PS/Py/Node/wsl-bash) | qjs | qjs | runas-user | bg | dropbear-exec-v1{wsl_cap}\r\n\
Tools: {tools}\r\n\
Probe: __dropbear_win_probe__ | __dropbear_win_guide__ | __dropbear_win_skill__ | __dropbear_win_manifest__ | sysinfo | toolsinfo{wsl_probe}\r\n",
        ver = SERVER_VERSION,
        wsl_cap = wsl_cap,
        tools = tools,
        wsl_probe = wsl_probe,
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
        "refresh": "Reload when sha256 changes"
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
        "identity_rule": "SSH user is auth label; exec inherits server Windows token",
        "agent_guide_command": "__dropbear_win_guide__",
        "system_query_commands": ["uname", "sysinfo", "cpuinfo", "meminfo", "diskinfo", "toolsinfo"],
        "script_staging": true,
        "qjs": true,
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
    let sftp_dir = crate::sftp::default_transfer_dir();
    format!(
        "# DropbearWin ({ver})\n\
Context: ssh_user=`{ssh_user}` (auth label) | win_user=`{win_user}` | token=`{token}` | session=`{sid}` | shell=`{shell}` | port=`{port}` | sftp_dir=`{sftp_dir}`\n\
Discover: `__dropbear_win_probe__`, `__dropbear_win_manifest__`, `__dropbear_win_skill__`, `wsl-bridge status`, `wsl-bridge skill`\n\
Rules:\n\
- Non-PTY exec returns raw bytes; live HKLM+HKCU PATH refreshed per connection.\n\
- >7.5KB cmds auto-stage natively (PS->BOM .ps1, Py->.py, Node->.js/.mjs, wsl-bash->.sh, else .cmd+chcp 65001).\n\
- Native SFTP v3 & SCP (-O/-r); relative paths default to 3-tier user Temp (logged-on -> Admin -500 -> ephemeral exe\\temp).\n\
- Built-ins: `qjs` (`-e|-p|<file>|-`, QuickJS-NG + `fs/env/hash/stdin`), `runas-user`, `bg`, `dropbear-exec-v1` (DBX1/DBX2), `uname|sysinfo|cpuinfo|meminfo|diskinfo|toolsinfo`.\n\
- When `wsl_bridge=true`, use `wsl-bridge exec -- <cmd>` or `wsl-bash -c \"<cmd>\"` for POSIX/UTF-8/binary tasks.\n",
        ver = SERVER_VERSION,
        ssh_user = ssh_user,
        win_user = sec.windows_user,
        token = sec.access_token,
        sid = sec.session_id,
        shell = shell_backend,
        port = port,
        sftp_dir = sftp_dir.display(),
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
        assert_eq!(p["qjs"], true);
        assert_eq!(p["sftp"], true);
        assert_eq!(p["exec_subsystem"], "dropbear-exec-v1");
        assert_eq!(p["default_port"], 22222);

        let b = agent_banner();
        assert!(b.len() < 600, "banner too verbose: {} bytes", b.len());
        let g = guide_markdown("tester", "cmd", 22222);
        assert!(g.len() < 1100, "guide too verbose: {} bytes", g.len());
    }
}
