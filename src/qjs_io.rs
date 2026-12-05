//! Dedicated I/O and execution engine for embedded QuickJS-NG (`qjs`).
//!
//! Guarantees that `qjs` scripts, pipelines, redirections, and the dedicated SSH
//! subsystem (`qjs` / `dropbear-qjs-v1`) run directly through Rust I/O channels
//! without ever falling back to `cmd.exe`.

use crate::exec::StdinEvent;
use crate::{qjs, sysinfo, win_runas};
use russh::server::Handle;
use russh::{ChannelId, CryptoVec};
use serde_json::Value;
use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::sync::mpsc;

const MAX_QJS_STDIN_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
enum StreamChunk {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

/// Spawn a dedicated async task that streams `stdout` and `stderr` chunks
/// directly onto the SSH channel in real time.
fn spawn_ssh_stream_writer(
    channel_id: ChannelId,
    handle: Handle,
) -> (
    mpsc::UnboundedSender<StreamChunk>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel::<StreamChunk>();
    let task = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            match chunk {
                StreamChunk::Stdout(data) => {
                    for part in data.chunks(32768) {
                        if handle
                            .data(channel_id, CryptoVec::from_slice(part))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                StreamChunk::Stderr(data) => {
                    for part in data.chunks(32768) {
                        if handle
                            .extended_data(channel_id, 1, CryptoVec::from_slice(part))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        }
    });
    (tx, task)
}

fn make_stream_hooks(tx: &mpsc::UnboundedSender<StreamChunk>) -> qjs::QjsStreamHooks {
    let tx_out = tx.clone();
    let tx_err = tx.clone();
    qjs::QjsStreamHooks {
        on_stdout: Some(Arc::new(move |bytes: &[u8]| {
            if !bytes.is_empty() {
                let _ = tx_out.send(StreamChunk::Stdout(bytes.to_vec()));
            }
        })),
        on_stderr: Some(Arc::new(move |bytes: &[u8]| {
            if !bytes.is_empty() {
                let _ = tx_err.send(StreamChunk::Stderr(bytes.to_vec()));
            }
        })),
    }
}

/// Parse raw payload sent over the dedicated `qjs` / `dropbear-qjs-v1` SSH subsystem.
///
/// Supports two zero-shell-escaping modes:
/// 1. **Structured framed mode**: starts with `QJS1\n<json-object>\n<optional raw stdin>`
///    JSON keys: `code`, `expr`, `file`, `cwd`, `args`, `env`, `merge_stderr`.
/// 2. **Raw script mode**: the entire stream is executed directly as JavaScript source.
pub fn parse_subsystem_payload(
    raw: Vec<u8>,
    base_env: &HashMap<String, String>,
) -> Result<(qjs::QjsParsedArgs, Vec<u8>, HashMap<String, String>), String> {
    if raw.starts_with(b"QJS1\n") || raw.starts_with(b"QJS1\r\n") {
        let after_magic = if raw.starts_with(b"QJS1\r\n") { 6 } else { 5 };
        let rest = &raw[after_magic..];
        let nl_pos = rest
            .iter()
            .position(|&b| b == b'\n')
            .unwrap_or(rest.len());
        let json_line = std::str::from_utf8(&rest[..nl_pos])
            .map_err(|e| format!("qjs subsystem: invalid UTF-8 header: {}", e))?
            .trim();
        let trailing = if nl_pos < rest.len() {
            rest[nl_pos + 1..].to_vec()
        } else {
            Vec::new()
        };

        let val: Value = serde_json::from_str(json_line)
            .map_err(|e| format!("qjs subsystem: invalid QJS1 JSON header: {}", e))?;

        let source = if let Some(expr) = val.get("expr").and_then(|v| v.as_str()) {
            qjs::QjsSource::Eval {
                code: expr.to_string(),
                print_result: true,
            }
        } else if let Some(code) = val.get("code").and_then(|v| v.as_str()) {
            qjs::QjsSource::Eval {
                code: code.to_string(),
                print_result: false,
            }
        } else if let Some(file) = val.get("file").and_then(|v| v.as_str()) {
            qjs::QjsSource::File(file.to_string())
        } else {
            qjs::QjsSource::Stdin
        };

        let cwd = val
            .get("cwd")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let script_args: Vec<String> = val
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let merge_stderr = val
            .get("merge_stderr")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let option = |key: &str| -> Result<Option<bool>, String> {
            val.get(key).map(|v| v.as_bool().ok_or_else(|| format!("qjs subsystem: {key} must be a boolean"))).transpose()
        };
        let limit = |key: &str| -> Result<Option<usize>, String> {
            val.get(key).map(|v| {
                if let Some(s) = v.as_str() { qjs::parse_limit(s) }
                else if let Some(n) = v.as_u64() { qjs::parse_limit(&n.to_string()) }
                else { Err(format!("qjs subsystem: {key} must be an integer or size string")) }
            }).transpose()
        };
        let includes = val.get("include").map(|v| {
            serde_json::from_value::<Vec<String>>(v.clone())
                .map_err(|e| format!("qjs subsystem: include must be a list of filenames: {e}"))
        }).transpose()?.unwrap_or_default();
        let options = qjs::QjsOptions {
            module: if option("script")? == Some(true) { Some(false) } else { option("module")? },
            std: option("std")?.unwrap_or(false),
            interactive: option("interactive")?.unwrap_or(false),
            includes,
            memory_limit: limit("memory-limit")?,
            stack_size: limit("stack-size")?,
        };

        let mut env_map = base_env.clone();
        if let Some(obj) = val.get("env").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(vs) = v.as_str() {
                    env_map.insert(k.clone(), vs.to_string());
                }
            }
        }

        let read_stdin = matches!(source, qjs::QjsSource::Stdin) || !trailing.is_empty();
        Ok((
            qjs::QjsParsedArgs {
                source,
                script_args,
                cwd,
                read_stdin,
                merge_stderr,
                show_help: false,
                show_version: false,
                options,
                implicit_stdin: false,
            },
            trailing,
            env_map,
        ))
    } else {
        Ok((
            qjs::QjsParsedArgs {
                source: qjs::QjsSource::Stdin,
                script_args: Vec::new(),
                cwd: None,
                read_stdin: true,
                merge_stderr: false,
                show_help: false,
                show_version: false,
                options: qjs::QjsOptions::default(),
                implicit_stdin: false,
            },
            raw,
            base_env.clone(),
        ))
    }
}

/// Dedicated SSH subsystem handler (`ssh -s HOST qjs` or `ssh -s HOST dropbear-qjs-v1`).
/// Completely bypasses `exec.rs` and `cmd.exe` at the SSH protocol level.
pub async fn run_qjs_subsystem(
    channel_id: ChannelId,
    handle: Handle,
    ssh_user: String,
    mut session_env: HashMap<String, String>,
    mut rx: mpsc::Receiver<StdinEvent>,
) {
    session_env.entry("USER".to_string()).or_insert(ssh_user);

    let mut raw = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            StdinEvent::Data(b) => {
                if raw.len() + b.len() <= MAX_QJS_STDIN_BYTES {
                    raw.extend_from_slice(&b);
                }
            }
            StdinEvent::Eof => break,
        }
    }

    let (parsed, stdin_bytes, env_map) = match parse_subsystem_payload(raw, &session_env) {
        Ok(v) => v,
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

    let (tx, writer_task) = spawn_ssh_stream_writer(channel_id, handle.clone());
    let hooks = make_stream_hooks(&tx);

    let res = tokio::task::spawn_blocking(move || {
        qjs::execute_qjs_streaming(&parsed, stdin_bytes, &env_map, Some(hooks))
    })
    .await
    .unwrap_or_else(|_| qjs::QjsOutput {
        stdout: Vec::new(),
        stderr: b"qjs: worker panicked\n".to_vec(),
        exit_code: 1,
    });

    if !res.stdout.is_empty() {
        let _ = tx.send(StreamChunk::Stdout(res.stdout));
    }
    if !res.stderr.is_empty() {
        let _ = tx.send(StreamChunk::Stderr(res.stderr));
    }
    drop(tx);
    let _ = writer_task.await;

    let _ = handle.exit_status_request(channel_id, res.exit_code).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

/// Dedicated SSH exec handler for any command containing `qjs`.
/// Dispatched directly from `server.rs` so it never enters `cmd.exe` fallback code.
pub async fn run_qjs_exec_with_cwd(
    channel_id: ChannelId,
    handle: Handle,
    ssh_user: String,
    command: String,
    initial_cwd: Option<PathBuf>,
    mut extra_env: HashMap<String, String>,
    mut stdin_rx: mpsc::Receiver<StdinEvent>,
) {
    let trimmed = command.trim().to_string();
    extra_env.entry("USER".to_string()).or_insert(ssh_user);

    let mut stdin_bytes = Vec::new();
    if qjs_command_needs_ssh_stdin(&trimmed) {
        while let Some(ev) = stdin_rx.recv().await {
            match ev {
                StdinEvent::Data(b) => {
                    if stdin_bytes.len() + b.len() <= MAX_QJS_STDIN_BYTES {
                        stdin_bytes.extend_from_slice(&b);
                    }
                }
                StdinEvent::Eof => break,
            }
        }
    }

    let (tx, writer_task) = spawn_ssh_stream_writer(channel_id, handle.clone());
    let hooks = make_stream_hooks(&tx);

    let res = tokio::task::spawn_blocking(move || {
        try_execute_qjs_chain_with_cwd_and_hooks(
            &trimmed,
            initial_cwd,
            stdin_bytes,
            &extra_env,
            Some(hooks),
        )
            .unwrap_or_else(|| qjs::QjsOutput {
                stdout: Vec::new(),
                stderr: b"qjs: failed to dispatch command\n".to_vec(),
                exit_code: 1,
            })
    })
    .await
    .unwrap_or_else(|_| qjs::QjsOutput {
        stdout: Vec::new(),
        stderr: b"qjs: worker panicked\n".to_vec(),
        exit_code: 1,
    });

    if !res.stdout.is_empty() {
        let _ = tx.send(StreamChunk::Stdout(res.stdout));
    }
    if !res.stderr.is_empty() {
        let _ = tx.send(StreamChunk::Stderr(res.stderr));
    }
    drop(tx);
    let _ = writer_task.await;

    let _ = handle.exit_status_request(channel_id, res.exit_code).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

// ============================================================================
// Dedicated Zero-cmd.exe Chain / Pipeline / I/O Redirection Engine for qjs
// ============================================================================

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

fn write_or_append_file(path: &Path, data: &[u8], append: bool) -> std::io::Result<()> {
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

fn split_args_simple(line: &str) -> Vec<String> {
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

/// Split a command line on top-level unquoted `&&`, `||`, `;`, `\n`, and standalone `&`.
/// Preserves redirections `2>&1`, `1>&2`, `&>`, `&>>` and single pipe `|`.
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
            '&' => {
                if i + 1 < n && chars[i + 1].1 == '&' {
                    let seg = line[seg_start..byte_idx].trim();
                    if !seg.is_empty() {
                        out.push((next_op, seg.to_string()));
                    }
                    next_op = ChainOp::And;
                    seg_start = if i + 2 < n { chars[i + 2].0 } else { line.len() };
                    i += 2;
                } else if i + 1 < n && chars[i + 1].1 == '>' {
                    // `&>` or `&>>` redirection — keep inside segment
                    i += if i + 2 < n && chars[i + 2].1 == '>' { 3 } else { 2 };
                } else if i > 0 && chars[i - 1].1 == '>' {
                    // `2>&1` or `1>&2` redirection — keep inside segment
                    i += 1;
                } else {
                    // Standalone `&` sequential separator (cmd.exe style)
                    let seg = line[seg_start..byte_idx].trim();
                    if !seg.is_empty() {
                        out.push((next_op, seg.to_string()));
                    }
                    next_op = ChainOp::Seq;
                    seg_start = if i + 1 < n { chars[i + 1].0 } else { line.len() };
                    i += 1;
                }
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
            ';' | '\n' => {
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

/// Split a single chain segment on top-level unquoted single `|`.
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
                let val_parts = split_args_simple(&tok_raw[eq + 1..]);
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
    let tokens = split_args_simple(stage);
    if tokens.len() == 2
        && (tokens[0].eq_ignore_ascii_case("cd") || tokens[0].eq_ignore_ascii_case("chdir"))
    {
        Some(crate::exec::normalize_exec_cwd_path(&tokens[1]))
    } else if tokens.len() == 3
        && (tokens[0].eq_ignore_ascii_case("cd") || tokens[0].eq_ignore_ascii_case("chdir"))
        && (tokens[1].eq_ignore_ascii_case("/d") || tokens[1] == "--")
    {
        Some(crate::exec::normalize_exec_cwd_path(&tokens[2]))
    } else {
        None
    }
}

fn parse_set_or_export_stage(stage: &str) -> Option<(String, String)> {
    let s = stage.trim();
    let lower = s.to_ascii_lowercase();
    let rhs = if lower.starts_with("set ") {
        s[4..].trim()
    } else if lower.starts_with("export ") {
        s[7..].trim()
    } else {
        return None;
    };
    if rhs.is_empty() {
        return None;
    }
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
        parsed.read_stdin |= parsed.options.interactive;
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

fn resolve_direct_executable(program: &str, live_path: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.is_file() {
        return Some(p.to_path_buf());
    }
    #[cfg(windows)]
    {
        let exts = if program.contains('.') {
            vec![""]
        } else {
            vec![".exe", ".com"]
        };
        for dir in live_path.split(';') {
            let d = dir.trim();
            if d.is_empty() {
                continue;
            }
            for ext in &exts {
                let cand = Path::new(d).join(format!("{}{}", program, ext));
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        for dir in live_path.split(':') {
            let d = dir.trim();
            if d.is_empty() {
                continue;
            }
            let cand = Path::new(d).join(program);
            if cand.is_file() {
                return Some(cand);
            }
        }
        None
    }
}

fn has_unquoted_redir(line: &str) -> bool {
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
            } else if c == '\\' && matches!(chars.peek(), Some('"') | Some('\\')) {
                chars.next();
            }
        } else {
            match c {
                '\'' => in_single = true,
                '"' => in_double = true,
                '>' | '<' => return true,
                _ => {}
            }
        }
    }
    false
}

/// Run a non-qjs stage inside a qjs chain/pipeline:
/// 1) Built-in `runas-user` / `bg` -> dispatched in-process (zero cmd.exe).
/// 2) Built-in `wsl-bridge` / `wsl-bash` -> spawned directly via `wsl-bridge.exe` (zero cmd.exe).
/// 3) Direct executable on PATH without redirections (e.g. `findstr`) -> spawned directly via `Command::new(exe)` (zero cmd.exe).
/// 4) Genuine shell built-in (e.g. `echo foo | qjs`) -> minimal shell fallback for that non-qjs stage only.
fn run_companion_stage_sync(
    stage: &str,
    cwd: &Path,
    env_vars: &HashMap<String, String>,
    stdin_data: Vec<u8>,
) -> qjs::QjsOutput {
    use std::io::Write;
    let (inline_env, rest) = strip_leading_env_assignments(stage);
    let rest_trimmed = rest.trim();

    // 1. Built-in runas-user / bg
    let (builtin, redirects) = crate::exec::strip_trailing_builtin_redirs(rest_trimmed);
    let output = if builtin == "runas-user" || builtin.starts_with("runas-user ") {
        Some(win_runas::run_runas_command_in(&builtin, Some(cwd)))
    } else if builtin == "bg" || builtin.starts_with("bg ") {
        Some(win_runas::run_bg_command(&builtin, Some(cwd)))
    } else {
        None
    };
    if let Some(out) = output {
        let (stdout, stderr) = crate::exec::apply_builtin_redirs(out.stdout, out.stderr, redirects);
        return qjs::QjsOutput { stdout, stderr, exit_code: out.exit_code };
    }

    let live_path_str = sysinfo::live_path();

    // 2. Built-in wsl-bridge / wsl-bash (direct spawn, zero cmd.exe)
    let mut cmd = if (rest_trimmed == "wsl-bridge"
        || rest_trimmed.starts_with("wsl-bridge ")
        || rest_trimmed == "wsl-bash"
        || rest_trimmed.starts_with("wsl-bash "))
        && sysinfo::find_wsl_bridge_exe().is_some()
    {
        let wb_exe = sysinfo::find_wsl_bridge_exe().unwrap();
        let parts = split_args_simple(rest_trimmed);
        let mut c = std::process::Command::new(wb_exe);
        if rest_trimmed == "wsl-bash" || rest_trimmed.starts_with("wsl-bash ") {
            c.arg("bash");
        }
        if parts.len() > 1 {
            c.args(&parts[1..]);
        }
        c
    } else if !has_unquoted_redir(rest_trimmed) {
        // 3. Direct executable spawn (e.g. findstr, git, sort) — bypasses cmd.exe
        let parts = split_args_simple(rest_trimmed);
        if let Some(exe_path) = parts
            .first()
            .and_then(|prog| resolve_direct_executable(prog, &live_path_str))
        {
            let mut c = std::process::Command::new(exe_path);
            if parts.len() > 1 {
                c.args(&parts[1..]);
            }
            c
        } else {
            // 4. Genuine shell built-in (e.g. `echo`)
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let mut c = std::process::Command::new(r"C:\Windows\System32\cmd.exe");
                c.arg("/d").arg("/c").raw_arg(rest_trimmed);
                c
            }
            #[cfg(not(windows))]
            {
                let mut c = std::process::Command::new("/bin/sh");
                c.args(["-c", rest_trimmed]);
                c
            }
        }
    } else {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut c = std::process::Command::new(r"C:\Windows\System32\cmd.exe");
            c.arg("/d").arg("/c").raw_arg(rest_trimmed);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = std::process::Command::new("/bin/sh");
            c.args(["-c", rest_trimmed]);
            c
        }
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    cmd.current_dir(cwd)
        .stdin(if stdin_data.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", &live_path_str);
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
    cwd: &Path,
    env_vars: &HashMap<String, String>,
    pipe_stdin: Option<Vec<u8>>,
    stream_hooks: Option<qjs::QjsStreamHooks>,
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

    // Only live-stream directly to SSH when stdout/stderr are not redirected to files or merged into stderr
    let can_stream = stream_hooks.is_some()
        && stage.io.stdout_file.is_none()
        && stage.io.stderr_file.is_none()
        && !stage.io.merge_stdout_to_stderr;

    let mut res = qjs::execute_qjs_streaming(
        &stage.parsed,
        stdin_bytes,
        &stage_env,
        if can_stream { stream_hooks } else { None },
    );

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

pub fn try_execute_qjs_chain_sync(
    trimmed: &str,
    ssh_stdin: Vec<u8>,
    extra_env: &HashMap<String, String>,
) -> Option<qjs::QjsOutput> {
    try_execute_qjs_chain_with_hooks(trimmed, ssh_stdin, extra_env, None)
}

pub fn try_execute_qjs_chain_with_hooks(
    trimmed: &str,
    ssh_stdin: Vec<u8>,
    extra_env: &HashMap<String, String>,
    stream_hooks: Option<qjs::QjsStreamHooks>,
) -> Option<qjs::QjsOutput> {
    try_execute_qjs_chain_with_cwd_and_hooks(trimmed, None, ssh_stdin, extra_env, stream_hooks)
}

pub fn try_execute_qjs_chain_with_cwd_and_hooks(
    trimmed: &str,
    initial_cwd: Option<PathBuf>,
    ssh_stdin: Vec<u8>,
    extra_env: &HashMap<String, String>,
    stream_hooks: Option<qjs::QjsStreamHooks>,
) -> Option<qjs::QjsOutput> {
    if !command_contains_qjs(trimmed) {
        return None;
    }

    let segments = split_shell_chain(trimmed);
    let mut cwd = initial_cwd
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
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
                    let msg = format!(
                        "qjs: cannot chdir '{}': directory not found\n",
                        resolved.display()
                    );
                    if let Some(ref h) = stream_hooks {
                        if let Some(ref cb) = h.on_stderr {
                            cb(msg.as_bytes());
                        } else {
                            total_stderr.extend_from_slice(msg.as_bytes());
                        }
                    } else {
                        total_stderr.extend_from_slice(msg.as_bytes());
                    }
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

        let num_stages = stages.len();
        let mut pipe_buf: Option<Vec<u8>> = None;
        let mut pipe_exit: u32 = 0;
        for (idx, st) in stages.iter().enumerate() {
            let is_first = idx == 0;
            let is_last = idx + 1 == num_stages;
            let stage_in = if is_first {
                ssh_stdin_slot.take()
            } else {
                pipe_buf.take()
            };

            let stage_hooks = if is_last { stream_hooks.clone() } else { None };
            let out = match parse_qjs_stage(st) {
                Some(Ok(qjs_stage)) => {
                    run_qjs_stage_sync(qjs_stage, &cwd, &env_vars, stage_in, stage_hooks)
                }
                Some(Err(e)) => qjs::QjsOutput {
                    stdout: Vec::new(),
                    stderr: format!("{}\n", e).into_bytes(),
                    exit_code: 2,
                },
                None => {
                    run_companion_stage_sync(st, &cwd, &env_vars, stage_in.unwrap_or_default())
                }
            };

            if !out.stderr.is_empty() {
                if let Some(ref h) = stream_hooks {
                    if let Some(ref cb) = h.on_stderr {
                        cb(&out.stderr);
                    } else {
                        total_stderr.extend_from_slice(&out.stderr);
                    }
                } else {
                    total_stderr.extend_from_slice(&out.stderr);
                }
            }
            pipe_buf = Some(out.stdout);
            pipe_exit = out.exit_code;
        }

        if let Some(final_out) = pipe_buf {
            if !final_out.is_empty() {
                if let Some(ref h) = stream_hooks {
                    if let Some(ref cb) = h.on_stdout {
                        cb(&final_out);
                    } else {
                        total_stdout.extend_from_slice(&final_out);
                    }
                } else {
                    total_stdout.extend_from_slice(&final_out);
                }
            }
        }
        last_exit = pipe_exit;
    }

    Some(qjs::QjsOutput {
        stdout: total_stdout,
        stderr: total_stderr,
        exit_code: last_exit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_qjs_io_subsystem_raw_and_framed() {
        let base = HashMap::new();
        // Raw JS mode
        let (p1, in1, _) = parse_subsystem_payload(b"print('RAW')".to_vec(), &base).unwrap();
        assert_eq!(p1.source, qjs::QjsSource::Stdin);
        assert_eq!(in1, b"print('RAW')");

        // QJS1 framed mode
        let framed = b"QJS1\n{\"code\":\"print(ARGS[0]+'|'+env.get('K')+'|'+STDIN.trim())\",\"args\":[\"A1\"],\"env\":{\"K\":\"V1\"}}\nHELLO_SUB\n".to_vec();
        let (p2, in2, env2) = parse_subsystem_payload(framed, &base).unwrap();
        let out = qjs::execute_qjs(&p2, in2, &env2);
        assert_eq!(out.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "A1|V1|HELLO_SUB");
    }

    #[test]
    fn qjs_framing_and_shell_use_same_runtime_options() {
        let input = br#"QJS1
{"module":true,"std":true,"memory-limit":"32M","stack-size":1048576,"code":"import {sleepAsync} from 'qjs:os'; await sleepAsync(1); print(typeof bjson);"}
"#;
        let (framed, bytes, vars) = parse_subsystem_payload(input.to_vec(), &HashMap::new()).unwrap();
        let shell = parse_qjs_stage(r#"qjs -m --std --memory-limit 32M --stack-size 1M -"#).unwrap().unwrap();
        assert_eq!(shell.parsed.options, framed.options);
        let out = qjs::execute_qjs(&framed, bytes, &vars);
        assert_eq!((out.exit_code, &out.stdout[..], &out.stderr[..]), (0, &b"object\n"[..], &b""[..]));
        assert!(parse_subsystem_payload(b"QJS1\n{\"memory-limit\":\"2T\"}\n".to_vec(), &vars).is_err());
    }

    #[test]
    fn test_qjs_io_newline_single_amp_pipes_and_streaming() {
        let dir = env::temp_dir().join(format!("db-qjs-io-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Multi-line (newline-separated) cd + qjs
        let cmd_nl = format!("cd \"{}\"\nqjs -p \"env.cwd()\"", dir.display());
        let out_nl = try_execute_qjs_chain_sync(&cmd_nl, Vec::new(), &HashMap::new()).unwrap();
        assert_eq!(out_nl.exit_code, 0);
        assert!(String::from_utf8_lossy(&out_nl.stdout).contains("db-qjs-io-"));

        // 2. Single `&` separator
        let out_amp = try_execute_qjs_chain_sync(
            r#"qjs -e "print(1)" & qjs -e "print(2)""#,
            Vec::new(),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(out_amp.exit_code, 0);
        assert_eq!(String::from_utf8_lossy(&out_amp.stdout), "1\n2\n");

        // 3. Streaming hooks receive chunks directly without buffering
        let streamed = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let s_clone = streamed.clone();
        let hooks = qjs::QjsStreamHooks {
            on_stdout: Some(Arc::new(move |b: &[u8]| {
                s_clone.lock().unwrap().extend_from_slice(b);
            })),
            on_stderr: None,
        };
        let out_st = try_execute_qjs_chain_with_hooks(
            r#"qjs -e "print('STREAM_1'); print('STREAM_2');""#,
            Vec::new(),
            &HashMap::new(),
            Some(hooks),
        )
        .unwrap();
        assert_eq!(out_st.exit_code, 0);
        assert!(out_st.stdout.is_empty(), "streamed output should not duplicate in buffer");
        assert_eq!(
            String::from_utf8_lossy(&streamed.lock().unwrap()),
            "STREAM_1\nSTREAM_2\n"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
