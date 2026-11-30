use crate::{agent, scp, sysinfo, win_runas};
use russh::server::Handle;
use russh::{ChannelId, CryptoVec};
use std::collections::HashMap;
use std::env;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn shell_backend() -> String {
    match env::var("DROPBEAR_WIN_SHELL")
        .unwrap_or_else(|_| "cmd".to_string())
        .to_ascii_lowercase()
        .as_str()
    {
        "powershell" => "powershell".to_string(),
        _ => "cmd".to_string(),
    }
}

pub enum StdinEvent {
    Data(Vec<u8>),
    Eof,
}

async fn send_static_response(
    channel_id: ChannelId,
    handle: &Handle,
    stdout_bytes: &[u8],
    exit_code: u32,
) {
    for chunk in stdout_bytes.chunks(32768) {
        if handle
            .data(channel_id, CryptoVec::from_slice(chunk))
            .await
            .is_err()
        {
            break;
        }
    }
    let _ = handle.exit_status_request(channel_id, exit_code).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

/// Minimal POSIX-like argv splitter for direct `wsl-bridge` / `wsl-bash` dispatch.
fn split_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '\'' => {
                    in_single = true;
                    has_token = true;
                }
                '"' => {
                    in_double = true;
                    has_token = true;
                }
                ' ' | '\t' | '\r' | '\n' => {
                    if has_token {
                        args.push(std::mem::take(&mut cur));
                        has_token = false;
                    }
                }
                _ => {
                    cur.push(c);
                    has_token = true;
                }
            }
        }
    }
    if has_token {
        args.push(cur);
    }
    args
}

fn is_runas_user_command(trimmed: &str) -> bool {
    trimmed == "runas-user" || trimmed.starts_with("runas-user ")
}

