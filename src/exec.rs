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

    // 1c. Built-in embedded QuickJS-NG (`qjs` — zero cmd.exe, native in-process pipes/chains/redirections)
    if command_contains_qjs(trimmed) {
        let mut stdin_bytes = Vec::new();
        if qjs_command_needs_ssh_stdin(trimmed) {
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
        let cmd_owned = trimmed.to_string();
        let env_copy = extra_env.clone();
        let res = tokio::task::spawn_blocking(move || {
            try_execute_qjs_chain_sync(&cmd_owned, stdin_bytes, &env_copy).unwrap_or_else(|| {
                qjs::QjsOutput {
                    stdout: Vec::new(),
                    stderr: b"qjs: failed to dispatch command\n".to_vec(),
                    exit_code: 1,
                }
            })
        })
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
            if handle
                .extended_data(channel_id, 1, CryptoVec::from_slice(chunk))
                .await
                .is_err()
            {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainOp {
    First,
    And,
    Or,
    Seq,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct QjsIoRedirect {
    stdin_file: Option<String>,
    stdout_file: Option<(String, bool)>,
    stderr_file: Option<(String, bool)>,
    merge_stderr_to_stdout: bool,
    merge_stdout_to_stderr: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct DirectQjsStage {
    parsed: qjs::QjsParsedArgs,
    io: QjsIoRedirect,
    inline_env: Vec<(String, String)>,
}

fn is_null_device(path: &str) -> bool {
    path.eq_ignore_ascii_case("nul")
        || path.eq_ignore_ascii_case("nul:")
        || path.eq_ignore_ascii_case("\\.\nul")
        || path == "/dev/null"
}

fn write_or_append_file(path: &std::path::Path, data: &[u8], append: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true);
    if append {
        opts.append(true);
    } else {
        opts.truncate(true);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)
}

/// Split a command line on top-level unquoted `&&`, `||`, and `;`.
/// Does NOT split on `2>&1`, `1>&2`, `&>`, `&>>`, or single `|`.
fn split_shell_chain(line: &str) -> Vec<(ChainOp, String)> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut seg_start = 0usize;
    let mut next_op = ChainOp::First;
    let mut in_single = false;
    let mut in_double = false;

    while i < n {
        let (byte_idx, c) = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
                i += 1;
            } else if c == '\\' && i + 1 < n && matches!(chars[i + 1].1, '"' | '\\') {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        match c {
            '\'' => {
                in_single = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                i += 1;
            }
            '^' => {
                i += if i + 1 < n { 2 } else { 1 };
            }
            '&' if i + 1 < n && chars[i + 1].1 == '&' => {
                let seg = line[seg_start..byte_idx].trim();
                if !seg.is_empty() {
                    out.push((next_op, seg.to_string()));
                }
                next_op = ChainOp::And;
                seg_start = if i + 2 < n { chars[i + 2].0 } else { line.len() };
                i += 2;
            }
            '|' if i + 1 < n && chars[i + 1].1 == '|' => {
                let seg = line[seg_start..byte_idx].trim();
                if !seg.is_empty() {
                    out.push((next_op, seg.to_string()));
                }
                next_op = ChainOp::Or;
                seg_start = if i + 2 < n { chars[i + 2].0 } else { line.len() };
                i += 2;
            }
            ';' => {
                let seg = line[seg_start..byte_idx].trim();
                if !seg.is_empty() {
                    out.push((next_op, seg.to_string()));
                }
                next_op = ChainOp::Seq;
                seg_start = if i + 1 < n { chars[i + 1].0 } else { line.len() };
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let tail = line[seg_start..].trim();
    if !tail.is_empty() {
        out.push((next_op, tail.to_string()));
    }
    out
}

/// Split a single chain segment on top-level unquoted single `|` (not `||`).
fn split_shell_pipeline(segment: &str) -> Vec<String> {
    let mut stages = Vec::new();
    let chars: Vec<(usize, char)> = segment.char_indices().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < n {
        let (byte_idx, c) = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
                i += 1;
            } else if c == '\\' && i + 1 < n && matches!(chars[i + 1].1, '"' | '\\') {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                i += 1;
            }
            '^' => {
                i += if i + 1 < n { 2 } else { 1 };
            }
            '|' => {
                let st = segment[start..byte_idx].trim();
                if !st.is_empty() {
                    stages.push(st.to_string());
                }
                start = if i + 1 < n { chars[i + 1].0 } else { segment.len() };
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let tail = segment[start..].trim();
    if !tail.is_empty() {
        stages.push(tail.to_string());
    }
    stages
}

fn is_valid_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Strip leading `K=V` assignments (e.g. `FOO=bar BAR="a b" qjs -e ...`).
fn strip_leading_env_assignments(stage: &str) -> (Vec<(String, String)>, &str) {
    let mut envs = Vec::new();
    let mut rest = stage.trim_start();
    loop {
        let bytes = rest.as_bytes();
        let mut i = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        while i < bytes.len() {
            let b = bytes[i];
            if in_single {
                if b == b'\'' {
                    in_single = false;
                }
                i += 1;
            } else if in_double {
                if b == b'"' {
                    in_double = false;
                    i += 1;
                } else if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            } else if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                break;
            } else {
                if b == b'\'' {
                    in_single = true;
                } else if b == b'"' {
                    in_double = true;
                }
                i += 1;
            }
        }
        let tok_raw = &rest[..i];
        if let Some(eq) = tok_raw.find('=') {
            let key = &tok_raw[..eq];
            if is_valid_env_name(key) {
                let val_parts = split_args(&tok_raw[eq + 1..]);
                let val = val_parts.into_iter().next().unwrap_or_default();
                envs.push((key.to_string(), val));
                rest = rest[i..].trim_start();
                continue;
            }
        }
        break;
    }
    (envs, rest)
}

fn parse_cd_stage(stage: &str) -> Option<PathBuf> {
    let tokens = split_args(stage);
    if tokens.len() == 2
        && (tokens[0].eq_ignore_ascii_case("cd") || tokens[0].eq_ignore_ascii_case("chdir"))
    {
        Some(PathBuf::from(&tokens[1]))
    } else if tokens.len() == 3
        && (tokens[0].eq_ignore_ascii_case("cd") || tokens[0].eq_ignore_ascii_case("chdir"))
        && tokens[1].eq_ignore_ascii_case("/d")
    {
        Some(PathBuf::from(&tokens[2]))
    } else {
        None
    }
}

fn parse_set_or_export_stage(stage: &str) -> Option<(String, String)> {
    let s = stage.trim();
    let lower = s.to_ascii_lowercase();
    let rhs = if let Some(r) = lower.strip_prefix("set ") {
        let _ = r;
        s[4..].trim()
    } else if let Some(r) = lower.strip_prefix("export ") {
        let _ = r;
        s[7..].trim()
    } else {
        return None;
    };
    if rhs.is_empty() {
        return None;
    }
    // Support `set "K=V"` (cmd.exe syntax) or `set K=V` / `export K="V"`
    let unquoted_whole = if rhs.starts_with('"') && rhs.ends_with('"') && rhs.len() >= 2 {
        &rhs[1..rhs.len() - 1]
    } else {
        rhs
    };
    let eq = unquoted_whole.find('=')?;
    let key = unquoted_whole[..eq].trim();
    if !is_valid_env_name(key) {
        return None;
    }
    let val_raw = &unquoted_whole[eq + 1..];
    let val = if val_raw.starts_with('"') && val_raw.ends_with('"') && val_raw.len() >= 2 {
        val_raw[1..val_raw.len() - 1].to_string()
    } else if val_raw.starts_with('\'') && val_raw.ends_with('\'') && val_raw.len() >= 2 {
        val_raw[1..val_raw.len() - 1].to_string()
    } else {
        val_raw.to_string()
    };
    Some((key.to_string(), val))
}

#[derive(Debug, PartialEq, Eq)]
enum ShellToken {
    Word(String),
    Redir(&'static str),
}

fn tokenize_qjs_stage(line: &str) -> Option<Vec<ShellToken>> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut has_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut i = 0usize;

    let flush_word = |tokens: &mut Vec<ShellToken>, cur: &mut String, has_token: &mut bool| {
        if *has_token {
            tokens.push(ShellToken::Word(std::mem::take(cur)));
            *has_token = false;
        }
    };

    while i < n {
        let c = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
                i += 1;
            } else if c == '\\' && i + 1 < n && matches!(chars[i + 1], '"' | '\\' | '$' | '`') {
                cur.push(chars[i + 1]);
                i += 2;
            } else {
                cur.push(c);
                i += 1;
            }
            continue;
        }

        match c {
            '\'' => {
                in_single = true;
                has_token = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                has_token = true;
                i += 1;
            }
            ' ' | '\t' | '\r' | '\n' => {
                flush_word(&mut tokens, &mut cur, &mut has_token);
                i += 1;
            }
            '|' | ';' | '(' | ')' => return None,
            '&' => {
                if i + 2 < n && chars[i + 1] == '>' && chars[i + 2] == '>' {
                    flush_word(&mut tokens, &mut cur, &mut has_token);
                    tokens.push(ShellToken::Redir("&>>"));
                    i += 3;
                } else if i + 1 < n && chars[i + 1] == '>' {
                    flush_word(&mut tokens, &mut cur, &mut has_token);
                    tokens.push(ShellToken::Redir("&>"));
                    i += 2;
                } else {
                    return None;
                }
            }
            '>' => {
                let fd_prefix = if has_token && cur.len() == 1 && matches!(cur.as_str(), "1" | "2") {
                    let fd = cur.clone();
                    cur.clear();
                    has_token = false;
                    Some(fd)
                } else {
                    flush_word(&mut tokens, &mut cur, &mut has_token);
                    None
                };
                if fd_prefix.as_deref() == Some("2")
                    && i + 2 < n
                    && chars[i + 1] == '&'
                    && chars[i + 2] == '1'
                    && (i + 3 == n || matches!(chars[i + 3], ' ' | '\t' | '\r' | '\n' | '>' | '<'))
                {
                    tokens.push(ShellToken::Redir("2>&1"));
                    i += 3;
                } else if fd_prefix.as_deref() == Some("1")
                    && i + 2 < n
                    && chars[i + 1] == '&'
                    && chars[i + 2] == '2'
                    && (i + 3 == n || matches!(chars[i + 3], ' ' | '\t' | '\r' | '\n' | '>' | '<'))
                {
                    tokens.push(ShellToken::Redir("1>&2"));
                    i += 3;
                } else if i + 1 < n && chars[i + 1] == '>' {
                    let op = match fd_prefix.as_deref() {
                        Some("2") => "2>>",
                        _ => ">>",
                    };
                    tokens.push(ShellToken::Redir(op));
                    i += 2;
                } else {
                    let op = match fd_prefix.as_deref() {
                        Some("2") => "2>",
                        _ => ">",
                    };
                    tokens.push(ShellToken::Redir(op));
                    i += 1;
                }
            }
            '<' => {
                if has_token && cur == "0" {
                    cur.clear();
                    has_token = false;
                } else {
                    flush_word(&mut tokens, &mut cur, &mut has_token);
                }
                if i + 1 < n && chars[i + 1] == '<' {
                    return None;
                }
                tokens.push(ShellToken::Redir("<"));
                i += 1;
            }
            _ => {
                cur.push(c);
                has_token = true;
                i += 1;
            }
        }
    }
    flush_word(&mut tokens, &mut cur, &mut has_token);
    Some(tokens)
}

fn parse_qjs_stage(stage: &str) -> Option<Result<DirectQjsStage, String>> {
    let (inline_env, rest) = strip_leading_env_assignments(stage);
    if !qjs::is_qjs_command(rest) {
        return None;
    }
    let tokens = match tokenize_qjs_stage(rest) {
        Some(t) => t,
        None => return Some(Err("qjs: unsupported shell operator in qjs stage".to_string())),
    };
    let mut words: Vec<String> = Vec::new();
    let mut io = QjsIoRedirect::default();
    let mut idx = 0usize;

    while idx < tokens.len() {
        match &tokens[idx] {
            ShellToken::Word(w) => {
                words.push(w.clone());
                idx += 1;
            }
            ShellToken::Redir(op) => match *op {
                "2>&1" => {
                    io.merge_stderr_to_stdout = true;
                    idx += 1;
                }
                "1>&2" => {
                    io.merge_stdout_to_stderr = true;
                    idx += 1;
                }
                "<" | ">" | ">>" | "2>" | "2>>" | "&>" | "&>>" => {
                    let target = match tokens.get(idx + 1) {
                        Some(ShellToken::Word(p)) => p.clone(),
                        _ => return Some(Err(format!("qjs: missing filename after '{}'", op))),
                    };
                    match *op {
                        "<" => io.stdin_file = Some(target),
                        ">" => io.stdout_file = Some((target, false)),
                        ">>" => io.stdout_file = Some((target, true)),
                        "2>" => io.stderr_file = Some((target, false)),
                        "2>>" => io.stderr_file = Some((target, true)),
                        "&>" => {
                            io.merge_stderr_to_stdout = true;
                            io.stdout_file = Some((target, false));
                        }
                        "&>>" => {
                            io.merge_stderr_to_stdout = true;
                            io.stdout_file = Some((target, true));
                        }
                        _ => {}
                    }
                    idx += 2;
                }
                _ => return Some(Err(format!("qjs: unsupported redirection '{}'", op))),
            },
        }
    }

    if words.is_empty() || !qjs::is_qjs_program(&words[0]) {
        return None;
    }
    let qjs_args = &words[1..];
    Some(qjs::parse_qjs_args(qjs_args).map(|mut parsed| {
        if io.merge_stderr_to_stdout {
            parsed.merge_stderr = true;
        }
        DirectQjsStage {
            parsed,
            io,
            inline_env,
        }
    }))
}

pub fn command_contains_qjs(trimmed: &str) -> bool {
    let segments = split_shell_chain(trimmed);
    for (_, seg) in &segments {
        for stage in split_shell_pipeline(seg) {
            let (_, rest) = strip_leading_env_assignments(&stage);
            if qjs::is_qjs_command(rest) {
                return true;
            }
        }
    }
    false
}

pub fn qjs_command_needs_ssh_stdin(trimmed: &str) -> bool {
    let segments = split_shell_chain(trimmed);
    for (_, seg) in &segments {
        let stages = split_shell_pipeline(seg);
        if let Some(first_stage) = stages.first() {
            if let Some(Ok(parsed_stage)) = parse_qjs_stage(first_stage) {
                if parsed_stage.parsed.read_stdin && parsed_stage.io.stdin_file.is_none() {
                    return true;
                }
            }
        }
    }
    false
}

fn run_external_stage_sync(
    stage: &str,
    cwd: &std::path::Path,
    env_vars: &HashMap<String, String>,
    stdin_data: Vec<u8>,
) -> qjs::QjsOutput {
    use std::io::Write;
    let (inline_env, rest) = strip_leading_env_assignments(stage);
    let mut cmd = {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new(r"C:\Windows\System32\cmd.exe");
            c.arg("/d").arg("/c").raw_arg(rest);
            c.creation_flags(0x0800_0000);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = std::process::Command::new("/bin/sh");
            c.args(["-c", rest]);
            c
        }
    };
    cmd.current_dir(cwd)
        .stdin(if stdin_data.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", sysinfo::live_path());
    for (k, v) in env_vars {
        cmd.env(k, v);
    }
    for (k, v) in inline_env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return qjs::QjsOutput {
                stdout: Vec::new(),
                stderr: format!("exec stage failed: {}\n", e).into_bytes(),
                exit_code: 1,
            };
        }
    };
    if !stdin_data.is_empty() {
        if let Some(mut sin) = child.stdin.take() {
            std::thread::spawn(move || {
                let _ = sin.write_all(&stdin_data);
            });
        }
    }
    match child.wait_with_output() {
        Ok(out) => qjs::QjsOutput {
            stdout: out.stdout,
            stderr: out.stderr,
            exit_code: out.status.code().unwrap_or(1) as u32,
        },
        Err(e) => qjs::QjsOutput {
            stdout: Vec::new(),
            stderr: format!("exec stage wait failed: {}\n", e).into_bytes(),
            exit_code: 1,
        },
    }
}

fn run_qjs_stage_sync(
    mut stage: DirectQjsStage,
    cwd: &std::path::Path,
    env_vars: &HashMap<String, String>,
    pipe_stdin: Option<Vec<u8>>,
) -> qjs::QjsOutput {
    if stage.parsed.cwd.is_none() {
        stage.parsed.cwd = Some(cwd.to_path_buf());
    }
    let eff_cwd = stage.parsed.cwd.clone().unwrap_or_else(|| cwd.to_path_buf());

    let mut stage_env = env_vars.clone();
    for (k, v) in stage.inline_env {
        stage_env.insert(k, v);
    }

    let stdin_bytes = if let Some(ref in_path) = stage.io.stdin_file {
        stage.parsed.read_stdin = true;
        if is_null_device(in_path) {
            Vec::new()
        } else {
            let full_in = qjs::resolve_path(&eff_cwd, in_path);
            match std::fs::read(&full_in) {
                Ok(b) => b,
                Err(e) => {
                    return qjs::QjsOutput {
                        stdout: Vec::new(),
                        stderr: format!("qjs: cannot open input '{}': {}\n", in_path, e)
                            .into_bytes(),
                        exit_code: 1,
                    };
                }
            }
        }
    } else if let Some(p_in) = pipe_stdin {
        stage.parsed.read_stdin = true;
        p_in
    } else {
        Vec::new()
    };

    let mut res = qjs::execute_qjs(&stage.parsed, stdin_bytes, &stage_env);

    if stage.io.merge_stdout_to_stderr && !stage.io.merge_stderr_to_stdout {
        res.stderr.extend_from_slice(&res.stdout);
        res.stdout.clear();
    }

    let mut io_err = String::new();
    if let Some((ref out_path, append)) = stage.io.stdout_file {
        if !is_null_device(out_path) {
            let full_out = qjs::resolve_path(&eff_cwd, out_path);
            if let Err(e) = write_or_append_file(&full_out, &res.stdout, append) {
                io_err.push_str(&format!("qjs: cannot write stdout '{}': {}\n", out_path, e));
            }
        }
        res.stdout.clear();
    }

    if let Some((ref err_path, append)) = stage.io.stderr_file {
        if !is_null_device(err_path) {
            let full_err = qjs::resolve_path(&eff_cwd, err_path);
            if let Err(e) = write_or_append_file(&full_err, &res.stderr, append) {
                io_err.push_str(&format!("qjs: cannot write stderr '{}': {}\n", err_path, e));
            }
        }
        res.stderr.clear();
    }

    if !io_err.is_empty() {
        res.stderr.extend_from_slice(io_err.as_bytes());
        if res.exit_code == 0 {
            res.exit_code = 1;
        }
    }
    res
}

/// Execute any command containing `qjs` completely without passing `qjs` through `cmd.exe`.
/// Supports `cd [/d]`, `set K=V` / `export K=V` / `K=V`, `&&` / `||` / `;`, native pipes `|`,
/// and direct in-process I/O redirections (`<`, `>`, `>>`, `2>`, `2>>`, `2>&1`, `1>&2`, `&>`, `&>>`).
pub fn try_execute_qjs_chain_sync(
    trimmed: &str,
    ssh_stdin: Vec<u8>,
    extra_env: &HashMap<String, String>,
) -> Option<qjs::QjsOutput> {
    if !command_contains_qjs(trimmed) {
        return None;
    }

    let segments = split_shell_chain(trimmed);
    let mut cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut env_vars = extra_env.clone();
    let mut total_stdout: Vec<u8> = Vec::new();
    let mut total_stderr: Vec<u8> = Vec::new();
    let mut last_exit: u32 = 0;
    let mut ssh_stdin_slot = Some(ssh_stdin);

    for (op, seg) in segments {
        match op {
            ChainOp::First | ChainOp::Seq => {}
            ChainOp::And => {
                if last_exit != 0 {
                    continue;
                }
            }
            ChainOp::Or => {
                if last_exit == 0 {
                    continue;
                }
            }
        }

        let stages = split_shell_pipeline(&seg);
        if stages.is_empty() {
            continue;
        }

        // Single-stage built-in `cd` or `set`/`export`
        if stages.len() == 1 {
            let st = stages[0].trim();
            if let Some(target_dir) = parse_cd_stage(st) {
                let resolved = if target_dir.is_absolute() {
                    target_dir
                } else {
                    cwd.join(target_dir)
                };
                if resolved.is_dir() {
                    cwd = resolved;
                    last_exit = 0;
                } else {
                    total_stderr.extend_from_slice(
                        format!("qjs: cannot chdir '{}': directory not found\n", resolved.display())
                            .as_bytes(),
                    );
                    last_exit = 1;
                }
                continue;
            }
            if let Some((k, v)) = parse_set_or_export_stage(st) {
                env_vars.insert(k, v);
                last_exit = 0;
                continue;
            }
        }

        // Execute pipeline stages
        let mut pipe_buf: Option<Vec<u8>> = None;
        let mut pipe_exit: u32 = 0;
        for (idx, st) in stages.iter().enumerate() {
            let is_first = idx == 0;
            let stage_in = if is_first {
                ssh_stdin_slot.take()
            } else {
                pipe_buf.take()
            };

            let out = match parse_qjs_stage(st) {
                Some(Ok(qjs_stage)) => run_qjs_stage_sync(qjs_stage, &cwd, &env_vars, stage_in),
                Some(Err(e)) => qjs::QjsOutput {
                    stdout: Vec::new(),
                    stderr: format!("{}\n", e).into_bytes(),
                    exit_code: 2,
                },
                None => run_external_stage_sync(st, &cwd, &env_vars, stage_in.unwrap_or_default()),
            };

            total_stderr.extend_from_slice(&out.stderr);
            pipe_buf = Some(out.stdout);
            pipe_exit = out.exit_code;
        }

        if let Some(final_out) = pipe_buf {
            total_stdout.extend_from_slice(&final_out);
        }
        last_exit = pipe_exit;
    }

    Some(qjs::QjsOutput {
        stdout: total_stdout,
        stderr: total_stderr,
        exit_code: last_exit,
    })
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
    fn test_zero_cmd_qjs_chains_pipes_env_and_redirections() {
        let dir = env::temp_dir().join(format!("db-qjs-chain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. cd + set + 16KB qjs -e + redirection > out.txt 2>&1
        let pad = "Z".repeat(16000);
        let cmd1 = format!(
            r#"cd /d "{}" && set MY_VAR=hello_env && qjs -e "const s='{}'; console.error('ERR1'); print(s.length + '|' + env.get('MY_VAR'));" > out.txt 2>&1"#,
            dir.display(),
            pad
        );
        let out1 = try_execute_qjs_chain_sync(&cmd1, Vec::new(), &HashMap::new()).unwrap();
        assert_eq!(out1.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out1.stderr));
        assert!(out1.stdout.is_empty());
        assert!(out1.stderr.is_empty());
        let file1 = std::fs::read_to_string(dir.join("out.txt")).unwrap();
        assert!(file1.contains("ERR1\n16000|hello_env"), "file1={}", file1);

        // 2. Pure in-process qjs | qjs pipe + inline K=V + QJS.EXE case-insensitivity
        let cmd2 = r#"PREFIX=PIPE_OK QJS.EXE -e "print('alpha\nbeta')" | qjs --stdin -e "print(STDIN.trim().toUpperCase().replace('\n', ','))""#;
        let out2 = try_execute_qjs_chain_sync(cmd2, Vec::new(), &HashMap::new()).unwrap();
        assert_eq!(out2.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out2.stderr));
        assert_eq!(String::from_utf8_lossy(&out2.stdout).trim(), "ALPHA,BETA");

        // 3. && and || short-circuiting entirely in-process
        let cmd3 = r#"qjs -e "exit(1)" && qjs -e "print('NO')" || qjs -e "print('FALLBACK_OK')""#;
        let out3 = try_execute_qjs_chain_sync(cmd3, Vec::new(), &HashMap::new()).unwrap();
        assert_eq!(out3.exit_code, 0);
        assert_eq!(String::from_utf8_lossy(&out3.stdout).trim(), "FALLBACK_OK");

        // 4. Inline K=V env var passed to qjs
        let cmd4 = r#"FOO=bar123 qjs -p "env.get('FOO')""#;
        let out4 = try_execute_qjs_chain_sync(cmd4, Vec::new(), &HashMap::new()).unwrap();
        assert_eq!(out4.exit_code, 0);
        assert_eq!(String::from_utf8_lossy(&out4.stdout).trim(), "bar123");

        // 5. Non-qjs commands are NOT intercepted
        assert!(!command_contains_qjs(r#"echo "qjs is cool""#));
        assert!(try_execute_qjs_chain_sync(r#"echo hello"#, Vec::new(), &HashMap::new()).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
