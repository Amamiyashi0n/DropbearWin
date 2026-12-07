use crate::sysinfo;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::env;

pub const SERVER_VERSION: &str = concat!("DropbearWin-", env!("CARGO_PKG_VERSION"));
pub const EMBEDDED_SKILL_MD: &str = include_str!("../skills/dropbear-win/SKILL.md");
pub const EMBEDDED_WSL_SKILL_MD: &str =
    include_str!("../vendor/wsl-bridge/skills/wsl-bridge/SKILL.md");
pub const EMBEDDED_MCP_JSON: &str = include_str!("agent-mcp.json");

fn sha256_hex(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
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
        "\r\n[{ver}] rust | SFTP/SCP(-z compressed-stage preferred, user Temp) | >7.5KB auto-stage(PS/Py/Node/wsl-bash) | qjs(script-first) | mcp | runas-user | screenshot | cua | rdp | bg | dropbear-exec-v1{wsl_cap}\r\n\
Tools: {tools}\r\n\
Probe: __dropbear_win_probe__ | __dropbear_win_guide__ | __dropbear_win_skill__ | __dropbear_win_manifest__ | sysinfo | toolsinfo{wsl_probe}\r\n",
        ver = SERVER_VERSION,
        wsl_cap = wsl_cap,
        tools = tools,
        wsl_probe = wsl_probe,
    )
}