pub async fn run_exec(
    channel_id: ChannelId,
    handle: Handle,
    ssh_user: String,
    port: u16,
    command: String,
    extra_env: HashMap<String, String>,
    stdin_rx: mpsc::Receiver<StdinEvent>,
) {
    let trimmed = command.trim();
    let backend = shell_backend();

    // 1. Built-in agent & read-only system commands
    match trimmed {
        "__dropbear_win_probe__" => {
            let out = agent::probe_json(&ssh_user, &backend, port);
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "__dropbear_win_guide__" => {
            let out = agent::guide_markdown(&ssh_user, &backend, port);
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "__dropbear_win_skill__" => {
            send_static_response(channel_id, &handle, agent::EMBEDDED_SKILL_MD.as_bytes(), 0).await;
            return;
        }
        "__dropbear_win_mcp__" => {
            send_static_response(channel_id, &handle, agent::EMBEDDED_MCP_JSON.as_bytes(), 0).await;
            return;
        }
        "__dropbear_win_manifest__" => {
            let out = agent::manifest_json();
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "uname" | "uname -a" | "uname -s" => {
            let out = sysinfo::uname_output();
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "sysinfo" => {
            let out = sysinfo::sysinfo_output();
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "cpuinfo" => {
            let out = sysinfo::cpuinfo_output();
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "meminfo" => {
            let out = sysinfo::meminfo_output();
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "diskinfo" => {
            let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"));
            let out = sysinfo::diskinfo_output(&cwd);
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        "toolsinfo" => {
            let out = sysinfo::toolsinfo_json();
            send_static_response(channel_id, &handle, out.as_bytes(), 0).await;
            return;
        }
        _ => {}
    }

    // 1a. Built-in legacy SCP (`scp -t` / `scp -f`)
    if scp::is_scp_command(trimmed) {
        scp::run_scp(channel_id, handle, trimmed.to_string(), stdin_rx).await;
        return;
    }

    // 1b. Built-in `runas-user` and `bg` commands
    if is_runas_user_command(trimmed) {
        let cmd_owned = trimmed.to_string();
        let res = tokio::task::spawn_blocking(move || win_runas::run_runas_command(&cmd_owned))
            .await
            .unwrap_or_else(|_| win_runas::RunasOutput {
                stdout: Vec::new(),
                stderr: b"runas-user: worker panicked\n".to_vec(),
                exit_code: 1,
            });
        for chunk in res.stdout.chunks(32768) {
            if handle.data(channel_id, CryptoVec::from_slice(chunk)).await.is_err() {
                break;
            }
        }
        for chunk in res.stderr.chunks(32768) {
            if handle.extended_data(channel_id, 1, CryptoVec::from_slice(chunk)).await.is_err() {
                break;
            }
        }
        let _ = handle.exit_status_request(channel_id, res.exit_code).await;
        let _ = handle.eof(channel_id).await;
        let _ = handle.close(channel_id).await;
        return;
    }
    if trimmed == "bg" || trimmed.starts_with("bg ") {
        let cmd_owned = trimmed.to_string();
        let res = tokio::task::spawn_blocking(move || win_runas::run_bg_command(&cmd_owned))
            .await
            .unwrap_or_else(|_| win_runas::RunasOutput {
                stdout: Vec::new(),
                stderr: b"bg: worker panicked\n".to_vec(),
                exit_code: 1,
            });
        for chunk in res.stdout.chunks(32768) {
            if handle.data(channel_id, CryptoVec::from_slice(chunk)).await.is_err() {
                break;
            }
        }
        for chunk in res.stderr.chunks(32768) {
            if handle.extended_data(channel_id, 1, CryptoVec::from_slice(chunk)).await.is_err() {
                break;
            }
        }
        let _ = handle.exit_status_request(channel_id, res.exit_code).await;
        let _ = handle.eof(channel_id).await;
        let _ = handle.close(channel_id).await;
        return;
    }

    // 2. Direct wsl-bridge / wsl-bash pass-through (bypasses cmd.exe)
    let mut staged_file: Option<PathBuf> = None;
    let mut cmd = if (trimmed == "wsl-bridge"
        || trimmed.starts_with("wsl-bridge ")
        || trimmed == "wsl-bash"
        || trimmed.starts_with("wsl-bash "))
        && sysinfo::find_wsl_bridge_exe().is_some()
    {
        let wb_exe = sysinfo::find_wsl_bridge_exe().unwrap();
        let parts = split_args(trimmed);
        let mut c = Command::new(wb_exe);
        if parts.first().map(|s| s.as_str()) == Some("wsl-bash") {
            c.arg("bash");
            if parts.len() > 1 {
                c.args(&parts[1..]);
            }
        } else if parts.len() > 1 {
            c.args(&parts[1..]);
        }
        c
    } else if backend == "powershell" {
        if command.len() > 7500 {
            match stage_temp_script("ps1", &command) {
                Ok(p) => {
                    let mut c = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
                    c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
                    c.arg(&p);
                    staged_file = Some(p);
                    c
                }
                Err(e) => {
                    let msg = format!("failed to stage long powershell script: {}\n", e);
                    let _ = handle
                        .extended_data(channel_id, 1, CryptoVec::from_slice(msg.as_bytes()))
                        .await;
                    let _ = handle.exit_status_request(channel_id, 1).await;
                    let _ = handle.eof(channel_id).await;
                    let _ = handle.close(channel_id).await;
                    return;
                }
            }
        } else {
            let mut c = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
            c.args(["-NoProfile", "-Command", &command]);
            c
        }
    } else {
        // Default: cmd.exe with auto-staging for >7.5KB commands
        if command.len() > 7500 {
            let body = format!("@echo off\r\n{}\r\n", command);
            match stage_temp_script("cmd", &body) {
                Ok(p) => {
                    let mut c = Command::new(r"C:\Windows\System32\cmd.exe");
                    c.args(["/d", "/c"]);
                    c.arg(&p);
                    staged_file = Some(p);
                    c
                }
                Err(e) => {
                    let msg = format!("failed to stage long cmd script: {}\n", e);
                    let _ = handle
                        .extended_data(channel_id, 1, CryptoVec::from_slice(msg.as_bytes()))
                        .await;
                    let _ = handle.exit_status_request(channel_id, 1).await;
                    let _ = handle.eof(channel_id).await;
                    let _ = handle.close(channel_id).await;
                    return;
                }
            }
        } else {
            let mut c = Command::new(r"C:\Windows\System32\cmd.exe");
            #[cfg(windows)]
            {
                // Preserve exact cmd.exe quoting via raw_arg
                c.arg("/d").arg("/c").raw_arg(&command);
            }
            #[cfg(not(windows))]
            {
                c.args(["/d", "/c", &command]);
            }
            c
        }
    };

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", sysinfo::live_path())
        .env("USER", &ssh_user);

    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if let Some(p) = staged_file {
                let _ = std::fs::remove_file(p);
            }
            let msg = format!("failed to spawn command: {}\n", e);
            let _ = handle
                .extended_data(channel_id, 1, CryptoVec::from_slice(msg.as_bytes()))
                .await;
            let _ = handle.exit_status_request(channel_id, 127).await;
            let _ = handle.eof(channel_id).await;
            let _ = handle.close(channel_id).await;
            return;
        }
    };

    let child_stdin = child.stdin.take();
    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let in_task = tokio::spawn(async move {
        let mut rx = stdin_rx;
        let mut sin = child_stdin;
        while let Some(ev) = rx.recv().await {
            match ev {
                StdinEvent::Data(bytes) => {
                    if let Some(ref mut w) = sin {
                        if w.write_all(&bytes).await.is_err() {
                            sin = None;
                        } else {
                            let _ = w.flush().await;
                        }
                    }
                }
                StdinEvent::Eof => {
                    sin = None;
                    break;
                }
            }
        }
        drop(sin);
    });

    let h_out = handle.clone();
    let out_task = tokio::spawn(async move {
        if let Some(mut r) = child_stdout {
            let mut buf = vec![0u8; 32768];
            loop {
                match r.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if h_out
                            .data(channel_id, CryptoVec::from_slice(&buf[..n]))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    });

    let h_err = handle.clone();
    let err_task = tokio::spawn(async move {
        if let Some(mut r) = child_stderr {
            let mut buf = vec![0u8; 32768];
            loop {
                match r.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if h_err
                            .extended_data(channel_id, 1, CryptoVec::from_slice(&buf[..n]))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    });

    let exit_code = match child.wait().await {
        Ok(status) => status.code().unwrap_or(1) as u32,
        Err(_) => 1,
    };

    let _ = out_task.await;
    let _ = err_task.await;
    in_task.abort();

    if let Some(p) = staged_file {
        let _ = std::fs::remove_file(p);
    }

    let _ = handle.exit_status_request(channel_id, exit_code).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

fn stage_temp_script(ext: &str, body: &str) -> std::io::Result<PathBuf> {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = env::temp_dir().join(format!(
        "dropbear-win-stage-{}-{}.{}",
        std::process::id(),
        seq,
        ext
    ));
    std::fs::write(&path, body.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_args_quotes_and_utf8() {
        let args = split_args(r#"wsl-bash -c "echo 'hello 中文' && pwd""#);
        assert_eq!(args, vec!["wsl-bash", "-c", "echo 'hello 中文' && pwd"]);
    }

    #[test]
    fn test_runas_user_dispatch() {
        assert!(is_runas_user_command("runas-user"));
        assert!(is_runas_user_command("runas-user --list"));
        assert!(is_runas_user_command("runas-user --active whoami"));
        assert!(!is_runas_user_command("runas-user2"));
        assert!(!is_runas_user_command("echo runas-user"));
    }
}
