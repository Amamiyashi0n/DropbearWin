use crate::exec::StdinEvent;
use russh::server::Handle;
use russh::{ChannelId, CryptoVec};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;

#[derive(Debug, PartialEq, Eq)]
pub struct ScpArgs {
    pub sink: bool,      // -t (upload to server)
    pub source: bool,    // -f (download from server)
    pub recursive: bool, // -r
    pub target_dir: bool, // -d
    pub target: String,
}

pub fn is_scp_command(cmd: &str) -> bool {
    let t = cmd.trim_start();
    t == "scp" || t.starts_with("scp ")
}

/// Parse `scp [-t|-f] [-r] [-p] [-d] [--] <target>` (preserving spaces in unquoted Windows paths).
pub fn parse_scp_command(cmd: &str) -> Result<ScpArgs, String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.trim().chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(&nc) = chars.peek() {
                    if nc == '"' || nc == '\\' {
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
                '\'' | '"' => quote = Some(c),
                '\\' => {
                    if let Some(&nc) = chars.peek() {
                        if nc == ' ' || nc == '\'' || nc == '"' {
                            cur.push(chars.next().unwrap());
                        } else {
                            cur.push(c);
                        }
                    } else {
                        cur.push(c);
                    }
                }
                ' ' | '\t' => {
                    if !cur.is_empty() {
                        parts.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in scp command".to_string());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.first().map(|s| s.as_str()) != Some("scp") {
        return Err("not an scp command".to_string());
    }

    let mut sink = false;
    let mut source = false;
    let mut recursive = false;
    let mut target_dir = false;
    let mut idx = 1usize;

    while idx < parts.len() {
        let a = &parts[idx];
        if a == "--" {
            idx += 1;
            break;
        }
        if !a.starts_with('-') || a.len() == 1 {
            break;
        }
        for ch in a[1..].chars() {
            match ch {
                't' => sink = true,
                'f' => source = true,
                'r' => recursive = true,
                'd' => target_dir = true,
                'p' | 'v' | 'q' => {}
                other => return Err(format!("unsupported scp flag -{}", other)),
            }
        }
        idx += 1;
    }

    if sink == source {
        return Err("scp requires exactly one of -t (sink) or -f (source)".to_string());
    }
    if idx >= parts.len() {
        return Err("scp missing target path".to_string());
    }
    let target = parts[idx..].join(" ");
    Ok(ScpArgs {
        sink,
        source,
        recursive,
        target_dir,
        target,
    })
}

pub fn normalize_scp_path(raw: &str) -> PathBuf {
    let s = raw.trim();
    if s.is_empty() || s == "." || s == "~" {
        return crate::sftp::default_transfer_dir();
    }
    let stripped = if s.len() >= 3
        && s.as_bytes()[0] == b'/'
        && s.as_bytes()[1].is_ascii_alphabetic()
        && s.as_bytes()[2] == b':'
    {
        &s[1..]
    } else {
        s
    };
    let replaced = stripped.replace('/', "\\");
    let is_win_abs = (replaced.len() >= 2
        && replaced.as_bytes()[0].is_ascii_alphabetic()
        && replaced.as_bytes()[1] == b':')
        || replaced.starts_with("\\\\");
    let p = PathBuf::from(&replaced);
    if is_win_abs || p.is_absolute() {
        p
    } else {
        crate::sftp::default_transfer_dir().join(p)
    }
}

struct ChannelReader {
    rx: mpsc::Receiver<StdinEvent>,
    buf: Vec<u8>,
    eof: bool,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<StdinEvent>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            eof: false,
        }
    }

    async fn fill(&mut self) -> bool {
        if self.eof {
            return false;
        }
        match self.rx.recv().await {
            Some(StdinEvent::Data(d)) => {
                self.buf.extend_from_slice(&d);
                true
            }
            Some(StdinEvent::Eof) | None => {
                self.eof = true;
                false
            }
        }
    }

    async fn read_byte(&mut self) -> Option<u8> {
        while self.buf.is_empty() {
            if !self.fill().await {
                return None;
            }
        }
        Some(self.buf.remove(0))
    }

    async fn read_line(&mut self) -> Option<String> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                let s = String::from_utf8_lossy(&line[..line.len().saturating_sub(1)])
                    .trim_end_matches('\r')
                    .to_string();
                return Some(s);
            }
            if !self.fill().await {
                if self.buf.is_empty() {
                    return None;
                }
                let line = std::mem::take(&mut self.buf);
                return Some(String::from_utf8_lossy(&line).into_owned());
            }
        }
    }

    async fn read_exact_into(&mut self, mut remaining: u64, file: &mut File) -> Result<(), String> {
        while remaining > 0 {
            if self.buf.is_empty() && !self.fill().await {
                return Err("unexpected EOF while receiving file data".to_string());
            }
            let take = (self.buf.len() as u64).min(remaining) as usize;
            file.write_all(&self.buf[..take])
                .map_err(|e| format!("write error: {}", e))?;
            self.buf.drain(..take);
            remaining -= take as u64;
        }
        Ok(())
    }
}

