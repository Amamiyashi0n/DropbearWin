use russh::server::Handle;
use russh::{ChannelId, CryptoVec};
use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use tokio::sync::mpsc;

const SSH_FXP_INIT: u8 = 1;
const SSH_FXP_VERSION: u8 = 2;
const SSH_FXP_OPEN: u8 = 3;
const SSH_FXP_CLOSE: u8 = 4;
const SSH_FXP_READ: u8 = 5;
const SSH_FXP_WRITE: u8 = 6;
const SSH_FXP_LSTAT: u8 = 7;
const SSH_FXP_FSTAT: u8 = 8;
const SSH_FXP_SETSTAT: u8 = 9;
const SSH_FXP_FSETSTAT: u8 = 10;
const SSH_FXP_OPENDIR: u8 = 11;
const SSH_FXP_READDIR: u8 = 12;
const SSH_FXP_REMOVE: u8 = 13;
const SSH_FXP_MKDIR: u8 = 14;
const SSH_FXP_RMDIR: u8 = 15;
const SSH_FXP_REALPATH: u8 = 16;
const SSH_FXP_STAT: u8 = 17;
const SSH_FXP_RENAME: u8 = 18;
const SSH_FXP_STATUS: u8 = 101;
const SSH_FXP_HANDLE: u8 = 102;
const SSH_FXP_DATA: u8 = 103;
const SSH_FXP_NAME: u8 = 104;
const SSH_FXP_ATTRS: u8 = 105;

const SSH_FX_OK: u32 = 0;
const SSH_FX_EOF: u32 = 1;
const SSH_FX_NO_SUCH_FILE: u32 = 2;
const SSH_FX_PERMISSION_DENIED: u32 = 3;
const SSH_FX_FAILURE: u32 = 4;
const SSH_FX_BAD_MESSAGE: u32 = 5;
const SSH_FX_OP_UNSUPPORTED: u32 = 8;

const SSH_FXF_READ: u32 = 0x01;
const SSH_FXF_WRITE: u32 = 0x02;
const SSH_FXF_APPEND: u32 = 0x04;
const SSH_FXF_CREAT: u32 = 0x08;
const SSH_FXF_TRUNC: u32 = 0x10;
const SSH_FXF_EXCL: u32 = 0x20;

const SSH_FILEXFER_ATTR_SIZE: u32 = 0x01;
const SSH_FILEXFER_ATTR_PERMISSIONS: u32 = 0x04;
const SSH_FILEXFER_ATTR_ACMODTIME: u32 = 0x08;

struct DirState {
    entries: Vec<(String, String, fs::Metadata)>,
    sent: bool,
}