pub fn manifest_value() -> Value {
    json!({
        "schema_version": 2,
        "server_version": SERVER_VERSION,
        "embedded": true,
        "storage": "in-binary",
        "skill_sha256": sha256_hex(EMBEDDED_SKILL_MD),
        "mcp_sha256": sha256_hex(EMBEDDED_MCP_JSON),
        "wsl_bridge_skill_sha256": sha256_hex(EMBEDDED_WSL_SKILL_MD),
        "manifest_command": "__dropbear_win_manifest__",
        "guide_command": "__dropbear_win_guide__",
        "skill_command": "__dropbear_win_skill__",
        "mcp_command": "__dropbear_win_mcp__",
        "mcp_serve_command": "__dropbear_win_mcp_serve__",
        "cua_mcp_serve_command": "__dropbear_win_cua_mcp_serve__",
        "mcp_cli": "--mcp",
        "cua_mcp_cli": "--cua-mcp",
        "cua_overlay_cli": "--cua-overlay-daemon",
        "cua_repl_tools": ["js", "js_reset", "js_add_node_module_dir", "turn_ended"],
        "wsl_bridge_skill_command": "wsl-bridge skill",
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
        "implementation": "rust",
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
        "script_preference": "qjs",
        "qjs_subsystem": "qjs",
        "qjs_subsystems": ["qjs", "dropbear-qjs-v1"],
        "user_switch": true,
        "bg_detach": true,
        "path_refreshed": true,
        "desktop_launch": {
            "command": "--desktop-launch",
            "target": "active-or-explicit-session",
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
    if let Some(m) = obj.as_object_mut() {
        m.insert("execution_tiers".to_string(), json!(["qjs", "wsl-bridge", "windows-shell"]));
        match crate::exec::default_token_policy() {
            Ok(policy) => m.insert("default_token_policy".to_string(), Value::String(policy)),
            Err(e) => m.insert("default_token_policy_error".to_string(), Value::String(e)),
        };
        m.insert("system_override".to_string(), Value::String("--system <cmd>".to_string()));
        m.insert("cli_shims".to_string(), json!(["runas-user.exe", "bg.exe", "qjs.exe", "cua.exe", "rdp.exe", "screenshot.exe", "runas-user.cmd", "bg.cmd", "qjs.cmd", "cua.cmd", "rdp.cmd", "cua-repl.cmd", "screenshot.cmd"]));
        m.insert("scp_compressed".to_string(), Value::Bool(true));
        m.insert("scp_compression".to_string(), Value::String("gzip-stage".to_string()));
        m.insert("transfer_preference".to_string(), Value::String("scp -z (compress-to-disk before transfer) / scp -O -C".to_string()));
        m.insert("hot_upgrade".to_string(), Value::Bool(true));
        m.insert("session_screenshot".to_string(), Value::Bool(true));
        m.insert("cua".to_string(), Value::Bool(true));
        m.insert("rdp_bootstrap".to_string(), Value::Bool(true));
        m.insert("rdp_autologon_configured".to_string(), Value::Bool(crate::rdp::has_saved_profile()));
        m.insert("cua_overlay".to_string(), Value::Bool(true));
        m.insert("cua_repl_mcp".to_string(), Value::Bool(true));
        m.insert("cua_actions".to_string(), json!(["sessions", "state", "apps", "windows", "ax", "ax-shot", "focus", "maximize", "minimize", "restore", "close", "screenshot", "move", "click", "drag", "scroll", "paste", "clipboard", "type", "key", "set-value", "secondary", "launch", "browsers", "tabs", "new-tab", "turn-ended"]));
        m.insert("rdp_command".to_string(), Value::String("rdp [status|ensure|suppress|resume|disconnect|save-profile|get-profile|clear-profile] [--user <u>] [--password-stdin] [--size <WxH>]".to_string()));
        m.insert("screenshot_command".to_string(), Value::String("screenshot [--active|--session <id>|--user <u>] [--out <file.png>] [--primary|--region x,y,w,h] [--max-width <px>] [--base64]".to_string()));
        if let Ok(sessions) = crate::win_runas::list_sessions() {
            let arr: Vec<Value> = sessions.into_iter().map(|s| json!({
                "session_id": s.session_id,
                "domain": s.domain,
                "username": s.username,
                "state": s.state,
            })).collect();
            m.insert("logged_on_sessions".to_string(), Value::Array(arr));
        }
    }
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
    let policy = crate::exec::default_token_policy().unwrap_or_else(|e| format!("unavailable: {}", e));
    format!(
        "# DropbearWin ({ver})\n\
Context: ssh_user=`{ssh_user}` | win_user=`{win_user}` | token=`{token}` (policy=`{policy}`, override=`--system <cmd>`) | session=`{sid}` | shell=`{shell}` | port=`{port}` | sftp_dir=`{sftp_dir}`\n\
Discover: `__dropbear_win_probe__`, `__dropbear_win_manifest__`, `__dropbear_win_skill__`, `__dropbear_win_mcp__`\n\
1. **Tier 1: `qjs` / `dropbear_qjs`** — in-process scripting. CLI `-e`, `-p`, file or stdin. `-m` / `.mjs`: ESM, dynamic `import()` and top-level `await`. CJS `require`: `path`, `child_process`, relative `.js`/`.json`, `node_modules`. Import `qjs:std`, `qjs:os`, `qjs:bjson` or expose them with `--std`.\n\
   - `fs`: atomic writes, raw bytes, `open/read/write/seek/fstat/fsync/close`, `walk`/`glob`. `proc`: `exec`, `spawn`, `sessions`, `pid`, `kill`. `env`: `get`, `set`, `unset`, `cwd`, `chdir`.\n\
   - Concurrent `fetch` via WinHTTP, `URL`/`URLSearchParams`, `TextEncoder`/`TextDecoder`, `crypto`, `sleep`, timers. Also `net`, `http`, `hash`, `base64`, `cua`, `sky` (`@oai/sky`), `nodeRepl`.\n\
   - MCP options: `module`, `script`, `std`, `include`, `env`, `memory_limit`, `stack_size`. See `tools/list` or `qjs --help`.\n\
2. **Tier 2: `wsl-bridge` / `dropbear_wsl`** — Linux/POSIX tooling (`git`, `cargo`, pipelines). Check `wsl-bridge status`.\n\
3. **Tier 3: `dropbear_exec` / Windows shell** — Windows-only COM/WMI/SCM and shell commands.\n\
Built-ins & shims: `runas-user`, `bg`, `rdp`, `cua`, `screenshot` (`--format jpeg --include-overlay`), `--mcp`, `--cua-mcp`, `scp -z`.\n",
        ver = SERVER_VERSION,
        ssh_user = ssh_user,
        win_user = sec.windows_user,
        token = sec.access_token,
        policy = policy,
        sid = sec.session_id,
        shell = shell_backend,
        port = port,
        sftp_dir = sftp_dir.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_manifest_and_probe_valid_json() {
        let m: Value = serde_json::from_str(&manifest_json()).unwrap();
        assert_eq!(m["schema_version"], 2);
        assert_eq!(m["embedded"], true);
        assert_eq!(m["storage"], "in-binary");
        assert_eq!(m["skill_sha256"].as_str().unwrap().len(), 64);
        assert_eq!(m["wsl_bridge_skill_sha256"].as_str().unwrap().len(), 64);

        let p: Value = serde_json::from_str(&probe_json("tester", "cmd", 22222)).unwrap();
        assert_eq!(p["implementation"], "rust");
        assert_eq!(p["qjs"], true);
        assert_eq!(p["sftp"], true);
        assert_eq!(p["exec_subsystem"], "dropbear-exec-v1");
        assert_eq!(p["default_port"], 22222);

        let b = agent_banner();
        assert!(b.len() < 600, "banner too verbose: {} bytes", b.len());
        let g = guide_markdown("tester", "cmd", 22222);
        assert!(g.len() < 2200, "guide too verbose: {} bytes", g.len());
    }
}
