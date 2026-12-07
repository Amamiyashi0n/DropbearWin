use crate::{agent, mcp, qjs_io, scp, sysinfo, win_runas};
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


pub fn default_token_policy() -> Result<String, String> {
    match env::var("DROPBEAR_DEFAULT_USER_SESSION") {
        Ok(value) if !value.trim().is_empty() => return Ok(value.trim().to_string()),
        Ok(_) | Err(env::VarError::NotPresent) => {}
        Err(e) => return Err(format!("DROPBEAR_DEFAULT_USER_SESSION: {}", e)),
    }
    if let Some(data_dir) = crate::account::installed_data_path() {
        let cfg = data_dir.join("exec_policy.conf");
        match std::fs::read_to_string(&cfg) {
            Ok(content) => {
                if let Some(policy) = content.lines().map(str::trim)
                    .find(|line| !line.is_empty() && !line.starts_with('#'))
                {
                    return Ok(policy.to_string());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not read '{}': {}", cfg.display(), e)),
        }
    }
    Ok("system".to_string())
}

/// Pure string normalizer for Windows/WSL/verbatim cwd paths (testable on all hosts).
pub fn normalize_win_cwd_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(stripped) = trimmed.strip_prefix(r"\\?\") {
        if stripped.len() >= 2 && stripped.as_bytes()[0].is_ascii_alphabetic() && stripped.as_bytes()[1] == b':' {
            return stripped.replace('/', "\\");
        }
    }
    if let Some(after_mnt) = trimmed.strip_prefix("/mnt/") {
        let bytes = after_mnt.as_bytes();
        if !bytes.is_empty() && bytes[0].is_ascii_alphabetic() && (bytes.len() == 1 || bytes[1] == b'/') {
            let drive = (bytes[0] as char).to_ascii_uppercase();
            let rest = if bytes.len() > 1 {
                after_mnt[1..].replace('/', "\\")
            } else {
                "\\".to_string()
            };
            return format!("{}:{}", drive, rest);
        }
    }
    if trimmed.len() >= 2 && trimmed.as_bytes()[0].is_ascii_alphabetic() && trimmed.as_bytes()[1] == b':' {
        return trimmed.replace('/', "\\");
    }
    trimmed.to_string()
}

pub fn normalize_exec_cwd_path(raw: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(normalize_win_cwd_string(raw))
    }
    #[cfg(not(windows))]
    {
        let trimmed = raw.trim();
        if trimmed.starts_with(r"\\?\")
            || (trimmed.len() >= 2 && trimmed.as_bytes()[0].is_ascii_alphabetic() && trimmed.as_bytes()[1] == b':')
        {
            PathBuf::from(normalize_win_cwd_string(trimmed))
        } else {
            PathBuf::from(trimmed)
        }
    }
}

pub fn resolve_exec_cwd(dir: &std::path::Path) -> Result<PathBuf, String> {
    let dir = std::path::absolute(dir).map_err(|e| format!("cd: {}: {}", dir.display(), e))?;
    match std::fs::metadata(&dir) {
        Ok(meta) if meta.is_dir() => Ok(dir),
        Ok(_) => Err(format!("cd: '{}' is not a directory", dir.display())),
        Err(e) => Err(format!("cd: {}: {}", dir.display(), e)),
    }
}

fn split_first_chain_segment(line: &str) -> Option<(&str, &str)> {
    let mut quote = None;
    for (idx, ch) in line.char_indices() {
        match quote {
            Some(q) if q == ch => quote = None,
            Some(_) => {}
            None if matches!(ch, '\'' | '"') => quote = Some(ch),
            None if line[idx..].starts_with("&&") => {
                return Some((line[..idx].trim(), line[idx + 2..].trim()));
            }
            None => {}
        }
    }
    None
}

fn parse_single_cd_prefix(seg: &str) -> Option<PathBuf> {
    let (verb, raw) = seg.split_once(char::is_whitespace)?;
    if !verb.eq_ignore_ascii_case("cd") && !verb.eq_ignore_ascii_case("chdir") {
        return None;
    }
    let mut raw = raw.trim();
    if let Some((opt, path)) = raw.split_once(char::is_whitespace) {
        if opt == "--" || opt.eq_ignore_ascii_case("/d") {
            raw = path.trim();
        }
    }
    let dir = match raw.as_bytes().first()? {
        b'\'' => raw.strip_prefix('\'')?.strip_suffix('\'')?,
        b'"' => raw.strip_prefix('"')?.strip_suffix('"')?,
        _ if !raw.contains(char::is_whitespace) => raw,
        _ => return None,
    };
    (!dir.is_empty() && !dir.contains('"')).then(|| normalize_exec_cwd_path(dir))
}

/// Peel leading cd [--|/d] <dir> && <rest> prefixes and a service-token override.
pub fn extract_leading_cd_and_system(command: &str) -> (Option<PathBuf>, bool, String) {
    let mut rest = command.trim();
    let mut cwd: Option<PathBuf> = None;
    let mut force_system = false;
    loop {
        if !force_system {
            if let Some((flag, tail)) = rest.split_once(char::is_whitespace) {
                if matches!(flag, "--system" | "runas-system") {
                    rest = tail.trim_start();
                    force_system = true;
                    continue;
                }
            }
        }
        let Some((segment, tail)) = split_first_chain_segment(rest) else { break };
        let Some(next) = parse_single_cd_prefix(segment).filter(|_| !tail.is_empty()) else { break };
        cwd = Some(match cwd {
            Some(base) => base.join(next),
            None => next,
        });
        rest = tail;
    }
    (cwd, force_system, rest.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputSink {
    Stdout,
    Stderr,
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinRedirSpec {
    stdout: OutputSink,
    stderr: OutputSink,
}

impl Default for BuiltinRedirSpec {
    fn default() -> Self {
        Self { stdout: OutputSink::Stdout, stderr: OutputSink::Stderr }
    }
}

fn is_null_sink_token(s: &str) -> bool {
    let t = s.trim().trim_matches('"').trim_matches('\'');
    t.eq_ignore_ascii_case("nul")
        || t.eq_ignore_ascii_case("nul:")
        || t.eq_ignore_ascii_case(r"\\.\nul")
        || t == "/dev/null"
}

fn has_unquoted_chain_or_pipe(line: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        if in_single {
            if c == '\'' { in_single = false; }
            i += 1;
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
                i += 1;
            } else if c == '\\' && i + 1 < n {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match c {
            '\'' => { in_single = true; i += 1; }
            '"' => { in_double = true; i += 1; }
            '|' | ';' | '\n' => return true,
            '&' => {
                if i + 1 < n && chars[i + 1] == '&' {
                    return true;
                }
                if i > 0 && chars[i - 1] == '>' {
                    i += 1;
                    continue;
                }
                if i + 1 < n && chars[i + 1] == '>' {
                    i += 1;
                    continue;
                }
                return true;
            }
            _ => { i += 1; }
        }
    }
    false
}

/// Peel only supported trailing redirects from a standalone virtual built-in.
pub fn strip_trailing_builtin_redirs(line: &str) -> (String, BuiltinRedirSpec) {
    let mut cur = line.trim();
    let mut redirects = Vec::new();
    let spans;
    if !has_unquoted_chain_or_pipe(cur) {
        spans = tokenize_with_spans(cur);
        let mut end = spans.len();
        while end > 0 {
            let (last, start, _) = &spans[end - 1];
            let raw = &cur[*start..];
            let naked = !raw.starts_with(['"', '\'']);
            let mut count = 1;
            let op = if naked && matches!(last.as_str(), "2>&1" | "1>&2") {
                last.as_str()
            } else if end >= 2 && is_null_sink_token(last)
                && matches!(cur[spans[end - 2].1..spans[end - 2].2].as_ref(), ">" | "1>" | "2>" | "&>")
            {
                count = 2;
                spans[end - 2].0.as_str()
            } else if naked {
                match last.split_once('>') {
                    Some(("", sink)) if is_null_sink_token(sink) => ">",
                    Some(("1", sink)) if is_null_sink_token(sink) => "1>",
                    Some(("2", sink)) if is_null_sink_token(sink) => "2>",
                    Some(("&", sink)) if is_null_sink_token(sink) => "&>",
                    _ => break,
                }
            } else {
                break;
            };
            end -= count;
            redirects.push(op);
            cur = cur[..spans[end].1].trim_end();
        }
    }
    let mut spec = BuiltinRedirSpec::default();
    for op in redirects.into_iter().rev() {
        match op {
            "2>&1" => spec.stderr = spec.stdout,
            "1>&2" => spec.stdout = spec.stderr,
            ">" | "1>" => spec.stdout = OutputSink::Null,
            "2>" => spec.stderr = OutputSink::Null,
            "&>" => spec = BuiltinRedirSpec { stdout: OutputSink::Null, stderr: OutputSink::Null },
            _ => unreachable!(),
        }
    }
    (cur.to_string(), spec)
}

pub fn apply_builtin_redirs(
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    spec: BuiltinRedirSpec,
) -> (Vec<u8>, Vec<u8>) {
    let mut output = (Vec::new(), Vec::new());
    for (sink, bytes) in [(spec.stdout, stdout), (spec.stderr, stderr)] {
        match sink {
            OutputSink::Stdout => output.0.extend(bytes),
            OutputSink::Stderr => output.1.extend(bytes),
            OutputSink::Null => {}
        }
    }
    output
}

async fn send_builtin_output(
    channel_id: ChannelId,
    handle: &Handle,
    stdout_raw: Vec<u8>,
    stderr_raw: Vec<u8>,
    exit_code: u32,
    redir: BuiltinRedirSpec,
) {
    let (stdout_b, stderr_b) = apply_builtin_redirs(stdout_raw, stderr_raw, redir);
    for chunk in stdout_b.chunks(32768) {
        if handle.data(channel_id, CryptoVec::from_slice(chunk)).await.is_err() {
            break;
        }
    }
    for chunk in stderr_b.chunks(32768) {
        if handle
            .extended_data(channel_id, 1, CryptoVec::from_slice(chunk))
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

fn is_runas_user_command(trimmed: &str) -> bool {
    trimmed == "runas-user" || trimmed.starts_with("runas-user ")
}


pub async fn run_exec(
    channel_id: ChannelId,
    handle: Handle,
    ssh_user: String,
    port: u16,
    raw_command: String,
    extra_env: HashMap<String, String>,
    stdin_rx: mpsc::Receiver<StdinEvent>,
) {
    let (lead_cwd, force_system, command) = extract_leading_cd_and_system(&raw_command);
    let lead_cwd = match lead_cwd.as_deref().map(resolve_exec_cwd).transpose() {
        Ok(cwd) => cwd,
        Err(e) => {
            send_builtin_output(channel_id, &handle, Vec::new(), format!("{}\n", e).into_bytes(), 1, BuiltinRedirSpec::default()).await;
            return;
        }
    };
    let trimmed = command.trim();
    let (builtin_cand, builtin_redir) = strip_trailing_builtin_redirs(trimmed);
    let cand_str = builtin_cand.as_str();
    let backend = shell_backend();

    // 1. Built-in agent & read-only system commands
    match cand_str {
        "__dropbear_win_probe__" => {
            let out = agent::probe_json(&ssh_user, &backend, port);
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "__dropbear_win_guide__" => {
            let out = agent::guide_markdown(&ssh_user, &backend, port);
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "__dropbear_win_skill__" => {
            send_builtin_output(channel_id, &handle, agent::EMBEDDED_SKILL_MD.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "__dropbear_win_mcp__" => {
            send_builtin_output(channel_id, &handle, agent::EMBEDDED_MCP_JSON.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        _ if trimmed == "__dropbear_win_mcp_serve__"
            || trimmed == "__dropbear_win_cua_mcp_serve__"
            || trimmed.starts_with("__dropbear_win_cua_mcp_serve__ ") =>
        {
            let is_cua_only = trimmed.starts_with("__dropbear_win_cua_mcp_serve__");
            if is_cua_only {
                let parts = split_args(trimmed);
                if parts.len() > 1 {
                    mcp::apply_cua_mcp_cli_flags(&parts[1..]);
                }
            }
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
                let serve_res = if is_cua_only {
                    mcp::serve_cua_stdio(&mut reader, &mut writer)
                } else {
                    mcp::serve_stdio(&mut reader, &mut writer, &user_c, port)
                };
                match serve_res {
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
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "uname" | "uname -a" | "uname -s" => {
            let out = sysinfo::uname_output();
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "sysinfo" => {
            let out = sysinfo::sysinfo_output();
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "cpuinfo" => {
            let out = sysinfo::cpuinfo_output();
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "meminfo" => {
            let out = sysinfo::meminfo_output();
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "diskinfo" => {
            let cwd = lead_cwd
                .clone()
                .or_else(|| env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from(r"C:\"));
            let out = sysinfo::diskinfo_output(&cwd);
            send_builtin_output(channel_id, &handle, out.into_bytes(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        "toolsinfo" => {
            let out = sysinfo::toolsinfo_json();
            send_builtin_output(channel_id, &handle, out.as_bytes().to_vec(), Vec::new(), 0, builtin_redir).await;
            return;
        }
        _ => {}
    }

    // 1a. Built-in legacy SCP (`scp -t` / `scp -f`)
    if scp::is_scp_command(trimmed) {
        scp::run_scp(channel_id, handle, trimmed.to_string(), lead_cwd.as_deref(), stdin_rx).await;
        return;
    }

    // 1a-rdp. Built-in headless loopback RDP session bootstrap
    if crate::rdp::is_rdp_command(cand_str) {
        let mut stdin_pw: Option<String> = None;
        if cand_str.contains("--password-stdin") {
            let mut buf = Vec::new();
            let mut rx = stdin_rx;
            while let Some(ev) = rx.recv().await {
                match ev {
                    StdinEvent::Data(b) => {
                        if buf.len().saturating_add(b.len()) > 64 * 1024 {
                            buf.fill(0);
                            send_builtin_output(channel_id, &handle, Vec::new(), b"rdp: password stdin exceeds 64 KiB\n".to_vec(), 1, builtin_redir).await;
                            return;
                        }
                        buf.extend_from_slice(&b);
                    }
                    StdinEvent::Eof => break,
                }
            }
            let s = String::from_utf8_lossy(&buf).into_owned();
            buf.fill(0);
            stdin_pw = Some(s);
        }
        let cmd_owned = builtin_cand.clone();
        let res = tokio::task::spawn_blocking(move || crate::rdp::run_rdp_command_line_with_stdin(&cmd_owned, stdin_pw))
            .await
            .unwrap_or_else(|_| crate::win_runas::RunasOutput {
                stdout: Vec::new(),
                stderr: b"rdp: worker panicked\n".to_vec(),
                exit_code: 1,
            });
        send_builtin_output(channel_id, &handle, res.stdout, res.stderr, res.exit_code, builtin_redir).await;
        return;
    }

    // 1a-0. Built-in cua command (native cross-session desktop automation)
    if crate::cua::is_cua_command(cand_str) {
        let cmd_owned = builtin_cand.clone();
        let res = tokio::task::spawn_blocking(move || crate::cua::run_cua_command_line(&cmd_owned, lead_cwd.as_deref()))
            .await
            .unwrap_or_else(|_| crate::win_runas::RunasOutput {
                stdout: Vec::new(),
                stderr: b"cua: worker panicked\n".to_vec(),
                exit_code: 1,
            });
        send_builtin_output(channel_id, &handle, res.stdout, res.stderr, res.exit_code, builtin_redir).await;
        return;
    }

    // 1a. Built-in screenshot / session-screenshot command (cross-session PNG/JPEG capture)
    if crate::screenshot::is_screenshot_command(cand_str) {
        let cmd_owned = builtin_cand.clone();
        let res = tokio::task::spawn_blocking(move || crate::screenshot::run_screenshot_command_line(&cmd_owned, lead_cwd.as_deref()))
            .await
            .unwrap_or_else(|_| crate::win_runas::RunasOutput {
                stdout: Vec::new(),
                stderr: b"screenshot: worker panicked\n".to_vec(),
                exit_code: 1,
            });
        send_builtin_output(channel_id, &handle, res.stdout, res.stderr, res.exit_code, builtin_redir).await;
        return;
    }

    // 1b. Built-in runas-user and bg commands
    if is_runas_user_command(cand_str) {
        let cmd_owned = builtin_cand.clone();
        let res = tokio::task::spawn_blocking(move || win_runas::run_runas_command_in(&cmd_owned, lead_cwd.as_deref()))
            .await
            .unwrap_or_else(|_| win_runas::RunasOutput {
                stdout: Vec::new(),
                stderr: b"runas-user: worker panicked\n".to_vec(),
                exit_code: 1,
            });
        send_builtin_output(channel_id, &handle, res.stdout, res.stderr, res.exit_code, builtin_redir).await;
        return;
    }
    if cand_str == "bg" || cand_str.starts_with("bg ") {
        let cmd_owned = builtin_cand.clone();
        let res = tokio::task::spawn_blocking(move || win_runas::run_bg_command(&cmd_owned, lead_cwd.as_deref()))
            .await
            .unwrap_or_else(|_| win_runas::RunasOutput {
                stdout: Vec::new(),
                stderr: b"bg: worker panicked\n".to_vec(),
                exit_code: 1,
            });
        send_builtin_output(channel_id, &handle, res.stdout, res.stderr, res.exit_code, builtin_redir).await;
        return;
    }

    // 1c. Built-in embedded QuickJS-NG -> dedicated qjs_io (zero cmd.exe)
    let policy_sid = if force_system {
        None
    } else {
        match default_token_policy().and_then(|policy| win_runas::resolve_policy_session_id(&policy, &ssh_user)) {
            Ok(sid) => sid,
            Err(e) => {
                send_builtin_output(channel_id, &handle, Vec::new(), format!("exec: {}\n", e).into_bytes(), 1, BuiltinRedirSpec::default()).await;
                return;
            }
        }
    };

    if qjs_io::command_contains_qjs(trimmed) && policy_sid.is_none() {
        qjs_io::run_qjs_exec_with_cwd(
            channel_id,
            handle,
            ssh_user,
            trimmed.to_string(),
            lead_cwd,
            extra_env,
            stdin_rx,
        )
        .await;
        return;
    }

    // 1d. Optional default logged-on desktop user-session token binding (Item 5)
    if let Some(target_sid) = policy_sid {
        let mut stdin_bytes = Vec::new();
        let mut rx = stdin_rx;
        while let Some(ev) = rx.recv().await {
            match ev {
                StdinEvent::Data(b) => {
                    if stdin_bytes.len().saturating_add(b.len()) > 16 * 1024 * 1024 {
                        send_builtin_output(channel_id, &handle, Vec::new(), b"exec: user-session stdin exceeds 16 MiB\n".to_vec(), 1, BuiltinRedirSpec::default()).await;
                        return;
                    }
                    stdin_bytes.extend_from_slice(&b);
                }
                StdinEvent::Eof => break,
            }
        }
        let eff_cwd = lead_cwd.clone();
        let cmd_for_user = command.clone();
        let mut env_for_user = extra_env;
        env_for_user.insert("USER".to_string(), ssh_user.clone());
        let res = tokio::task::spawn_blocking(move || {
            let spec = if qjs_io::command_contains_qjs(cmd_for_user.trim()) {
                let exe = env::current_exe()
                    .map_err(|e| format!("cannot locate qjs executable: {}", e))?
                    .to_string_lossy().into_owned();
                let b64 = crate::qjs::b64_encode(cmd_for_user.trim().as_bytes());
                win_runas::NativeProcSpec {
                    file: exe,
                    args: vec!["--qjs-exec-b64".to_string(), b64],
                    cwd: eff_cwd,
                    env: env_for_user,
                    stdin_bytes,
                    session: Some(target_sid),
                    ..Default::default()
                }
            } else if backend == "powershell" {
                win_runas::NativeProcSpec {
                    file: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
                    args: vec![
                        "-NoProfile".to_string(),
                        "-ExecutionPolicy".to_string(),
                        "Bypass".to_string(),
                        "-Command".to_string(),
                        cmd_for_user,
                    ],
                    cwd: eff_cwd,
                    env: env_for_user,
                    stdin_bytes,
                    session: Some(target_sid),
                    ..Default::default()
                }
            } else {
                win_runas::NativeProcSpec {
                    file: r"C:\Windows\System32\cmd.exe".to_string(),
                    #[cfg(windows)]
                    args: vec!["/d".to_string(), "/c".to_string()],
                    #[cfg(windows)]
                    raw_tail: Some(cmd_for_user),
                    #[cfg(not(windows))]
                    args: vec!["/d".to_string(), "/c".to_string(), cmd_for_user],
                    cwd: eff_cwd,
                    env: env_for_user,
                    stdin_bytes,
                    session: Some(target_sid),
                    ..Default::default()
                }
            };
            win_runas::run_native_proc(&spec)
        })
        .await;

        match res {
            Ok(Ok(out)) => {
                send_builtin_output(channel_id, &handle, out.stdout, out.stderr, out.exit_code as u32, BuiltinRedirSpec::default()).await;
            }
            Ok(Err(e)) => {
                let msg = format!("{}\n", e).into_bytes();
                send_builtin_output(channel_id, &handle, Vec::new(), msg, 1, BuiltinRedirSpec::default()).await;
            }
            Err(_) => {
                send_builtin_output(
                    channel_id,
                    &handle,
                    Vec::new(),
                    b"exec: user-session worker panicked\n".to_vec(),
                    1,
                    BuiltinRedirSpec::default(),
                )
                .await;
            }
        }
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

    if let Some(ref dir) = lead_cwd {
        cmd.current_dir(dir);
    }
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
    fn test_leading_cd_prefix_and_builtin_redir_stripping() {
        assert_eq!(
            normalize_win_cwd_string(r"\\?\C:\Users\Amamiya\Dev-ws"),
            r"C:\Users\Amamiya\Dev-ws"
        );
        assert_eq!(
            normalize_win_cwd_string("/mnt/c/Users/Amamiya/Dev-ws"),
            r"C:\Users\Amamiya\Dev-ws"
        );

        let (cwd1, sys1, rest1) =
            extract_leading_cd_and_system("cd -- 'C:\\Users\\Amamiya' && cua windows 2>&1");
        assert_eq!(cwd1.unwrap().to_string_lossy(), r"C:\Users\Amamiya");
        assert!(!sys1);
        assert_eq!(rest1, "cua windows 2>&1");

        let (clean1, r1) = strip_trailing_builtin_redirs(&rest1);
        assert_eq!(clean1, "cua windows");
        assert_eq!(apply_builtin_redirs(vec![], b"err".to_vec(), r1), (b"err".to_vec(), vec![]));
        assert!(crate::cua::is_cua_command(&clean1));

        let (clean2, r2) = strip_trailing_builtin_redirs("screenshot --session 2 --format jpeg 2>/dev/null");
        assert_eq!(clean2, "screenshot --session 2 --format jpeg");
        assert_eq!(apply_builtin_redirs(vec![], b"err".to_vec(), r2), (vec![], vec![]));
        assert!(crate::screenshot::is_screenshot_command(&clean2));

        let (clean3, r3) = strip_trailing_builtin_redirs("runas-user --list 2>nul");
        assert_eq!(clean3, "runas-user --list");
        assert_eq!(apply_builtin_redirs(vec![], b"err".to_vec(), r3), (vec![], vec![]));

        let (clean4, r4) = strip_trailing_builtin_redirs("rdp status 2>/dev/null");
        assert_eq!(clean4, "rdp status");
        assert!(crate::rdp::is_rdp_command(&clean4));
        assert_eq!(apply_builtin_redirs(vec![], b"err".to_vec(), r4), (vec![], vec![]));

        for (line, expected_stdout) in [
            ("sysinfo >nul 2>&1", b"".as_slice()),
            ("sysinfo 2>&1 > 'nul'", b"err".as_slice()),
        ] {
            let (command, redirects) = strip_trailing_builtin_redirs(line);
            assert_eq!(command, "sysinfo");
            assert_eq!(
                apply_builtin_redirs(b"out".to_vec(), b"err".to_vec(), redirects),
                (expected_stdout.to_vec(), vec![]),
            );
        }

        let (cwd_sys, force_sys, rest_sys) =
            extract_leading_cd_and_system(r#"cd /d "C:\Windows" && --system whoami"#);
        assert_eq!(cwd_sys.unwrap().to_string_lossy(), r"C:\Windows");
        assert!(force_sys);
        assert_eq!(rest_sys, "whoami");

        let (cwd_root, system, rest) =
            extract_leading_cd_and_system(r#"--system cd /d "\\?\C:\" && bg whoami"#);
        assert_eq!(cwd_root.unwrap().to_string_lossy(), r"C:\");
        assert!(system);
        assert_eq!(rest, "bg whoami");
    }

}
