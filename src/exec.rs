use crate::{agent, mcp, qjs, scp, sysinfo, win_runas};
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
        "__dropbear_win_mcp_serve__" => {
            let mut rx = stdin_rx;
            // Bridge async SSH channel <-> blocking stdio MCP loop using duplex pipe
            let (tx_in, rx_in) = std::sync::mpsc::channel::<Vec<u8>>();
            let (tx_out, mut rx_out) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();

            let in_task = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    match ev {
                        StdinEvent::Data(b) => {
                            if tx_in.send(b).is_err() {
                                break;
                            }
                        }
                        StdinEvent::Eof => break,
                    }
                }
                drop(tx_in);
            });

            let h_out = handle.clone();
            let out_task = tokio::spawn(async move {
                while let Some(chunk) = rx_out.recv().await {
                    if h_out
                        .data(channel_id, CryptoVec::from_slice(&chunk))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });

            struct ChanReader {
                rx: std::sync::mpsc::Receiver<Vec<u8>>,
                buf: Vec<u8>,
                pos: usize,
            }
            impl std::io::Read for ChanReader {
                fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                    if self.pos >= self.buf.len() {
                        match self.rx.recv() {
                            Ok(next) => {
                                self.buf = next;
                                self.pos = 0;
                            }
                            Err(_) => return Ok(0),
                        }
                    }
                    let n = std::cmp::min(out.len(), self.buf.len() - self.pos);
                    out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                    self.pos += n;
                    Ok(n)
                }
            }

            struct ChanWriter {
                tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
            }
            impl std::io::Write for ChanWriter {
                fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                    self.tx
                        .send(buf.to_vec())
                        .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "channel closed"))?;
                    Ok(buf.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }

            let user_c = ssh_user.clone();
            let exit_code = tokio::task::spawn_blocking(move || {
                let mut reader = std::io::BufReader::new(ChanReader {
                    rx: rx_in,
                    buf: Vec::new(),
                    pos: 0,
                });
                let mut writer = ChanWriter { tx: tx_out };
                match mcp::serve_stdio(&mut reader, &mut writer, &user_c, port) {
                    Ok(()) => 0u32,
                    Err(_) => 1u32,
                }
            })
            .await
            .unwrap_or(1);

            in_task.abort();
            let _ = out_task.await;
            let _ = handle.exit_status_request(channel_id, exit_code).await;
            let _ = handle.eof(channel_id).await;
            let _ = handle.close(channel_id).await;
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

    // 1c. Built-in embedded QuickJS-NG (`qjs -e/-p/<file>/-`, optional `cd [/d] <dir> &&` and trailing `2>&1`)
    if let Some(parsed_res) = try_parse_direct_qjs_command(trimmed) {
        let parsed = match parsed_res {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("{}\n", e);
                let _ = handle
                    .extended_data(channel_id, 1, CryptoVec::from_slice(msg.as_bytes()))
                    .await;
                let _ = handle.exit_status_request(channel_id, 2).await;
                let _ = handle.eof(channel_id).await;
                let _ = handle.close(channel_id).await;
                return;
            }
        };
        let mut stdin_bytes = Vec::new();
        if parsed.read_stdin {
            let mut rx = stdin_rx;
            while let Some(ev) = rx.recv().await {
                match ev {
                    StdinEvent::Data(b) => {
                        if stdin_bytes.len() + b.len() <= 16 * 1024 * 1024 {
                            stdin_bytes.extend_from_slice(&b);
                        }
                    }
                    StdinEvent::Eof => break,
                }
            }
        }
        let env_copy = extra_env.clone();
        let res = tokio::task::spawn_blocking(move || qjs::execute_qjs(&parsed, stdin_bytes, &env_copy))
            .await
            .unwrap_or_else(|_| qjs::QjsOutput {
                stdout: Vec::new(),
                stderr: b"qjs: worker panicked\n".to_vec(),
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

    // 2. Direct wsl-bridge / wsl-bash pass-through & smart interpreter unwrapping for long commands
    let live_path_str = sysinfo::live_path();
    let mut staged_file: Option<PathBuf> = None;
    let mut cmd = if (trimmed == "wsl-bridge"
        || trimmed.starts_with("wsl-bridge ")
        || trimmed == "wsl-bash"
        || trimmed.starts_with("wsl-bash "))
        && sysinfo::find_wsl_bridge_exe().is_some()
    {
        let wb_exe = sysinfo::find_wsl_bridge_exe().unwrap();
        if trimmed.len() > LONG_CMD_THRESHOLD {
            if let Some(unwrapped) = try_unwrap_wsl_bash(trimmed) {
                let lf_body = unwrapped.script_body.replace("\r\n", "\n");
                match stage_temp_script("sh", &lf_body, false) {
                    Ok(p) => {
                        let wsl_path = win_path_to_wsl_path(&p);
                        let mut c = Command::new(&wb_exe);
                        c.arg("bash");
                        c.arg(&wsl_path);
                        if !unwrapped.extra_args.is_empty() {
                            c.args(&unwrapped.extra_args);
                        }
                        staged_file = Some(p);
                        c
                    }
                    Err(e) => {
                        let msg = format!("failed to stage long wsl-bash script: {}\n", e);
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
            }
        } else {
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
        }
    } else if backend == "powershell" {
        if command.len() > LONG_CMD_THRESHOLD {
            match stage_temp_script("ps1", &command, true) {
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
    } else if command.len() > LONG_CMD_THRESHOLD {
        // Smart interpreter unwrapping (Scheme 1): unwrap powershell/pwsh/python/node inline scripts
        // directly to native temp files, completely bypassing cmd.exe's 8,191-char line limit.
        if let Some(unwrapped) = try_unwrap_interpreter_command(trimmed) {
            match stage_temp_script(unwrapped.ext, &unwrapped.script_body, unwrapped.utf8_bom) {
                Ok(p) => {
                    let exe_path = resolve_interpreter_exe(&unwrapped.program, &live_path_str);
                    let mut c = Command::new(exe_path);
                    if !unwrapped.pre_args.is_empty() {
                        c.args(&unwrapped.pre_args);
                    }
                    c.arg(&p);
                    if !unwrapped.extra_args.is_empty() {
                        c.args(&unwrapped.extra_args);
                    }
                    staged_file = Some(p);
                    c
                }
                Err(e) => {
                    let msg = format!("failed to stage long {} script: {}\n", unwrapped.ext, e);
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
            // Fallback: cmd.exe batch file with UTF-8 codepage
            let body = format!("@echo off\r\nchcp 65001 >nul\r\n{}\r\n", command);
            match stage_temp_script("cmd", &body, false) {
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
    };

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", &live_path_str)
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

const LONG_CMD_THRESHOLD: usize = 7500;

#[derive(Debug, PartialEq, Eq)]
struct UnwrappedScript {
    program: String,
    pre_args: Vec<String>,
    ext: &'static str,
    utf8_bom: bool,
    script_body: String,
    extra_args: Vec<String>,
}

/// Split an optional leading `cd [/d] <dir> && <rest>` prefix when `&&` is unquoted.
fn split_leading_cd_and(line: &str) -> Option<(PathBuf, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = line.char_indices().peekable();
    let mut and_pos: Option<usize> = None;

    while let Some((idx, c)) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if let Some(&(_, next)) = chars.peek() {
                    if matches!(next, '"' | '\\') {
                        chars.next();
                    }
                }
            }
        } else {
            match c {
                '\'' => in_single = true,
                '"' => in_double = true,
                '^' => {
                    chars.next();
                }
                '&' => {
                    if let Some(&(_, '&')) = chars.peek() {
                        and_pos = Some(idx);
                        break;
                    }
                    return None;
                }
                '|' | '>' | '<' => return None,
                _ => {}
            }
        }
    }

    let pos = and_pos?;
    let lhs = line[..pos].trim();
    let rhs = line[pos + 2..].trim();
    if lhs.is_empty() || rhs.is_empty() {
        return None;
    }

    let tokens = split_args(lhs);
    if tokens.len() == 2 && (tokens[0].eq_ignore_ascii_case("cd") || tokens[0].eq_ignore_ascii_case("chdir")) {
        Some((PathBuf::from(&tokens[1]), rhs))
    } else if tokens.len() == 3
        && (tokens[0].eq_ignore_ascii_case("cd") || tokens[0].eq_ignore_ascii_case("chdir"))
        && tokens[1].eq_ignore_ascii_case("/d")
    {
        Some((PathBuf::from(&tokens[2]), rhs))
    } else {
        None
    }
}

/// Strip an unquoted trailing `2>&1` redirection if present.
fn strip_trailing_merge_stderr(line: &str) -> (&str, bool) {
    let s = line.trim_end();
    if s.len() <= 4 || !s.ends_with("2>&1") {
        return (s, false);
    }
    let prefix = &s[..s.len() - 4];
    if !prefix.ends_with(' ') && !prefix.ends_with('\t') {
        return (s, false);
    }
    // Verify the trailing `2>&1` is outside quotes
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = prefix.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if matches!(chars.peek(), Some('"') | Some('\\')) {
                    chars.next();
                }
            }
        } else {
            match c {
                '\'' => in_single = true,
                '"' => in_double = true,
                '^' => {
                    chars.next();
                }
                _ => {}
            }
        }
    }
    if in_single || in_double {
        return (s, false);
    }
    (prefix.trim_end(), true)
}

/// Parse a direct in-process `qjs` invocation (with optional leading `cd [/d] <dir> &&`
/// and trailing `2>&1`), bypassing cmd.exe's 8,191-char command line limit.
fn try_parse_direct_qjs_command(trimmed: &str) -> Option<Result<qjs::QjsParsedArgs, String>> {
    let (prefix_cwd, rest) = match split_leading_cd_and(trimmed) {
        Some((dir, r)) => (Some(dir), r),
        None => (None, trimmed),
    };
    if !qjs::is_qjs_command(rest) {
        return None;
    }
    let (qjs_cmd, merge_stderr) = strip_trailing_merge_stderr(rest);
    if has_unquoted_shell_operator(qjs_cmd) {
        return None;
    }
    let parts = split_args(qjs_cmd);
    let qjs_args = if parts.len() > 1 {
        &parts[1..]
    } else {
        &[]
    };
    Some(qjs::parse_qjs_args(qjs_args).map(|mut parsed| {
        if parsed.cwd.is_none() {
            parsed.cwd = prefix_cwd;
        }
        parsed.merge_stderr = merge_stderr;
        parsed
    }))
}

/// Detect unquoted top-level cmd.exe shell operators (`&`, `|`, `>`, `<`).
/// If present, we must NOT unwrap the command away from cmd.exe.
fn has_unquoted_shell_operator(line: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                if matches!(chars.peek(), Some('"') | Some('\\')) {
                    chars.next();
                }
            }
        } else {
            match c {
                '\'' => in_single = true,
                '"' => in_double = true,
                '^' => {
                    chars.next();
                }
                '&' | '|' | '>' | '<' => return true,
                _ => {}
            }
        }
    }
    false
}

/// Tokenize a command line into (unquoted_value, start_byte_offset, end_byte_offset).
fn tokenize_with_spans(line: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut cur = String::new();
        let mut in_single = false;
        let mut in_double = false;
        let mut chars = line[i..].char_indices().peekable();
        let mut consumed = 0usize;
        while let Some((rel, c)) = chars.next() {
            let next_rel = rel + c.len_utf8();
            if in_single {
                if c == '\'' {
                    in_single = false;
                } else {
                    cur.push(c);
                }
                consumed = next_rel;
            } else if in_double {
                if c == '"' {
                    in_double = false;
                } else if c == '\\' {
                    if let Some(&(_, nc)) = chars.peek() {
                        if matches!(nc, '"' | '\\') {
                            let (nrel, nc) = chars.next().unwrap();
                            cur.push(nc);
                            consumed = nrel + nc.len_utf8();
                            continue;
                        }
                    }
                    cur.push(c);
                } else {
                    cur.push(c);
                }
                consumed = next_rel;
            } else {
                match c {
                    '\'' => {
                        in_single = true;
                        consumed = next_rel;
                    }
                    '"' => {
                        in_double = true;
                        consumed = next_rel;
                    }
                    ' ' | '\t' | '\r' | '\n' => {
                        break;
                    }
                    _ => {
                        cur.push(c);
                        consumed = next_rel;
                    }
                }
            }
        }
        i = start + consumed;
        out.push((cur, start, i));
    }
    out
}

