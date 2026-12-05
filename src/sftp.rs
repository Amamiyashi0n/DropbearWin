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

fn is_system_temp_path(p: &Path) -> bool {
    let lower = p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    let trimmed = lower.trim_end_matches('\\');
    trimmed.ends_with("\\windows\\temp")
        || trimmed.ends_with("\\windows\\systemtemp")
        || trimmed.contains("\\system32\\config\\systemprofile")
        || trimmed.contains("\\syswow64\\config\\systemprofile")
}

/// Path to the ephemeral fallback `<exe_dir>\temp` directory.
pub fn ephemeral_temp_dir() -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("temp")))
}

/// Remove `<exe_dir>\temp` so ephemeral fallback files are never preserved across restarts.
pub fn cleanup_ephemeral_temp_dir() {
    if let Some(dir) = ephemeral_temp_dir() {
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(windows)]
fn resolve_preferred_user_temp_dir() -> Option<PathBuf> {
    use std::ffi::{c_void, OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, REG_EXPAND_SZ, REG_SZ,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSActive, WTSConnected, WTSEnumerateSessionsW, WTSFreeMemory,
        WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName, WTS_CURRENT_SERVER_HANDLE,
        WTS_SESSION_INFOW,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        OsString::from_wide(std::slice::from_raw_parts(ptr, len))
            .to_string_lossy()
            .into_owned()
    }

    fn expand_env_vars(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                if let Some(end) = input[i + 1..].find('%') {
                    let var_name = &input[i + 1..i + 1 + end];
                    if !var_name.is_empty() {
                        if let Ok(val) = env::var(var_name) {
                            out.push_str(&val);
                            i = i + 1 + end + 1;
                            continue;
                        }
                    }
                }
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        out
    }

    unsafe fn profile_dir_from_token(tok: HANDLE) -> Option<PathBuf> {
        type GetUserProfDirFn = unsafe extern "system" fn(HANDLE, *mut u16, *mut u32) -> i32;
        let ue_w = to_wide("userenv.dll");
        let ue = LoadLibraryExW(
            ue_w.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if ue.is_null() {
            return None;
        }
        let mut out: Option<PathBuf> = None;
        if let Some(sym) = GetProcAddress(ue, b"GetUserProfileDirectoryW\0".as_ptr()) {
            let get_dir: GetUserProfDirFn = std::mem::transmute(sym);
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            if get_dir(tok, buf.as_mut_ptr(), &mut len) != 0 && len > 1 {
                let s = OsString::from_wide(&buf[..(len as usize).saturating_sub(1)])
                    .to_string_lossy()
                    .into_owned();
                if !s.is_empty() {
                    out = Some(PathBuf::from(s));
                }
            }
        }
        FreeLibrary(ue);
        out
    }

    unsafe {
        // Tier 1: Active or logged-on interactive user's AppData\Local\Temp
        let mut sessions_ptr: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        if WTSEnumerateSessionsW(
            WTS_CURRENT_SERVER_HANDLE,
            0,
            1,
            &mut sessions_ptr,
            &mut count,
        ) != 0
            && !sessions_ptr.is_null()
        {
            let slice = std::slice::from_raw_parts(sessions_ptr, count as usize);
            let mut active_sid: Option<(u32, String)> = None;
            let mut fallback_sid: Option<(u32, String)> = None;
            for s in slice {
                if s.SessionId == 0 {
                    continue;
                }
                let mut uw: *mut u16 = std::ptr::null_mut();
                let mut ub: u32 = 0;
                if WTSQuerySessionInformationW(
                    WTS_CURRENT_SERVER_HANDLE,
                    s.SessionId,
                    WTSUserName,
                    &mut uw,
                    &mut ub,
                ) == 0
                    || uw.is_null()
                {
                    continue;
                }
                let uname = wide_ptr_to_string(uw);
                WTSFreeMemory(uw as *mut c_void);
                if uname.is_empty() {
                    continue;
                }
                if s.State == WTSActive || s.State == WTSConnected {
                    active_sid = Some((s.SessionId, uname));
                    break;
                }
                if fallback_sid.is_none() {
                    fallback_sid = Some((s.SessionId, uname));
                }
            }
            WTSFreeMemory(sessions_ptr as *mut c_void);

            if let Some((sid, uname)) = active_sid.or(fallback_sid) {
                let mut tok: HANDLE = std::ptr::null_mut();
                if WTSQueryUserToken(sid, &mut tok) != 0 && !tok.is_null() {
                    let prof = profile_dir_from_token(tok);
                    CloseHandle(tok);
                    if let Some(pdir) = prof {
                        let tdir = pdir.join("AppData").join("Local").join("Temp");
                        let _ = fs::create_dir_all(&tdir);
                        if tdir.is_dir() {
                            return Some(tdir);
                        }
                    }
                }
                let guess = PathBuf::from(r"C:\Users")
                    .join(&uname)
                    .join("AppData")
                    .join("Local")
                    .join("Temp");
                if guess.parent().map(|p| p.is_dir()).unwrap_or(false) {
                    let _ = fs::create_dir_all(&guess);
                    if guess.is_dir() {
                        return Some(guess);
                    }
                }
            }
        }

        // Tier 2: Built-in Administrator profile (RID -500 in ProfileList, or existing C:\Users\Administrator)
        let plist_w = to_wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList");
        let mut plist: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, plist_w.as_ptr(), 0, KEY_READ, &mut plist) == 0 {
            let mut idx: u32 = 0;
            loop {
                let mut sid_buf = [0u16; 128];
                let mut sid_len = sid_buf.len() as u32;
                if RegEnumKeyExW(
                    plist,
                    idx,
                    sid_buf.as_mut_ptr(),
                    &mut sid_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) != 0
                {
                    break;
                }
                idx += 1;
                let sid_str = OsString::from_wide(&sid_buf[..sid_len as usize])
                    .to_string_lossy()
                    .into_owned();
                if !sid_str.starts_with("S-1-5-21-") || !sid_str.ends_with("-500") {
                    continue;
                }
                let mut pk: HKEY = std::ptr::null_mut();
                if RegOpenKeyExW(plist, sid_buf.as_ptr(), 0, KEY_READ, &mut pk) == 0 {
                    let name_w = to_wide("ProfileImagePath");
                    let mut rtype: u32 = 0;
                    let mut cb: u32 = 0;
                    let mut found_path: Option<PathBuf> = None;
                    if RegQueryValueExW(
                        pk,
                        name_w.as_ptr(),
                        std::ptr::null_mut(),
                        &mut rtype,
                        std::ptr::null_mut(),
                        &mut cb,
                    ) == 0
                        && cb > 0
                        && (rtype == REG_SZ || rtype == REG_EXPAND_SZ)
                    {
                        let mut buf = vec![0u16; (cb as usize + 1) / 2];
                        if RegQueryValueExW(
                            pk,
                            name_w.as_ptr(),
                            std::ptr::null_mut(),
                            &mut rtype,
                            buf.as_mut_ptr() as *mut u8,
                            &mut cb,
                        ) == 0
                        {
                            while buf.last() == Some(&0) {
                                buf.pop();
                            }
                            let mut s = OsString::from_wide(&buf).to_string_lossy().into_owned();
                            if rtype == REG_EXPAND_SZ {
                                s = expand_env_vars(&s);
                            }
                            if !s.is_empty() {
                                found_path = Some(PathBuf::from(s));
                            }
                        }
                    }
                    RegCloseKey(pk);

                    if let Some(pdir) = found_path {
                        if pdir.is_dir() {
                            let tdir = pdir.join("AppData").join("Local").join("Temp");
                            let _ = fs::create_dir_all(&tdir);
                            if tdir.is_dir() {
                                RegCloseKey(plist);
                                return Some(tdir);
                            }
                        }
                    }
                }
            }
            RegCloseKey(plist);
        }

        let admin_profile = Path::new(r"C:\Users\Administrator");
        if admin_profile.is_dir() {
            let tdir = admin_profile.join("AppData").join("Local").join("Temp");
            let _ = fs::create_dir_all(&tdir);
            if tdir.is_dir() {
                return Some(tdir);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn resolve_preferred_user_temp_dir() -> Option<PathBuf> {
    None
}

/// Resolve default SFTP/SCP transfer directory:
/// 1. Logged-on / active user's `AppData\Local\Temp` (or `%TEMP%` when running as regular user)
/// 2. Built-in Administrator (`RID -500`) `AppData\Local\Temp`
/// 3. Ephemeral `<exe_dir>\temp` (created on demand, wiped on startup/shutdown)
pub fn default_transfer_dir() -> PathBuf {
    let env_tmp = env::temp_dir();
    let is_sys = is_system_temp_path(&env_tmp)
        || (cfg!(windows) && crate::sysinfo::runtime_security().session_id == 0);
    let dir = if is_sys {
        resolve_preferred_user_temp_dir()
            .or_else(|| {
                let ephem = ephemeral_temp_dir()?;
                let _ = fs::create_dir_all(&ephem);
                if ephem.is_dir() {
                    Some(ephem)
                } else {
                    None
                }
            })
            .unwrap_or(env_tmp)
    } else {
        env_tmp
    };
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
        assert!(is_system_temp_path(Path::new(r"C:\Windows\TEMP")));
        assert!(is_system_temp_path(Path::new(r"C:\Windows\SystemTemp")));
        assert!(is_system_temp_path(Path::new(r"C:\WINDOWS\Temp\")));
        assert!(is_system_temp_path(Path::new(r"C:\Windows\System32\config\systemprofile\AppData\Local\Temp")));
        assert!(!is_system_temp_path(Path::new(r"C:\Users\Amamiya\AppData\Local\Temp")));
    }
}