async fn send_ack(channel_id: ChannelId, handle: &Handle) -> Result<(), String> {
    handle
        .data(channel_id, CryptoVec::from_slice(&[0u8]))
        .await
        .map_err(|_| "channel send failed".to_string())
}

async fn send_err(channel_id: ChannelId, handle: &Handle, msg: &str) {
    let mut v = Vec::with_capacity(msg.len() + 2);
    v.push(1u8);
    v.extend_from_slice(msg.as_bytes());
    v.push(b'\n');
    let _ = handle.data(channel_id, CryptoVec::from_slice(&v)).await;
}

async fn expect_ack(reader: &mut ChannelReader) -> Result<(), String> {
    match reader.read_byte().await {
        Some(0) => Ok(()),
        Some(1) | Some(2) => {
            let msg = reader.read_line().await.unwrap_or_default();
            Err(format!("remote scp error: {}", msg))
        }
        Some(other) => Err(format!("unexpected scp response byte: {}", other)),
        None => Err("unexpected EOF waiting for scp ACK".to_string()),
    }
}

pub async fn run_scp(
    channel_id: ChannelId,
    handle: Handle,
    command: String,
    stdin_rx: mpsc::Receiver<StdinEvent>,
) {
    let args = match parse_scp_command(&command) {
        Ok(a) => a,
        Err(e) => {
            send_err(channel_id, &handle, &format!("scp: {}", e)).await;
            let _ = handle.exit_status_request(channel_id, 1).await;
            let _ = handle.eof(channel_id).await;
            let _ = handle.close(channel_id).await;
            return;
        }
    };

    let target = normalize_scp_path(&args.target);
    let mut reader = ChannelReader::new(stdin_rx);
    let res = if args.sink {
        run_sink(channel_id, &handle, &mut reader, &target, args.target_dir).await
    } else {
        run_source(channel_id, &handle, &mut reader, &target, args.recursive).await
    };

    let code = match res {
        Ok(()) => 0,
        Err(e) => {
            send_err(channel_id, &handle, &e).await;
            1
        }
    };
    let _ = handle.exit_status_request(channel_id, code).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

async fn run_sink(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    target: &Path,
    target_dir: bool,
) -> Result<(), String> {
    if target_dir && !target.is_dir() {
        return Err(format!("scp: {}: not a directory", target.display()));
    }
    let mut dir_stack: Vec<PathBuf> = vec![target.to_path_buf()];
    send_ack(channel_id, handle).await?;

    while let Some(line) = reader.read_line().await {
        if line.is_empty() {
            continue;
        }
        let mut chars = line.chars();
        let code = chars.next().unwrap();
        let rest = chars.as_str();
        match code {
            'T' => {
                // Timestamp directive: acknowledge and continue
                send_ack(channel_id, handle).await?;
            }
            'E' => {
                if dir_stack.len() > 1 {
                    dir_stack.pop();
                }
                send_ack(channel_id, handle).await?;
            }
            'D' => {
                let mut parts = rest.splitn(3, ' ');
                let _mode = parts.next();
                let _zero = parts.next();
                let name = parts
                    .next()
                    .ok_or_else(|| "scp: malformed D header".to_string())?;
                if name.contains('/') || name.contains('\\') || name == ".." {
                    return Err(format!("scp: invalid directory name '{}'", name));
                }
                let cur = dir_stack.last().unwrap();
                let next_dir = if dir_stack.len() == 1 && !target_dir && !cur.is_dir() {
                    cur.clone()
                } else {
                    cur.join(name)
                };
                fs::create_dir_all(&next_dir)
                    .map_err(|e| format!("scp: mkdir {}: {}", next_dir.display(), e))?;
                dir_stack.push(next_dir);
                send_ack(channel_id, handle).await?;
            }
            'C' => {
                let mut parts = rest.splitn(3, ' ');
                let _mode = parts.next();
                let size_str = parts
                    .next()
                    .ok_or_else(|| "scp: malformed C header".to_string())?;
                let name = parts
                    .next()
                    .ok_or_else(|| "scp: missing filename in C header".to_string())?;
                if name.contains('/') || name.contains('\\') || name == ".." {
                    return Err(format!("scp: invalid filename '{}'", name));
                }
                let size: u64 = size_str
                    .parse()
                    .map_err(|_| format!("scp: invalid file size '{}'", size_str))?;
                let cur = dir_stack.last().unwrap();
                let dest = if cur.is_dir() || target_dir || dir_stack.len() > 1 {
                    cur.join(name)
                } else {
                    cur.clone()
                };
                if let Some(parent) = dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let mut file = File::create(&dest)
                    .map_err(|e| format!("scp: create {}: {}", dest.display(), e))?;
                send_ack(channel_id, handle).await?;
                reader.read_exact_into(size, &mut file).await?;
                file.flush()
                    .map_err(|e| format!("scp: flush {}: {}", dest.display(), e))?;
                // Consume trailing NUL/status byte from sender
                match reader.read_byte().await {
                    Some(0) => {}
                    Some(1) | Some(2) => {
                        let msg = reader.read_line().await.unwrap_or_default();
                        return Err(format!("scp sender error: {}", msg));
                    }
                    _ => return Err("scp: missing trailing status byte".to_string()),
                }
                send_ack(channel_id, handle).await?;
            }
            '\x01' | '\x02' => {
                return Err(format!("scp client error: {}", rest));
            }
            _ => {
                return Err(format!("scp: unknown protocol directive '{}'", code));
            }
        }
    }
    Ok(())
}

async fn send_file(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    path: &Path,
) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("scp: stat {}: {}", path.display(), e))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("scp: invalid filename {}", path.display()))?;
    let header = format!("C0644 {} {}\n", meta.len(), name);
    handle
        .data(channel_id, CryptoVec::from_slice(header.as_bytes()))
        .await
        .map_err(|_| "channel send failed".to_string())?;
    expect_ack(reader).await?;

    let mut f = File::open(path).map_err(|e| format!("scp: open {}: {}", path.display(), e))?;
    let mut buf = vec![0u8; 32768];
    let mut remaining = meta.len();
    while remaining > 0 {
        let to_read = (buf.len() as u64).min(remaining) as usize;
        let n = f
            .read(&mut buf[..to_read])
            .map_err(|e| format!("scp: read {}: {}", path.display(), e))?;
        if n == 0 {
            return Err("scp: unexpected EOF reading local file".to_string());
        }
        handle
            .data(channel_id, CryptoVec::from_slice(&buf[..n]))
            .await
            .map_err(|_| "channel send failed".to_string())?;
        remaining -= n as u64;
    }
    send_ack(channel_id, handle).await?;
    expect_ack(reader).await?;
    Ok(())
}

