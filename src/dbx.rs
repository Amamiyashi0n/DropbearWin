use crate::sysinfo;
use russh::server::Handle;
use russh::{ChannelId, CryptoVec};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_ENV_VARS: usize = 256;
const MAX_ARGS: usize = 4096;

pub enum DbxEvent {
    Data(Vec<u8>),
    Eof,
}

#[derive(Debug)]
struct DbxRequest {
    program: String,
    cwd: String,
    env: Vec<(String, String)>,
    args: Vec<String>,
}

fn decode_base64(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut table = [255u8; 256];
    for (i, &b) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        table[b as usize] = i as u8;
    }
    let filtered: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if filtered.len() % 4 != 0 {
        return Err("invalid base64 length".to_string());
    }
    let mut out = Vec::with_capacity(filtered.len() * 3 / 4);
    for chunk in filtered.chunks_exact(4) {
        let a = table[chunk[0] as usize];
        let b = table[chunk[1] as usize];
        if a == 255 || b == 255 {
            return Err("invalid base64 character".to_string());
        }
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = table[chunk[2] as usize];
            if c == 255 {
                return Err("invalid base64 character".to_string());
            }
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = table[chunk[3] as usize];
                if d == 255 {
                    return Err("invalid base64 character".to_string());
                }
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

enum ParseState {
    NeedMore,
    Ready(DbxRequest, usize),
    Invalid(String),
}

fn try_parse_dbx(buf: &[u8]) -> ParseState {
    if buf.len() > MAX_REQUEST_BYTES {
        return ParseState::Invalid("DBX request exceeds 1 MiB".to_string());
    }
    if buf.len() < 4 {
        return ParseState::NeedMore;
    }
    let protocol = match &buf[0..4] {
        b"DBX2" => 2u8,
        b"DBX1" => 1u8,
        _ => return ParseState::Invalid("invalid DBX magic (expected DBX1 or DBX2)".to_string()),
    };
    let mut pos = 4usize;

    let read_u32 = |buf: &[u8], pos: &mut usize| -> Option<u32> {
        let s = buf.get(*pos..*pos + 4)?;
        *pos += 4;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    };

    let read_field = |buf: &[u8], pos: &mut usize| -> Result<Option<String>, String> {
        let len = match read_u32(buf, pos) {
            Some(n) => n as usize,
            None => return Ok(None),
        };
        if len > MAX_REQUEST_BYTES {
            return Err("DBX field too large".to_string());
        }
        let raw = match buf.get(*pos..*pos + len) {
            Some(s) => s,
            None => return Ok(None),
        };
        *pos += len;
        let bytes = if protocol == 2 {
            decode_base64(raw)?
        } else {
            raw.to_vec()
        };
        if bytes.contains(&0) {
            return Err("DBX field contains NUL byte".to_string());
        }
        let text = String::from_utf8(bytes).map_err(|_| "DBX field is not valid UTF-8".to_string())?;
        Ok(Some(text))
    };

    let program = match read_field(buf, &mut pos) {
        Ok(Some(s)) => s,
        Ok(None) => return ParseState::NeedMore,
        Err(e) => return ParseState::Invalid(e),
    };
    if program.is_empty() {
        return ParseState::Invalid("DBX program must not be empty".to_string());
    }

    let cwd = match read_field(buf, &mut pos) {
        Ok(Some(s)) => s,
        Ok(None) => return ParseState::NeedMore,
        Err(e) => return ParseState::Invalid(e),
    };

    let env_count = match read_u32(buf, &mut pos) {
        Some(n) => n as usize,
        None => return ParseState::NeedMore,
    };
    if env_count > MAX_ENV_VARS {
        return ParseState::Invalid(format!("too many env vars: {}", env_count));
    }
    let mut env = Vec::with_capacity(env_count);
    for _ in 0..env_count {
        let k = match read_field(buf, &mut pos) {
            Ok(Some(s)) => s,
            Ok(None) => return ParseState::NeedMore,
            Err(e) => return ParseState::Invalid(e),
        };
        if k.is_empty() || k.contains('=') {
            return ParseState::Invalid(format!("invalid env var name: {}", k));
        }
        let v = match read_field(buf, &mut pos) {
            Ok(Some(s)) => s,
            Ok(None) => return ParseState::NeedMore,
            Err(e) => return ParseState::Invalid(e),
        };
        env.push((k, v));
    }

    let arg_count = match read_u32(buf, &mut pos) {
        Some(n) => n as usize,
        None => return ParseState::NeedMore,
    };
    if arg_count > MAX_ARGS {
        return ParseState::Invalid(format!("too many arguments: {}", arg_count));
    }
    let mut args = Vec::with_capacity(arg_count);
    for _ in 0..arg_count {
        let a = match read_field(buf, &mut pos) {
            Ok(Some(s)) => s,
            Ok(None) => return ParseState::NeedMore,
            Err(e) => return ParseState::Invalid(e),
        };
        args.push(a);
    }

    ParseState::Ready(
        DbxRequest {
            program,
            cwd,
            env,
            args,
        },
        pos,
    )
}

async fn fail_channel(channel_id: ChannelId, handle: &Handle, msg: &str, code: u32) {
    let line = format!("dropbear-exec-v1: {}\n", msg);
    let _ = handle
        .extended_data(channel_id, 1, CryptoVec::from_slice(line.as_bytes()))
        .await;
    let _ = handle.exit_status_request(channel_id, code).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

pub async fn run_dbx_session(
    channel_id: ChannelId,
    handle: Handle,
    ssh_user: String,
    session_env: HashMap<String, String>,
    mut rx: mpsc::Receiver<DbxEvent>,
) {
    let mut hdr_buf: Vec<u8> = Vec::new();
    let mut got_eof = false;
    let (req, consumed) = loop {
        match try_parse_dbx(&hdr_buf) {
            ParseState::Ready(req, consumed) => break (req, consumed),
            ParseState::Invalid(e) => {
                fail_channel(channel_id, &handle, &e, 2).await;
                return;
            }
            ParseState::NeedMore => {
                if got_eof {
                    fail_channel(channel_id, &handle, "truncated DBX request header", 2).await;
                    return;
                }
                match rx.recv().await {
                    Some(DbxEvent::Data(chunk)) => hdr_buf.extend_from_slice(&chunk),
                    Some(DbxEvent::Eof) | None => got_eof = true,
                }
            }
        }
    };

    let trailing_stdin = hdr_buf.split_off(consumed);

    // Direct in-process QuickJS-NG (`qjs` / `qjs.exe`) execution — zero cmd.exe / zero external spawn
    if crate::qjs::is_qjs_program(&req.program) {
        let mut parsed = match crate::qjs::parse_qjs_args(&req.args) {
            Ok(p) => p,
            Err(e) => {
                fail_channel(channel_id, &handle, &e, 2).await;
                return;
            }
        };
        if !req.cwd.is_empty() && parsed.cwd.is_none() {
            if !Path::new(&req.cwd).is_dir() {
                fail_channel(
                    channel_id,
                    &handle,
                    &format!("working directory does not exist: {}", req.cwd),
                    1,
                )
                .await;
                return;
            }
            parsed.cwd = Some(std::path::PathBuf::from(&req.cwd));
        }

        let mut merged_env = session_env;
        for (k, v) in req.env {
            merged_env.insert(k, v);
        }
        merged_env.entry("USER".to_string()).or_insert(ssh_user);

        let mut stdin_bytes = trailing_stdin;
        if parsed.read_stdin {
            if !got_eof {
                while let Some(ev) = rx.recv().await {
                    match ev {
                        DbxEvent::Data(b) => {
                            if stdin_bytes.len() + b.len() <= 16 * 1024 * 1024 {
                                stdin_bytes.extend_from_slice(&b);
                            }
                        }
                        DbxEvent::Eof => break,
                    }
                }
            }
        }

        let res = tokio::task::spawn_blocking(move || {
            crate::qjs::execute_qjs(&parsed, stdin_bytes, &merged_env)
        })
        .await
        .unwrap_or_else(|_| crate::qjs::QjsOutput {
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

    let mut cmd = Command::new(&req.program);
    cmd.args(&req.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PATH", sysinfo::live_path())
        .env("USER", &ssh_user);

    if !req.cwd.is_empty() {
        if !Path::new(&req.cwd).is_dir() {
            fail_channel(
                channel_id,
                &handle,
                &format!("working directory does not exist: {}", req.cwd),
                1,
            )
            .await;
            return;
        }
        cmd.current_dir(&req.cwd);
    }

    for (k, v) in session_env {
        cmd.env(k, v);
    }
    for (k, v) in req.env {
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
            fail_channel(
                channel_id,
                &handle,
                &format!("failed to spawn '{}': {}", req.program, e),
                127,
            )
            .await;
            return;
        }
    };

    let child_stdin = child.stdin.take();
    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let in_task = tokio::spawn(async move {
        let mut sin = child_stdin;
        if !trailing_stdin.is_empty() {
            if let Some(ref mut w) = sin {
                if w.write_all(&trailing_stdin).await.is_err() {
                    sin = None;
                } else {
                    let _ = w.flush().await;
                }
            }
        }
        if !got_eof {
            while let Some(ev) = rx.recv().await {
                match ev {
                    DbxEvent::Data(bytes) => {
                        if let Some(ref mut w) = sin {
                            if w.write_all(&bytes).await.is_err() {
                                sin = None;
                            } else {
                                let _ = w.flush().await;
                            }
                        }
                    }
                    DbxEvent::Eof => {
                        sin = None;
                        break;
                    }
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

    let _ = handle.exit_status_request(channel_id, exit_code).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_base64() {
        assert_eq!(decode_base64(b"SGVsbG8=").unwrap(), b"Hello");
        assert_eq!(decode_base64(b"5Lit5paH").unwrap(), "中文".as_bytes());
        assert!(decode_base64(b"abc").is_err());
    }

    #[test]
    fn test_parse_dbx2_with_trailing_stdin() {
        let mut wire = Vec::new();
        wire.extend_from_slice(b"DBX2");
        let put_s = |w: &mut Vec<u8>, b64: &[u8]| {
            w.extend_from_slice(&(b64.len() as u32).to_be_bytes());
            w.extend_from_slice(b64);
        };
        put_s(&mut wire, b"Y21kLmV4ZQ=="); // cmd.exe
        put_s(&mut wire, b"");             // cwd
        wire.extend_from_slice(&1u32.to_be_bytes()); // 1 env
        put_s(&mut wire, b"Sw==");         // K
        put_s(&mut wire, b"Vg==");         // V
        wire.extend_from_slice(&1u32.to_be_bytes()); // 1 arg
        put_s(&mut wire, b"L2M=");         // /c
        let hdr_len = wire.len();
        wire.extend_from_slice(b"RAW_STDIN");

        match try_parse_dbx(&wire) {
            ParseState::Ready(req, consumed) => {
                assert_eq!(consumed, hdr_len);
                assert_eq!(req.program, "cmd.exe");
                assert_eq!(req.env, vec![("K".to_string(), "V".to_string())]);
                assert_eq!(req.args, vec!["/c".to_string()]);
                assert_eq!(&wire[consumed..], b"RAW_STDIN");
            }
            _ => panic!("expected ParseState::Ready"),
        }
    }
}