enum OpenHandle {
    File(File),
    Dir(DirState),
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn u32(&mut self) -> Option<u32> {
        let s = self.buf.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn u64(&mut self) -> Option<u64> {
        let s = self.buf.get(self.pos..self.pos + 8)?;
        self.pos += 8;
        Some(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        let s = self.buf.get(self.pos..self.pos + n)?;
        self.pos += n;
        Some(s)
    }
    fn string(&mut self) -> Option<String> {
        Some(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_bytes(out, s.as_bytes());
}

fn put_attrs(out: &mut Vec<u8>, meta: &fs::Metadata) {
    let flags = SSH_FILEXFER_ATTR_SIZE | SSH_FILEXFER_ATTR_PERMISSIONS | SSH_FILEXFER_ATTR_ACMODTIME;
    put_u32(out, flags);
    put_u64(out, meta.len());
    let mode: u32 = if meta.is_dir() {
        0o040755
    } else if meta.file_type().is_symlink() {
        0o120777
    } else if meta.permissions().readonly() {
        0o100444
    } else {
        0o100644
    };
    put_u32(out, mode);
    let atime = meta
        .accessed()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    put_u32(out, atime);
    put_u32(out, mtime);
}

fn build_packet(ptype: u8, body: &[u8]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(5 + body.len());
    put_u32(&mut pkt, (1 + body.len()) as u32);
    pkt.push(ptype);
    pkt.extend_from_slice(body);
    pkt
}

fn status_packet(req_id: u32, code: u32, msg: &str) -> Vec<u8> {
    let mut b = Vec::with_capacity(16 + msg.len());
    put_u32(&mut b, req_id);
    put_u32(&mut b, code);
    put_str(&mut b, msg);
    put_str(&mut b, "en");
    build_packet(SSH_FXP_STATUS, &b)
}

fn map_io_err(e: &std::io::Error) -> u32 {
    match e.kind() {
        std::io::ErrorKind::NotFound => SSH_FX_NO_SUCH_FILE,
        std::io::ErrorKind::PermissionDenied => SSH_FX_PERMISSION_DENIED,
        _ => SSH_FX_FAILURE,
    }
}

pub fn default_transfer_dir() -> PathBuf {
    let dir = env::temp_dir();
    let _ = fs::create_dir_all(&dir);
    let s = dir.to_string_lossy();
    let trimmed = s.trim_end_matches(|c| c == '\\' || c == '/');
    if trimmed.is_empty() {
        dir
    } else if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        PathBuf::from(format!("{}\\", trimmed))
    } else {
        PathBuf::from(trimmed)
    }
}

fn normalize_win_path(raw: &str, base: &Path) -> PathBuf {
    let s = raw.trim();
    if s.is_empty() || s == "." || s == "~" {
        return base.to_path_buf();
    }
    // Handle /C:/foo or /C:\foo sent by OpenSSH sftp clients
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
        base.join(p)
    }
}

fn to_sftp_display_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let cleaned = s.strip_prefix("//?/").unwrap_or(&s);
    if cleaned.len() >= 2 && cleaned.as_bytes()[1] == b':' {
        format!("/{}", cleaned)
    } else {
        cleaned.to_string()
    }
}

fn format_longname(name: &str, meta: &fs::Metadata) -> String {
    let perm = if meta.is_dir() {
        "drwxr-xr-x"
    } else {
        "-rw-r--r--"
    };
    format!("{} 1 owner group {:>10} Jan 01 00:00 {}", perm, meta.len(), name)
}

pub async fn run_sftp_session(
    channel_id: ChannelId,
    handle: Handle,
    mut rx: mpsc::Receiver<Vec<u8>>,
) {
    let base_dir = default_transfer_dir();
    let mut handles: HashMap<String, OpenHandle> = HashMap::new();
    let mut next_hid: u64 = 1;
    let mut buf: Vec<u8> = Vec::new();

    while let Some(chunk) = rx.recv().await {
        buf.extend_from_slice(&chunk);
        while buf.len() >= 4 {
            let pkt_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if pkt_len == 0 || pkt_len > 16 * 1024 * 1024 {
                let _ = handle.eof(channel_id).await;
                let _ = handle.close(channel_id).await;
                return;
            }
            if buf.len() < 4 + pkt_len {
                break;
            }
            let pkt: Vec<u8> = buf.drain(..4 + pkt_len).collect();
            let ptype = pkt[4];
            let payload = &pkt[5..];
            let resp = handle_packet(ptype, payload, &base_dir, &mut handles, &mut next_hid);
            if handle
                .data(channel_id, CryptoVec::from_slice(&resp))
                .await
                .is_err()
            {
                return;
            }
        }
    }
    let _ = handle.exit_status_request(channel_id, 0).await;
    let _ = handle.eof(channel_id).await;
    let _ = handle.close(channel_id).await;
}

fn handle_packet(
    ptype: u8,
    payload: &[u8],
    base_dir: &Path,
    handles: &mut HashMap<String, OpenHandle>,
    next_hid: &mut u64,
) -> Vec<u8> {
    if ptype == SSH_FXP_INIT {
        let mut b = Vec::with_capacity(4);
        put_u32(&mut b, 3); // SFTP v3
        return build_packet(SSH_FXP_VERSION, &b);
    }

    let mut r = Reader::new(payload);
    let req_id = match r.u32() {
        Some(id) => id,
        None => return status_packet(0, SSH_FX_BAD_MESSAGE, "missing request id"),
    };

    match ptype {
        SSH_FXP_REALPATH => {
            let raw = r.string().unwrap_or_default();
            let target = normalize_win_path(&raw, base_dir);
            let resolved = fs::canonicalize(&target).unwrap_or(target);
            let disp = to_sftp_display_path(&resolved);
            let mut b = Vec::new();
            put_u32(&mut b, req_id);
            put_u32(&mut b, 1);
            put_str(&mut b, &disp);
            put_str(&mut b, &disp);
            put_u32(&mut b, 0);
            build_packet(SSH_FXP_NAME, &b)
        }
        SSH_FXP_STAT | SSH_FXP_LSTAT => {
            let raw = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing path"),
            };
            let p = normalize_win_path(&raw, base_dir);
            let meta_res = if ptype == SSH_FXP_LSTAT {
                fs::symlink_metadata(&p)
            } else {
                fs::metadata(&p)
            };
            match meta_res {
                Ok(m) => {
                    let mut b = Vec::new();
                    put_u32(&mut b, req_id);
                    put_attrs(&mut b, &m);
                    build_packet(SSH_FXP_ATTRS, &b)
                }
                Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
            }
        }
        SSH_FXP_FSTAT => {
            let hid = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing handle"),
            };
            match handles.get(&hid) {
                Some(OpenHandle::File(f)) => match f.metadata() {
                    Ok(m) => {
                        let mut b = Vec::new();
                        put_u32(&mut b, req_id);
                        put_attrs(&mut b, &m);
                        build_packet(SSH_FXP_ATTRS, &b)
                    }
                    Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
                },
                _ => status_packet(req_id, SSH_FX_FAILURE, "invalid handle"),
            }
        }
        SSH_FXP_OPEN => {
            let raw = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing path"),
            };
            let pflags = match r.u32() {
                Some(f) => f,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing pflags"),
            };
            let p = normalize_win_path(&raw, base_dir);
            let mut opts = OpenOptions::new();
            opts.read((pflags & SSH_FXF_READ) != 0 || (pflags & SSH_FXF_WRITE) == 0);
            opts.write((pflags & SSH_FXF_WRITE) != 0);
            opts.append((pflags & SSH_FXF_APPEND) != 0);
            if (pflags & SSH_FXF_CREAT) != 0 {
                if (pflags & SSH_FXF_EXCL) != 0 {
                    opts.create_new(true);
                } else {
                    opts.create(true);
                }
            }
            if (pflags & SSH_FXF_TRUNC) != 0 {
                opts.truncate(true);
            }
            match opts.open(&p) {
                Ok(f) => {
                    let hid = format!("f{}", *next_hid);
                    *next_hid += 1;
                    handles.insert(hid.clone(), OpenHandle::File(f));
                    let mut b = Vec::new();
                    put_u32(&mut b, req_id);
                    put_str(&mut b, &hid);
                    build_packet(SSH_FXP_HANDLE, &b)
                }
                Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
            }
        }
        SSH_FXP_READ => {
            let hid = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing handle"),
            };
            let offset = match r.u64() {
                Some(v) => v,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing offset"),
            };
            let len = match r.u32() {
                Some(v) => (v as usize).min(256 * 1024),
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing len"),
            };
            match handles.get_mut(&hid) {
                Some(OpenHandle::File(f)) => {
                    if let Err(e) = f.seek(SeekFrom::Start(offset)) {
                        return status_packet(req_id, map_io_err(&e), &e.to_string());
                    }
                    let mut data = vec![0u8; len];
                    match f.read(&mut data) {
                        Ok(0) => status_packet(req_id, SSH_FX_EOF, "EOF"),
                        Ok(n) => {
                            let mut b = Vec::with_capacity(8 + n);
                            put_u32(&mut b, req_id);
                            put_bytes(&mut b, &data[..n]);
                            build_packet(SSH_FXP_DATA, &b)
                        }
                        Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
                    }
                }
                _ => status_packet(req_id, SSH_FX_FAILURE, "invalid file handle"),
            }
        }
        SSH_FXP_WRITE => {
            let hid = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing handle"),
            };
            let offset = match r.u64() {
                Some(v) => v,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing offset"),
            };
            let data = match r.bytes() {
                Some(d) => d,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing data"),
            };
            match handles.get_mut(&hid) {
                Some(OpenHandle::File(f)) => {
                    if let Err(e) = f.seek(SeekFrom::Start(offset)) {
                        return status_packet(req_id, map_io_err(&e), &e.to_string());
                    }
                    match f.write_all(data) {
                        Ok(()) => status_packet(req_id, SSH_FX_OK, "ok"),
                        Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
                    }
                }
                _ => status_packet(req_id, SSH_FX_FAILURE, "invalid file handle"),
            }
        }
        SSH_FXP_OPENDIR => {
            let raw = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing path"),
            };
            let p = normalize_win_path(&raw, base_dir);
            match fs::read_dir(&p) {
                Ok(rd) => {
                    let mut entries = Vec::new();
                    for item in rd.flatten() {
                        if let Ok(meta) = item.metadata() {
                            let name = item.file_name().to_string_lossy().into_owned();
                            let long = format_longname(&name, &meta);
                            entries.push((name, long, meta));
                        }
                    }
                    let hid = format!("d{}", *next_hid);
                    *next_hid += 1;
                    handles.insert(
                        hid.clone(),
                        OpenHandle::Dir(DirState {
                            entries,
                            sent: false,
                        }),
                    );
                    let mut b = Vec::new();
                    put_u32(&mut b, req_id);
                    put_str(&mut b, &hid);
                    build_packet(SSH_FXP_HANDLE, &b)
                }
                Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
            }
        }
        SSH_FXP_READDIR => {
            let hid = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing handle"),
            };
            match handles.get_mut(&hid) {
                Some(OpenHandle::Dir(ds)) => {
                    if ds.sent || ds.entries.is_empty() {
                        ds.sent = true;
                        status_packet(req_id, SSH_FX_EOF, "EOF")
                    } else {
                        ds.sent = true;
                        let mut b = Vec::new();
                        put_u32(&mut b, req_id);
                        put_u32(&mut b, ds.entries.len() as u32);
                        for (name, long, meta) in &ds.entries {
                            put_str(&mut b, name);
                            put_str(&mut b, long);
                            put_attrs(&mut b, meta);
                        }
                        build_packet(SSH_FXP_NAME, &b)
                    }
                }
                _ => status_packet(req_id, SSH_FX_FAILURE, "invalid dir handle"),
            }
        }
        SSH_FXP_CLOSE => {
            let hid = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing handle"),
            };
            if handles.remove(&hid).is_some() {
                status_packet(req_id, SSH_FX_OK, "ok")
            } else {
                status_packet(req_id, SSH_FX_FAILURE, "unknown handle")
            }
        }
        SSH_FXP_REMOVE => {
            let raw = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing path"),
            };
            let p = normalize_win_path(&raw, base_dir);
            match fs::remove_file(&p) {
                Ok(()) => status_packet(req_id, SSH_FX_OK, "ok"),
                Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
            }
        }
        SSH_FXP_MKDIR => {
            let raw = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing path"),
            };
            let p = normalize_win_path(&raw, base_dir);
            match fs::create_dir(&p) {
                Ok(()) => status_packet(req_id, SSH_FX_OK, "ok"),
                Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
            }
        }
        SSH_FXP_RMDIR => {
            let raw = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing path"),
            };
            let p = normalize_win_path(&raw, base_dir);
            match fs::remove_dir(&p) {
                Ok(()) => status_packet(req_id, SSH_FX_OK, "ok"),
                Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
            }
        }
        SSH_FXP_RENAME => {
            let old_s = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing oldpath"),
            };
            let new_s = match r.string() {
                Some(s) => s,
                None => return status_packet(req_id, SSH_FX_BAD_MESSAGE, "missing newpath"),
            };
            let old_p = normalize_win_path(&old_s, base_dir);
            let new_p = normalize_win_path(&new_s, base_dir);
            match fs::rename(&old_p, &new_p) {
                Ok(()) => status_packet(req_id, SSH_FX_OK, "ok"),
                Err(e) => status_packet(req_id, map_io_err(&e), &e.to_string()),
            }
        }
        SSH_FXP_SETSTAT | SSH_FXP_FSETSTAT => status_packet(req_id, SSH_FX_OK, "ok"),
        _ => status_packet(req_id, SSH_FX_OP_UNSUPPORTED, "unsupported sftp op"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_and_display_win_path() {
        let base = Path::new(r"C:\Users\Amamiya");
        let p = normalize_win_path("/C:/Windows/Temp/test.bin", base);
        assert_eq!(p.to_string_lossy(), r"C:\Windows\Temp\test.bin");
        assert_eq!(to_sftp_display_path(&p), "/C:/Windows/Temp/test.bin");

        let def = default_transfer_dir();
        assert_eq!(normalize_win_path(".", &def), def);
        assert_eq!(normalize_win_path("~", &def), def);
        assert_eq!(normalize_win_path("upload.bin", &def), def.join("upload.bin"));
    }
}
