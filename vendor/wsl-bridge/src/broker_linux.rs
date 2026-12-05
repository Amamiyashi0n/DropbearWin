//! Resident multiplexed Linux broker for wsl-bridge (zero-dependency Rust, static musl).
//!
//! Wire protocol over stdin (fd 0) / stdout (fd 1):
//!   Header: 9 bytes = [u32 BE stream_id][u8 type][u32 BE length] + payload

use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const M_EXEC: u8 = 0x01;
const M_STDIN: u8 = 0x02;
const M_STDIN_EOF: u8 = 0x03;
const M_SIGNAL: u8 = 0x04;
const M_BG_STOP: u8 = 0x06;
const M_PING: u8 = 0x07;

const M_STARTED: u8 = 0x10;
const M_STDOUT: u8 = 0x11;
const M_STDERR: u8 = 0x12;
const M_EXIT: u8 = 0x13;
const M_BG_STARTED: u8 = 0x15;
const M_BG_STOP_RESP: u8 = 0x16;
const M_PONG: u8 = 0x17;
const M_READY: u8 = 0x18;

const FLAG_SUDO: u8 = 0x01;
const FLAG_BG_START: u8 = 0x02;

const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

// Linux x86_64 POSIX constants
const F_DUPFD_CLOEXEC: i32 = 1030;
const SIGPIPE: i32 = 13;
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;
const SIG_IGN: usize = 1;
const ESRCH: i32 = 3;
const EPERM: i32 = 1;

extern "C" {
    fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
    fn dup2(oldfd: i32, newfd: i32) -> i32;
    fn setsid() -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn getuid() -> u32;
    fn signal(sig: i32, handler: usize) -> usize;
}

enum StdinMsg {
    Data(Vec<u8>),
    Eof,
}

struct ActiveStream {
    pgid: AtomicI32,
    pending_sig: AtomicI32,
    stdin_tx: Sender<StdinMsg>,
}

struct BrokerState {
    proto_out: Mutex<File>,
    streams: Mutex<HashMap<u32, Arc<ActiveStream>>>,
}

impl BrokerState {
    fn send_frame(&self, stream_id: u32, ftype: u8, payload: &[u8]) -> io::Result<()> {
        let mut hdr = [0u8; 9];
        hdr[0..4].copy_from_slice(&stream_id.to_be_bytes());
        hdr[4] = ftype;
        hdr[5..9].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        let mut w = self
            .proto_out
            .lock()
            .map_err(|_| io::Error::new(io::ErrorKind::Other, "proto_out poisoned"))?;
        w.write_all(&hdr)?;
        if !payload.is_empty() {
            w.write_all(payload)?;
        }
        w.flush()
    }

    fn send_exit(&self, stream_id: u32, exit_code: i32, err_msg: Option<&str>) {
        let mut buf = Vec::with_capacity(4 + err_msg.map(|s| s.len()).unwrap_or(0));
        buf.extend_from_slice(&exit_code.to_be_bytes());
        if let Some(e) = err_msg {
            buf.extend_from_slice(e.as_bytes());
        }
        let _ = self.send_frame(stream_id, M_EXIT, &buf);
    }

    fn send_bg_started(&self, stream_id: u32, pid: u32, pgid: u32, err_msg: Option<&str>) {
        let eb = err_msg.map(|s| s.as_bytes()).unwrap_or(&[]);
        let mut buf = Vec::with_capacity(12 + eb.len());
        buf.extend_from_slice(&pid.to_be_bytes());
        buf.extend_from_slice(&pgid.to_be_bytes());
        buf.extend_from_slice(&(eb.len() as u32).to_be_bytes());
        buf.extend_from_slice(eb);
        let _ = self.send_frame(stream_id, M_BG_STARTED, &buf);
    }
}