async fn send_entry(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    path: &Path,
    recursive: bool,
) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("scp: {}: {}", path.display(), e))?;
    if meta.is_dir() {
        if !recursive {
            return Err(format!("scp: {}: not a regular file", path.display()));
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dir");
        let header = format!("D0755 0 {}\n", name);
        handle
            .data(channel_id, CryptoVec::from_slice(header.as_bytes()))
            .await
            .map_err(|_| "channel send failed".to_string())?;
        expect_ack(reader).await?;

        let entries = fs::read_dir(path)
            .map_err(|e| format!("scp: readdir {}: {}", path.display(), e))?;
        for item in entries.flatten() {
            Box::pin(send_entry(channel_id, handle, reader, &item.path(), true)).await?;
        }

        handle
            .data(channel_id, CryptoVec::from_slice(b"E\n"))
            .await
            .map_err(|_| "channel send failed".to_string())?;
        expect_ack(reader).await?;
        Ok(())
    } else {
        send_file(channel_id, handle, reader, path).await
    }
}

async fn run_source(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    target: &Path,
    recursive: bool,
) -> Result<(), String> {
    expect_ack(reader).await?;
    send_entry(channel_id, handle, reader, target, recursive).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_scp_sink_and_source() {
        let a = parse_scp_command("scp -t C:/Windows/Temp/foo.bin").unwrap();
        assert!(a.sink && !a.source && !a.recursive);
        assert_eq!(a.target, "C:/Windows/Temp/foo.bin");

        let b = parse_scp_command("scp -r -f \"C:\\Program Files\\DropbearWin\\test.txt\"").unwrap();
        assert!(b.source && b.recursive);
        assert_eq!(b.target, r"C:\Program Files\DropbearWin\test.txt");

        assert!(parse_scp_command("scp -t -f foo").is_err());
        assert!(parse_scp_command("scp -t").is_err());
    }

    #[test]
    fn test_normalize_scp_path() {
        let p = normalize_scp_path("/C:/Windows/Temp/a.bin");
        assert_eq!(p.to_string_lossy(), r"C:\Windows\Temp\a.bin");

        let def = crate::sftp::default_transfer_dir();
        assert_eq!(normalize_scp_path("."), def);
        assert_eq!(normalize_scp_path("rel.bin"), def.join("rel.bin"));
    }
}
