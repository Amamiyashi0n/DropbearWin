use crate::exec::StdinEvent;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use russh::server::Handle;
use russh::{ChannelId, CryptoVec};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ScpArgs {
    pub sink: bool,       // -t (upload to server)
    pub source: bool,     // -f (download from server)
    pub recursive: bool,  // -r
    pub target_dir: bool, // -d
    pub compress: bool,   // -z / -C (compress-to-disk before transfer / decompress staged upload)
    pub target: String,
}

pub fn is_scp_command(cmd: &str) -> bool {
    let t = cmd.trim_start();
    t == "scp" || t.starts_with("scp ")
}

/// Parse `scp [-t|-f] [-r] [-p] [-d] [-z|-C] [--] <target>` (preserving spaces in unquoted Windows paths).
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
    let mut compress = false;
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
                'z' | 'C' => compress = true,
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
        compress,
        target,
    })
}

fn normalize_scp_path(raw: &str, cwd: Option<&Path>) -> PathBuf {
    let s = raw.trim();
    let base = || cwd.map(Path::to_path_buf).unwrap_or_else(crate::sftp::default_transfer_dir);
    if s == "~" {
        return crate::sftp::default_transfer_dir();
    }
    if s.is_empty() || s == "." {
        return base();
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
        base().join(p)
    }
}

/// Compress `src` with gzip into a staged temporary file under `stage_dir` before transfer.
/// Returns `(staged_gz_path, original_bytes, compressed_bytes)`.
pub fn compress_file_to_staged_gz(
    src: &Path,
    stage_dir: &Path,
) -> Result<(PathBuf, u64, u64), String> {
    let _ = fs::create_dir_all(stage_dir);
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let staged = stage_dir.join(format!("dropbear-scp-z-out-{}-{}.gz", std::process::id(), seq));

    let in_file =
        File::open(src).map_err(|e| format!("scp -z: open {}: {}", src.display(), e))?;
    let raw_size = in_file
        .metadata()
        .map_err(|e| format!("scp -z: stat {}: {}", src.display(), e))?
        .len();
    let out_file =
        File::create(&staged).map_err(|e| format!("scp -z: create stage {}: {}", staged.display(), e))?;

    let mut reader = BufReader::with_capacity(65536, in_file);
    let mut encoder = GzEncoder::new(BufWriter::with_capacity(65536, out_file), Compression::default());
    if let Err(e) = std::io::copy(&mut reader, &mut encoder) {
        let _ = fs::remove_file(&staged);
        return Err(format!("scp -z: gzip compress {}: {}", src.display(), e));
    }
    let mut bw = match encoder.finish() {
        Ok(w) => w,
        Err(e) => {
            let _ = fs::remove_file(&staged);
            return Err(format!("scp -z: gzip finish {}: {}", src.display(), e));
        }
    };
    if let Err(e) = bw.flush() {
        let _ = fs::remove_file(&staged);
        return Err(format!("scp -z: flush stage {}: {}", staged.display(), e));
    }
    drop(bw);

    let gz_size = fs::metadata(&staged)
        .map_err(|e| {
            let _ = fs::remove_file(&staged);
            format!("scp -z: stat stage {}: {}", staged.display(), e)
        })?
        .len();
    Ok((staged, raw_size, gz_size))
}