fn exe_basename_lower(program: &str) -> String {
    let base = program
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(program);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn try_unwrap_wsl_bash(trimmed: &str) -> Option<UnwrappedScript> {
    if has_unquoted_shell_operator(trimmed) {
        return None;
    }
    let parts = split_args(trimmed);
    if parts.first().map(|s| s.as_str()) != Some("wsl-bash") {
        return None;
    }
    let i = 1usize;
    if i < parts.len() {
        let a = &parts[i];
        if a == "-c" || a == "-lc" {
            let script = parts.get(i + 1)?;
            if script.is_empty() {
                return None;
            }
            let mut extra = Vec::new();
            let mut j = i + 2;
            if parts.get(j).map(|s| s.as_str()) == Some("--") {
                j += 1;
            }
            if j < parts.len() {
                extra.extend_from_slice(&parts[j..]);
            }
            return Some(UnwrappedScript {
                program: "wsl-bash".to_string(),
                pre_args: Vec::new(),
                ext: "sh",
                utf8_bom: false,
                script_body: script.clone(),
                extra_args: extra,
            });
        }
    }
    None
}

/// Scheme 1: Unwrap `powershell`/`pwsh -Command`, `python`/`python3 -c`, and `node -e`
/// into native temp scripts so they execute directly without hitting cmd.exe limits.
fn try_unwrap_interpreter_command(trimmed: &str) -> Option<UnwrappedScript> {
    if has_unquoted_shell_operator(trimmed) {
        return None;
    }
    let tokens = tokenize_with_spans(trimmed);
    if tokens.len() < 3 {
        return None;
    }
    let prog = &tokens[0].0;
    let base = exe_basename_lower(prog);

    match base.as_str() {
        "powershell" | "pwsh" => unwrap_powershell(trimmed, prog, &tokens),
        "python" | "python3" => unwrap_python(prog, &tokens),
        "node" => unwrap_node(prog, &tokens),
        _ => None,
    }
}

fn unwrap_powershell(
    trimmed: &str,
    prog: &str,
    tokens: &[(String, usize, usize)],
) -> Option<UnwrappedScript> {
    let mut pre_args = Vec::new();
    let mut i = 1usize;
    let mut has_ep = false;
    while i < tokens.len() {
        let lower = tokens[i].0.to_ascii_lowercase();
        match lower.as_str() {
            "-noprofile" | "-nop" | "-noninteractive" | "-noni" | "-nologo" | "-nol"
            | "-sta" | "-mta" => {
                pre_args.push(tokens[i].0.clone());
                i += 1;
            }
            "-executionpolicy" | "-ep" => {
                has_ep = true;
                pre_args.push(tokens[i].0.clone());
                i += 1;
                if i < tokens.len() {
                    pre_args.push(tokens[i].0.clone());
                    i += 1;
                }
            }
            "-windowstyle" | "-w" | "-outputformat" | "-of" | "-inputformat" | "-if" => {
                pre_args.push(tokens[i].0.clone());
                i += 1;
                if i < tokens.len() {
                    pre_args.push(tokens[i].0.clone());
                    i += 1;
                }
            }
            "-command" | "-c" => {
                if i + 1 >= tokens.len() {
                    return None;
                }
                // Do not unwrap `-Command -` (reads stdin)
                if tokens.len() == i + 2 && tokens[i + 1].0 == "-" {
                    return None;
                }
                let script_body = if tokens.len() == i + 2 {
                    tokens[i + 1].0.clone()
                } else {
                    trimmed[tokens[i + 1].1..].to_string()
                };
                if script_body.trim().is_empty() {
                    return None;
                }
                if !has_ep {
                    pre_args.push("-ExecutionPolicy".to_string());
                    pre_args.push("Bypass".to_string());
                }
                pre_args.push("-File".to_string());
                return Some(UnwrappedScript {
                    program: prog.to_string(),
                    pre_args,
                    ext: "ps1",
                    utf8_bom: true,
                    script_body,
                    extra_args: Vec::new(),
                });
            }
            _ => return None,
        }
    }
    None
}

fn unwrap_python(prog: &str, tokens: &[(String, usize, usize)]) -> Option<UnwrappedScript> {
    let mut pre_args = Vec::new();
    let mut i = 1usize;
    while i < tokens.len() {
        let a = &tokens[i].0;
        if a == "-c" {
            let script = tokens.get(i + 1)?;
            if script.0.is_empty() {
                return None;
            }
            let extra = tokens[i + 2..].iter().map(|t| t.0.clone()).collect();
            return Some(UnwrappedScript {
                program: prog.to_string(),
                pre_args,
                ext: "py",
                utf8_bom: false,
                script_body: script.0.clone(),
                extra_args: extra,
            });
        } else if matches!(
            a.as_str(),
            "-u" | "-B" | "-E" | "-s" | "-S" | "-I" | "-O" | "-OO" | "-q" | "-P"
        ) {
            pre_args.push(a.clone());
            i += 1;
        } else if matches!(a.as_str(), "-W" | "-X") {
            pre_args.push(a.clone());
            i += 1;
            if i < tokens.len() {
                pre_args.push(tokens[i].0.clone());
                i += 1;
            }
        } else {
            return None;
        }
    }
    None
}

fn unwrap_node(prog: &str, tokens: &[(String, usize, usize)]) -> Option<UnwrappedScript> {
    let mut pre_args = Vec::new();
    let mut is_esm = false;
    let mut i = 1usize;
    while i < tokens.len() {
        let a = &tokens[i].0;
        if a == "-e" || a == "--eval" {
            let script = tokens.get(i + 1)?;
            if script.0.is_empty() {
                return None;
            }
            let extra = tokens[i + 2..].iter().map(|t| t.0.clone()).collect();
            return Some(UnwrappedScript {
                program: prog.to_string(),
                pre_args,
                ext: if is_esm { "mjs" } else { "js" },
                utf8_bom: false,
                script_body: script.0.clone(),
                extra_args: extra,
            });
        } else if a == "--input-type=module" {
            is_esm = true;
            i += 1;
        } else if a == "--input-type" {
            if let Some(val) = tokens.get(i + 1) {
                if val.0 == "module" {
                    is_esm = true;
                }
                i += 2;
            } else {
                return None;
            }
        } else if a.starts_with("--no-") || a.starts_with("--experimental-") {
            pre_args.push(a.clone());
            i += 1;
        } else {
            return None;
        }
    }
    None
}

fn resolve_interpreter_exe(prog: &str, live_path: &str) -> PathBuf {
    let p = PathBuf::from(prog);
    if p.is_absolute() || prog.contains('\\') || prog.contains('/') {
        return p;
    }
    let lower = prog.to_ascii_lowercase();
    if lower == "powershell" || lower == "powershell.exe" {
        let sys_ps = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        if sys_ps.is_file() {
            return sys_ps;
        }
    }
    let candidates: Vec<String> = if lower.ends_with(".exe") {
        vec![prog.to_string()]
    } else if lower == "python3" {
        vec!["python3.exe".to_string(), "python.exe".to_string()]
    } else {
        vec![format!("{}.exe", prog), prog.to_string()]
    };
    for dir in live_path.split(';') {
        let d = dir.trim();
        if d.is_empty() {
            continue;
        }
        for name in &candidates {
            let cand = PathBuf::from(d).join(name);
            if cand.is_file() {
                return cand;
            }
        }
    }
    p
}

fn win_path_to_wsl_path(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let cleaned = s.strip_prefix("//?/").unwrap_or(&s);
    if cleaned.len() >= 2 && cleaned.as_bytes()[0].is_ascii_alphabetic() && cleaned.as_bytes()[1] == b':' {
        let drive = (cleaned.as_bytes()[0] as char).to_ascii_lowercase();
        let rest = &cleaned[2..];
        format!("/mnt/{}{}", drive, rest)
    } else {
        cleaned.to_string()
    }
}

fn stage_temp_script(ext: &str, body: &str, utf8_bom: bool) -> std::io::Result<PathBuf> {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let base_dir = crate::sftp::default_transfer_dir();
    let _ = std::fs::create_dir_all(&base_dir);
    let path = base_dir.join(format!(
        "dropbear-win-stage-{}-{}.{}",
        std::process::id(),
        seq,
        ext
    ));
    if utf8_bom {
        let mut bytes = Vec::with_capacity(3 + body.len());
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        bytes.extend_from_slice(body.as_bytes());
        std::fs::write(&path, &bytes)?;
    } else {
        std::fs::write(&path, body.as_bytes())?;
    }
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

    #[test]
    fn test_unwrap_powershell_command() {
        let u = try_unwrap_interpreter_command(
            r#"powershell -NoProfile -Command "Write-Output \"中文测试\"; $x = 1""#,
        )
        .unwrap();
        assert_eq!(u.ext, "ps1");
        assert!(u.utf8_bom);
        assert_eq!(
            u.pre_args,
            vec!["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]
        );
        assert_eq!(u.script_body, r#"Write-Output "中文测试"; $x = 1"#);

        // Must NOT unwrap `-Command -` (reads stdin)
        assert!(try_unwrap_interpreter_command("powershell -NoProfile -Command -").is_none());

        // Must NOT unwrap compound cmd.exe commands with top-level &&
        assert!(try_unwrap_interpreter_command(
            r#"powershell -NoProfile -Command "echo 1" && echo 2"#
        )
        .is_none());
    }

    #[test]
    fn test_unwrap_python_and_node() {
        let py = try_unwrap_interpreter_command(
            r#"C:\Python314\python.exe -u -c "import sys; print(sys.argv[1])" hello_arg"#,
        )
        .unwrap();
        assert_eq!(py.ext, "py");
        assert!(!py.utf8_bom);
        assert_eq!(py.pre_args, vec!["-u"]);
        assert_eq!(py.script_body, "import sys; print(sys.argv[1])");
        assert_eq!(py.extra_args, vec!["hello_arg"]);

        let js = try_unwrap_interpreter_command(
            r#"node --input-type=module -e "console.log('esm_ok')""#,
        )
        .unwrap();
        assert_eq!(js.ext, "mjs");
        assert_eq!(js.script_body, "console.log('esm_ok')");

        // Must NOT unwrap `node -p` (auto-print semantics differ from file execution)
        assert!(try_unwrap_interpreter_command(r#"node -p "1 + 2""#).is_none());
    }

    #[test]
    fn test_unwrap_wsl_bash_and_path_conv() {
        let w = try_unwrap_wsl_bash(r#"wsl-bash -c "echo 'hello && world'""#).unwrap();
        assert_eq!(w.ext, "sh");
        assert_eq!(w.script_body, "echo 'hello && world'");

        assert_eq!(
            win_path_to_wsl_path(std::path::Path::new(
                r"C:\Users\Amamiya\AppData\Local\Temp\stage.sh"
            )),
            "/mnt/c/Users/Amamiya/AppData/Local/Temp/stage.sh"
        );
    }

    #[test]
    fn test_direct_qjs_cd_and_merge_stderr_bypass_8kb() {
        let pad = "Z".repeat(16000);
        let cmd = format!(
            r#"cd /d "C:\Windows\Temp" && qjs -e "const s='{}'; print(s.length);" 2>&1"#,
            pad
        );
        let parsed = try_parse_direct_qjs_command(&cmd).unwrap().unwrap();
        assert_eq!(parsed.cwd, Some(PathBuf::from(r"C:\Windows\Temp")));
        assert!(parsed.merge_stderr);
        match parsed.source {
            qjs::QjsSource::Eval { code, print_result } => {
                assert!(!print_result);
                assert!(code.len() > 16000);
            }
            _ => panic!("expected Eval source"),
        }

        // Plain cd + qjs -
        let p2 = try_parse_direct_qjs_command(r#"cd C:\Temp && qjs - arg1"#).unwrap().unwrap();
        assert_eq!(p2.cwd, Some(PathBuf::from(r"C:\Temp")));
        assert!(!p2.merge_stderr);
        assert!(p2.read_stdin);
        assert_eq!(p2.script_args, vec!["arg1"]);

        // Must NOT hijack real shell pipes or redirections
        assert!(try_parse_direct_qjs_command(r#"qjs -e "print(1)" | findstr 1"#).is_none());
        assert!(try_parse_direct_qjs_command(r#"qjs -e "print(1)" > out.txt"#).is_none());
        assert!(try_parse_direct_qjs_command(r#"cd C:\Temp && qjs -e "print(1)" && echo done"#).is_none());
    }
}