fn read_frame<R: Read>(r: &mut R) -> io::Result<(u32, u8, Vec<u8>)> {
    let mut hdr = [0u8; 9];
    r.read_exact(&mut hdr)?;
    let stream_id = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let ftype = hdr[4];
    let len = u32::from_be_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) as usize;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame payload too large",
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)?;
    }
    Ok((stream_id, ftype, payload))
}

struct SliceReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> SliceReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn rd_u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    fn rd_u32(&mut self) -> Option<u32> {
        let s = self.buf.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn rd_string(&mut self) -> Option<String> {
        let n = self.rd_u32()? as usize;
        let s = self.buf.get(self.pos..self.pos + n)?;
        self.pos += n;
        Some(String::from_utf8_lossy(s).into_owned())
    }
}

struct ExecReq {
    stream_id: u32,
    flags: u8,
    cwd: String,
    log_path: String,
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

fn parse_exec_req(stream_id: u32, payload: &[u8]) -> Option<ExecReq> {
    let mut r = SliceReader::new(payload);
    let flags = r.rd_u8()?;
    let cwd = r.rd_string()?;
    let log_path = r.rd_string()?;
    let program = r.rd_string()?;
    let argc = r.rd_u32()? as usize;
    if argc > 65536 {
        return None;
    }
    let mut args = Vec::with_capacity(argc);
    for _ in 0..argc {
        args.push(r.rd_string()?);
    }
    let envc = r.rd_u32()? as usize;
    if envc > 4096 {
        return None;
    }
    let mut env = Vec::with_capacity(envc);
    for _ in 0..envc {
        let k = r.rd_string()?;
        let v = r.rd_string()?;
        env.push((k, v));
    }
    Some(ExecReq {
        stream_id,
        flags,
        cwd,
        log_path,
        program,
        args,
        env,
    })
}

fn kill_pgid_force(pgid: i32, sig: i32) {
    if pgid <= 1 {
        return;
    }
    unsafe {
        if kill(-pgid, sig) != 0 {
            kill(pgid, sig);
        }
        if sig == SIGTERM {
            for _ in 0..12 {
                if kill(-pgid, 0) != 0 {
                    let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if err == ESRCH {
                        return;
                    }
                }
                thread::sleep(Duration::from_millis(20));
            }
            if kill(-pgid, SIGKILL) != 0 {
                kill(pgid, SIGKILL);
            }
        }
    }
}

fn build_command(req: &ExecReq) -> Result<Command, String> {
    let dir = if !req.cwd.is_empty() {
        req.cwd.clone()
    } else {
        env::var("HOME").unwrap_or_default()
    };
    if !dir.is_empty() && !Path::new(&dir).is_dir() {
        return Err(format!("working directory does not exist: {}", dir));
    }

    let is_sudo = (req.flags & FLAG_SUDO) != 0;
    let mut cmd = if is_sudo {
        let mut c = Command::new("/usr/bin/sudo");
        c.arg("-n");
        if !req.env.is_empty() {
            c.arg("/usr/bin/env");
            for (k, v) in &req.env {
                c.arg(format!("{}={}", k, v));
            }
        }
        c.arg(&req.program);
        c.args(&req.args);
        c
    } else {
        let mut c = Command::new(&req.program);
        c.args(&req.args);
        for (k, v) in &req.env {
            if !k.is_empty() {
                c.env(k, v);
            }
        }
        c
    };

    if !dir.is_empty() {
        cmd.current_dir(&dir);
    }

    unsafe {
        cmd.pre_exec(|| {
            setsid();
            Ok(())
        });
    }

    Ok(cmd)
}

fn handle_exec(state: Arc<BrokerState>, req: ExecReq, pre_reg: Option<(Arc<ActiveStream>, Receiver<StdinMsg>)>) {
    let is_bg = (req.flags & FLAG_BG_START) != 0;
    if req.program.is_empty() {
        if is_bg {
            state.send_bg_started(req.stream_id, 0, 0, Some("empty program"));
        } else {
            if let Ok(mut map) = state.streams.lock() {
                map.remove(&req.stream_id);
            }
            state.send_exit(req.stream_id, 127, Some("empty program"));
        }
        return;
    }

    let mut cmd = match build_command(&req) {
        Ok(c) => c,
        Err(e) => {
            if is_bg {
                state.send_bg_started(req.stream_id, 0, 0, Some(&e));
            } else {
                if let Ok(mut map) = state.streams.lock() {
                    map.remove(&req.stream_id);
                }
                state.send_exit(req.stream_id, 1, Some(&e));
            }
            return;
        }
    };

    if is_bg {
        let lp = if req.log_path.is_empty() {
            "/dev/null"
        } else {
            req.log_path.as_str()
        };
        let log_file = match OpenOptions::new().create(true).append(true).open(lp) {
            Ok(f) => f,
            Err(e) => {
                state.send_bg_started(
                    req.stream_id,
                    0,
                    0,
                    Some(&format!("open log {} failed: {}", lp, e)),
                );
                return;
            }
        };
        let log_err = match log_file.try_clone() {
            Ok(f) => f,
            Err(e) => {
                state.send_bg_started(req.stream_id, 0, 0, Some(&e.to_string()));
                return;
            }
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_err));

        match cmd.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                state.send_bg_started(req.stream_id, pid, pid, None);
                // Reap detached child in background to avoid zombies
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => {
                state.send_bg_started(req.stream_id, 0, 0, Some(&e.to_string()));
            }
        }
        return;
    }

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let code = if e.kind() == io::ErrorKind::NotFound {
                127
            } else {
                126
            };
            if let Ok(mut map) = state.streams.lock() {
                map.remove(&req.stream_id);
            }
            state.send_exit(
                req.stream_id,
                code,
                Some(&format!("spawn({}) failed: {}", req.program, e)),
            );
            return;
        }
    };

    let pid = child.id();
    let pgid = pid as i32;
    let child_stdin = child.stdin.take();
    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let (active, stdin_rx) = match pre_reg {
        Some(pair) => pair,
        None => {
            let (tx, rx) = mpsc::channel::<StdinMsg>();
            let a = Arc::new(ActiveStream {
                pgid: AtomicI32::new(pgid),
                pending_sig: AtomicI32::new(0),
                stdin_tx: tx,
            });
            if let Ok(mut map) = state.streams.lock() {
                map.insert(req.stream_id, Arc::clone(&a));
            }
            (a, rx)
        }
    };
    active.pgid.store(pgid, Ordering::Release);
    let pending = active.pending_sig.swap(0, Ordering::AcqRel);
    if pending != 0 {
        thread::spawn(move || kill_pgid_force(pgid, pending));
    }

    let mut started = [0u8; 8];
    started[0..4].copy_from_slice(&pid.to_be_bytes());
    started[4..8].copy_from_slice(&pid.to_be_bytes());
    let _ = state.send_frame(req.stream_id, M_STARTED, &started);

    let in_handle = thread::spawn(move || {
        let mut sin_opt = child_stdin;
        while let Ok(msg) = stdin_rx.recv() {
            match msg {
                StdinMsg::Data(data) => {
                    if let Some(ref mut sin) = sin_opt {
                        if sin.write_all(&data).is_err() {
                            sin_opt = None;
                        } else {
                            let _ = sin.flush();
                        }
                    }
                }
                StdinMsg::Eof => {
                    sin_opt = None;
                    break;
                }
            }
        }
        drop(sin_opt);
    });

    let sid = req.stream_id;
    let st_out = Arc::clone(&state);
    let out_handle = thread::spawn(move || {
        if let Some(mut r) = child_stdout {
            let mut buf = [0u8; 32768];
            loop {
                match r.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if st_out.send_frame(sid, M_STDOUT, &buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
    });

    let st_err = Arc::clone(&state);
    let err_handle = thread::spawn(move || {
        if let Some(mut r) = child_stderr {
            let mut buf = [0u8; 32768];
            loop {
                match r.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if st_err.send_frame(sid, M_STDERR, &buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }
    });

    let exit_code = match child.wait() {
        Ok(status) => {
            if let Some(c) = status.code() {
                c
            } else if let Some(sig) = status.signal() {
                128 + sig
            } else {
                1
            }
        }
        Err(_) => 1,
    };

    let _ = out_handle.join();
    let _ = err_handle.join();

    if let Ok(mut map) = state.streams.lock() {
        map.remove(&req.stream_id);
    }
    drop(active);
    let _ = in_handle.join();

    state.send_exit(req.stream_id, exit_code, None);
}

fn is_executable(path: &str) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn find_in_path(tool: &str) -> Option<String> {
    let path = env::var("PATH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string());
    for dir in path.split(':') {
        if dir.is_empty() {
            continue;
        }
        let cand = format!("{}/{}", dir, tool);
        if is_executable(&cand) {
            return Some(cand);
        }
    }
    None
}

fn lookup_passwd_by_uid(uid: u32) -> (String, String) {
    let uid_s = uid.to_string();
    if let Ok(text) = fs::read_to_string("/etc/passwd") {
        for line in text.lines() {
            let mut parts = line.split(':');
            let name = parts.next().unwrap_or("");
            let _pw = parts.next();
            let u = parts.next().unwrap_or("");
            let _gid = parts.next();
            let _gecos = parts.next();
            let home = parts.next().unwrap_or("");
            if u == uid_s {
                return (name.to_string(), home.to_string());
            }
        }
    }
    (String::new(), String::new())
}

fn emit_ready_info(state: &BrokerState) {
    let uid = unsafe { getuid() };
    let (user, pw_home) = lookup_passwd_by_uid(uid);
    let home = env::var("HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or(pw_home);

    let mut out = String::with_capacity(1024);
    out.push_str(&format!("USER={}\nUID={}\nHOME={}\n", user, uid, home));

    if let Ok(u) = Command::new("/bin/uname")
        .arg("-a")
        .stdin(Stdio::null())
        .output()
    {
        if u.status.success() {
            let k = String::from_utf8_lossy(&u.stdout).trim().to_string();
            if !k.is_empty() {
                out.push_str(&format!("KERNEL={}\n", k));
            }
        }
    }

    if let Ok(osr) = fs::read_to_string("/etc/os-release") {
        for line in osr.lines() {
            if let Some(rest) = line.strip_prefix("PRETTY_NAME=") {
                let cleaned = rest.trim().trim_matches('"');
                out.push_str(&format!("OS={}\n", cleaned));
                break;
            }
        }
    }

    let sudo_ok = if uid == 0 {
        true
    } else if is_executable("/usr/bin/sudo") {
        Command::new("/usr/bin/sudo")
            .args(["-n", "/usr/bin/id", "-u"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    } else {
        false
    };
    out.push_str(&format!(
        "SUDO_NOPASSWD={}\n",
        if sudo_ok { "true" } else { "false" }
    ));

    let tools = [
        "bash", "sh", "sudo", "git", "rg", "fd", "jq", "python3", "curl", "ssh", "tar", "make",
        "gcc", "node",
    ];
    for t in tools {
        if let Some(p) = find_in_path(t) {
            out.push_str(&format!("TOOL:{}={}\n", t, p));
        }
    }

    for b in b'a'..=b'z' {
        let mp = format!("/mnt/{}", b as char);
        if Path::new(&mp).is_dir() {
            out.push_str(&format!("MOUNT={}\n", mp));
        }
    }

    let _ = state.send_frame(0, M_READY, out.as_bytes());
}

fn main() {
    unsafe {
        signal(SIGPIPE, SIG_IGN);
    }

    let (mut proto_in, proto_out) = unsafe {
        let in_fd = fcntl(0, F_DUPFD_CLOEXEC, 10);
        let out_fd = fcntl(1, F_DUPFD_CLOEXEC, 11);
        if in_fd < 0 || out_fd < 0 {
            std::process::exit(2);
        }
        if let Ok(dn) = OpenOptions::new().read(true).write(true).open("/dev/null") {
            let dn_fd = dn.as_raw_fd();
            dup2(dn_fd, 0);
            dup2(dn_fd, 1);
        }
        (File::from_raw_fd(in_fd), File::from_raw_fd(out_fd))
    };

    if env::var("LANG").map(|s| s.is_empty()).unwrap_or(true) {
        env::set_var("LANG", "en_US.UTF-8");
    }

    let state = Arc::new(BrokerState {
        proto_out: Mutex::new(proto_out),
        streams: Mutex::new(HashMap::new()),
    });

    emit_ready_info(&state);

    while let Ok((stream_id, ftype, payload)) = read_frame(&mut proto_in) {
        match ftype {
            M_PING => {
                let _ = state.send_frame(stream_id, M_PONG, &[]);
            }
            M_EXEC => match parse_exec_req(stream_id, &payload) {
                Some(req) => {
                    let pre_reg = if (req.flags & FLAG_BG_START) == 0 {
                        let (tx, rx) = mpsc::channel::<StdinMsg>();
                        let a = Arc::new(ActiveStream {
                            pgid: AtomicI32::new(0),
                            pending_sig: AtomicI32::new(0),
                            stdin_tx: tx,
                        });
                        if let Ok(mut map) = state.streams.lock() {
                            map.insert(stream_id, Arc::clone(&a));
                        }
                        Some((a, rx))
                    } else {
                        None
                    };
                    let st = Arc::clone(&state);
                    thread::spawn(move || handle_exec(st, req, pre_reg));
                }
                None => {
                    state.send_exit(stream_id, 127, Some("invalid exec frame"));
                }
            },
            M_STDIN => {
                if let Ok(map) = state.streams.lock() {
                    if let Some(s) = map.get(&stream_id) {
                        let _ = s.stdin_tx.send(StdinMsg::Data(payload));
                    }
                }
            }
            M_STDIN_EOF => {
                if let Ok(map) = state.streams.lock() {
                    if let Some(s) = map.get(&stream_id) {
                        let _ = s.stdin_tx.send(StdinMsg::Eof);
                    }
                }
            }
            M_SIGNAL => {
                let sig = payload.first().copied().map(|b| b as i32).unwrap_or(SIGTERM);
                let active_opt = state
                    .streams
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&stream_id).cloned());
                if let Some(a) = active_opt {
                    let pgid = a.pgid.load(Ordering::Acquire);
                    if pgid > 1 {
                        thread::spawn(move || kill_pgid_force(pgid, sig));
                    } else {
                        a.pending_sig.store(sig, Ordering::Release);
                        let pgid2 = a.pgid.load(Ordering::Acquire);
                        if pgid2 > 1 {
                            let psig = a.pending_sig.swap(0, Ordering::AcqRel);
                            if psig != 0 {
                                thread::spawn(move || kill_pgid_force(pgid2, psig));
                            }
                        }
                    }
                }
            }
            M_BG_STOP => {
                let pgid = if payload.len() >= 8 {
                    i64::from_be_bytes([
                        payload[0], payload[1], payload[2], payload[3], payload[4], payload[5],
                        payload[6], payload[7],
                    ]) as i32
                } else {
                    0
                };
                let mut stopped = 0u8;
                if pgid > 1 {
                    let alive = unsafe {
                        kill(-pgid, 0) == 0
                            || io::Error::last_os_error().raw_os_error() == Some(EPERM)
                            || kill(pgid, 0) == 0
                            || io::Error::last_os_error().raw_os_error() == Some(EPERM)
                    };
                    if alive {
                        stopped = 1;
                        kill_pgid_force(pgid, SIGTERM);
                    }
                }
                let _ = state.send_frame(stream_id, M_BG_STOP_RESP, &[stopped]);
            }
            _ => {}
        }
    }
}