/// Validate gzip magic (1f 8b) and decompress a staged `.gz` file atomically to `dst`.
pub fn decompress_staged_gz_to_file(gz_path: &Path, dst: &Path) -> Result<u64, String> {
    let mut probe = File::open(gz_path)
        .map_err(|e| format!("scp -z: open staged gz {}: {}", gz_path.display(), e))?;
    let mut magic = [0u8; 2];
    probe
        .read_exact(&mut magic)
        .map_err(|e| format!("scp -z: invalid/truncated gzip payload: {}", e))?;
    if magic != [0x1f, 0x8b] {
        return Err("scp -z: uploaded payload is not valid gzip (missing 1f 8b header)".to_string());
    }
    drop(probe);

    if let Some(parent) = dst.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dst = dst.with_file_name(format!(
        "{}.scp-z-tmp-{}-{}",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
        seq
    ));

    let in_file = File::open(gz_path)
        .map_err(|e| format!("scp -z: reopen staged gz {}: {}", gz_path.display(), e))?;
    let out_file = File::create(&tmp_dst)
        .map_err(|e| format!("scp -z: create {}: {}", tmp_dst.display(), e))?;

    let mut decoder = GzDecoder::new(BufReader::with_capacity(65536, in_file));
    let mut writer = BufWriter::with_capacity(65536, out_file);
    let written = match std::io::copy(&mut decoder, &mut writer) {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&tmp_dst);
            return Err(format!("scp -z: gzip decompress failed: {}", e));
        }
    };
    if let Err(e) = writer.flush() {
        let _ = fs::remove_file(&tmp_dst);
        return Err(format!("scp -z: flush {}: {}", tmp_dst.display(), e));
    }
    drop(writer);

    if fs::rename(&tmp_dst, dst).is_err() {
        let _ = fs::remove_file(dst);
        if let Err(e) = fs::rename(&tmp_dst, dst) {
            let _ = fs::remove_file(&tmp_dst);
            return Err(format!("scp -z: move {} -> {}: {}", tmp_dst.display(), dst.display(), e));
        }
    }
    Ok(written)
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
    cwd: Option<&Path>,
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

    let target = normalize_scp_path(&args.target, cwd);
    let mut reader = ChannelReader::new(stdin_rx);
    let res = if args.sink {
        run_sink(channel_id, &handle, &mut reader, &target, args.target_dir, args.compress).await
    } else {
        run_source(channel_id, &handle, &mut reader, &target, args.recursive, args.compress).await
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
    compress: bool,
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
                    let final_name = if compress {
                        name.strip_suffix(".gz").unwrap_or(name)
                    } else {
                        name
                    };
                    cur.join(final_name)
                } else {
                    cur.clone()
                };
                if let Some(parent) = dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }

                if compress {
                    // Stage compressed payload to disk first, then validate & decompress atomically.
                    let stage_dir = crate::sftp::default_transfer_dir();
                    let _ = fs::create_dir_all(&stage_dir);
                    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
                    let stage_path = stage_dir.join(format!(
                        "dropbear-scp-z-in-{}-{}.gz",
                        std::process::id(),
                        seq
                    ));
                    let _guard = TempFileGuard(stage_path.clone());
                    let mut stage_file = File::create(&stage_path)
                        .map_err(|e| format!("scp -z: create stage {}: {}", stage_path.display(), e))?;
                    send_ack(channel_id, handle).await?;
                    reader.read_exact_into(size, &mut stage_file).await?;
                    stage_file
                        .flush()
                        .map_err(|e| format!("scp -z: flush stage {}: {}", stage_path.display(), e))?;
                    drop(stage_file);

                    match reader.read_byte().await {
                        Some(0) => {}
                        Some(1) | Some(2) => {
                            let msg = reader.read_line().await.unwrap_or_default();
                            return Err(format!("scp sender error: {}", msg));
                        }
                        _ => return Err("scp: missing trailing status byte".to_string()),
                    }
                    decompress_staged_gz_to_file(&stage_path, &dest)?;
                    send_ack(channel_id, handle).await?;
                } else {
                    let mut file = File::create(&dest)
                        .map_err(|e| format!("scp: create {}: {}", dest.display(), e))?;
                    send_ack(channel_id, handle).await?;
                    reader.read_exact_into(size, &mut file).await?;
                    file.flush()
                        .map_err(|e| format!("scp: flush {}: {}", dest.display(), e))?;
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

async fn send_file_stream(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    disk_path: &Path,
    wire_name: &str,
    wire_len: u64,
) -> Result<(), String> {
    let header = format!("C0644 {} {}\n", wire_len, wire_name);
    handle
        .data(channel_id, CryptoVec::from_slice(header.as_bytes()))
        .await
        .map_err(|_| "channel send failed".to_string())?;
    expect_ack(reader).await?;

    let mut f =
        File::open(disk_path).map_err(|e| format!("scp: open {}: {}", disk_path.display(), e))?;
    let mut buf = vec![0u8; 32768];
    let mut remaining = wire_len;
    while remaining > 0 {
        let to_read = (buf.len() as u64).min(remaining) as usize;
        let n = f
            .read(&mut buf[..to_read])
            .map_err(|e| format!("scp: read {}: {}", disk_path.display(), e))?;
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

async fn send_file(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    path: &Path,
    compress: bool,
) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("scp: invalid filename {}", path.display()))?;
    if compress {
        // Compress to staged temp .gz on disk first, then stream exact compressed bytes.
        let stage_dir = crate::sftp::default_transfer_dir();
        let (staged_gz, _raw_len, gz_len) = compress_file_to_staged_gz(path, &stage_dir)?;
        let _guard = TempFileGuard(staged_gz.clone());
        let wire_name = if name.ends_with(".gz") {
            name.to_string()
        } else {
            format!("{}.gz", name)
        };
        send_file_stream(channel_id, handle, reader, &staged_gz, &wire_name, gz_len).await
    } else {
        let meta =
            fs::metadata(path).map_err(|e| format!("scp: stat {}: {}", path.display(), e))?;
        send_file_stream(channel_id, handle, reader, path, name, meta.len()).await
    }
}

async fn send_entry(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    path: &Path,
    recursive: bool,
    compress: bool,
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
            Box::pin(send_entry(channel_id, handle, reader, &item.path(), true, compress)).await?;
        }

        handle
            .data(channel_id, CryptoVec::from_slice(b"E\n"))
            .await
            .map_err(|_| "channel send failed".to_string())?;
        expect_ack(reader).await?;
        Ok(())
    } else {
        send_file(channel_id, handle, reader, path, compress).await
    }
}

async fn run_source(
    channel_id: ChannelId,
    handle: &Handle,
    reader: &mut ChannelReader,
    target: &Path,
    recursive: bool,
    compress: bool,
) -> Result<(), String> {
    expect_ack(reader).await?;
    send_entry(channel_id, handle, reader, target, recursive, compress).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_scp_sink_and_source() {
        let a = parse_scp_command("scp -t C:/Windows/Temp/foo.bin").unwrap();
        assert!(a.sink && !a.source && !a.recursive && !a.compress);
        assert_eq!(a.target, "C:/Windows/Temp/foo.bin");

        let b = parse_scp_command("scp -r -f \"C:\\Program Files\\DropbearWin\\test.txt\"").unwrap();
        assert!(b.source && b.recursive && !b.compress);
        assert_eq!(b.target, r"C:\Program Files\DropbearWin\test.txt");

        let z = parse_scp_command("scp -zr -f C:/logs/app.log").unwrap();
        assert!(z.source && z.recursive && z.compress);
        assert_eq!(z.target, "C:/logs/app.log");

        let c = parse_scp_command("scp -Ct C:/Temp/out.bin").unwrap();
        assert!(c.sink && c.compress);
        assert_eq!(c.target, "C:/Temp/out.bin");

        assert!(parse_scp_command("scp -t -f foo").is_err());
        assert!(parse_scp_command("scp -t").is_err());
    }

    #[test]
    fn test_normalize_scp_path() {
        assert_eq!(
            normalize_scp_path("/C:/Windows/Temp/a.txt", None),
            PathBuf::from(r"C:\Windows\Temp\a.txt")
        );
        assert_eq!(
            normalize_scp_path("C:/Temp/file.bin", None),
            PathBuf::from(r"C:\Temp\file.bin")
        );
    }

    #[test]
    fn test_scp_compress_stage_and_decompress_roundtrip() {
        let base = std::env::temp_dir().join(format!("dropbear-scp-z-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let src = base.join("sample.log");
        let payload = "DropbearWin low-bandwidth compressed SCP test line\n".repeat(400);
        fs::write(&src, payload.as_bytes()).unwrap();

        let (staged_gz, raw_len, gz_len) = compress_file_to_staged_gz(&src, &base).unwrap();
        assert_eq!(raw_len, payload.len() as u64);
        assert!(gz_len < raw_len / 5, "expected high compression ratio: {} -> {}", raw_len, gz_len);
        assert!(staged_gz.is_file());

        let dst = base.join("restored.log");
        let restored_len = decompress_staged_gz_to_file(&staged_gz, &dst).unwrap();
        assert_eq!(restored_len, raw_len);
        assert_eq!(fs::read(&dst).unwrap(), payload.as_bytes());

        // Reject invalid non-gzip payload
        let bogus = base.join("bogus.gz");
        fs::write(&bogus, b"not a gzip stream").unwrap();
        assert!(decompress_staged_gz_to_file(&bogus, &base.join("bad.out")).is_err());

        let _ = fs::remove_dir_all(&base);
    }
}
