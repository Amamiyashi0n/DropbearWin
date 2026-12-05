use crate::broker_client;
use crate::json::{parse, Value};
use crate::pathconv::win_to_linux;
use crate::win::{
    ctrl_triggered, install_ctrl_handler, local_data_dir, random_token_hex,
    set_current_high_priority, NamedMutex, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
    HIGH_PRIORITY_CLASS,
};
use crate::wsl::{
    append_daemon_log, daemon_pid_path, parse_status_probe_output, Config, WSL_EXE,
};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};

/* Client <-> Windows Daemon TCP frame types */
const T_REQ: u8 = 0x01;
const T_STDIN: u8 = 0x02;
const T_STDIN_EOF: u8 = 0x03;
const T_SIGNAL: u8 = 0x04;
const T_BG_START: u8 = 0x05;
const T_BG_STOP: u8 = 0x06;
const T_STATUS: u8 = 0x07;

const T_STARTED: u8 = 0x10;
const T_STDOUT: u8 = 0x11;
const T_STDERR: u8 = 0x12;
const T_EXIT: u8 = 0x13;
const T_JSON_RESP: u8 = 0x14;

/* Windows Daemon <-> Rust Linux Resident Broker multiplexed pipe frame types */
const M_EXEC: u8 = 0x01;
const M_STDIN: u8 = 0x02;
const M_STDIN_EOF: u8 = 0x03;
const M_SIGNAL: u8 = 0x04;
const M_BG_STOP: u8 = 0x06;
const _M_PING: u8 = 0x07;

const M_STARTED: u8 = 0x10;
const M_STDOUT: u8 = 0x11;
const M_STDERR: u8 = 0x12;
const M_EXIT: u8 = 0x13;
const M_BG_STARTED: u8 = 0x15;
const M_BG_STOP_RESP: u8 = 0x16;
const _M_PONG: u8 = 0x17;
const M_READY: u8 = 0x18;

const FLAG_SUDO: u8 = 0x01;
const FLAG_BG_START: u8 = 0x02;

const EMBEDDED_BROKER_LINUX: &[u8] = include_bytes!("broker-linux.bin");

struct MuxConn {
    writer: Mutex<ChildStdin>,
    streams: Mutex<HashMap<u32, Sender<(u8, Vec<u8>)>>>,
    next_id: AtomicU32,
    alive: AtomicBool,
}

impl MuxConn {
    fn alloc_stream(&self) -> (u32, mpsc::Receiver<(u8, Vec<u8>)>) {
        let mut id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if id == 0 {
            id = self.next_id.fetch_add(1, Ordering::Relaxed);
        }
        let (tx, rx) = mpsc::channel();
        if let Ok(mut map) = self.streams.lock() {
            map.insert(id, tx);
        }
        (id, rx)
    }

    fn remove_stream(&self, id: u32) {
        if let Ok(mut map) = self.streams.lock() {
            map.remove(&id);
        }
    }

    fn send_mux(&self, stream_id: u32, ftype: u8, payload: &[u8]) -> io::Result<()> {
        if !self.alive.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "linux broker disconnected",
            ));
        }
        let mut hdr = [0u8; 9];
        hdr[0..4].copy_from_slice(&stream_id.to_be_bytes());
        hdr[4] = ftype;
        hdr[5..9].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        let mut w = self
            .writer
            .lock()
            .map_err(|_| io::Error::new(io::ErrorKind::Other, "mux lock poisoned"))?;
        w.write_all(&hdr)?;
        if !payload.is_empty() {
            w.write_all(payload)?;
        }
        w.flush()
    }

    fn fail_all(&self) {
        self.alive.store(false, Ordering::Release);
        if let Ok(mut map) = self.streams.lock() {
            map.clear();
        }
    }
}

struct SharedState {
    token: String,
    static_info: RwLock<Value>,
    mux: RwLock<Option<Arc<MuxConn>>>,
}

fn write_tcp_frame<W: Write>(w: &mut W, ftype: u8, payload: &[u8]) -> io::Result<()> {
    let mut hdr = [0u8; 5];
    hdr[0] = ftype;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&hdr)?;
    if !payload.is_empty() {
        w.write_all(payload)?;
    }
    w.flush()
}

fn write_tcp_json<W: Write>(w: &mut W, ftype: u8, val: &Value) -> io::Result<()> {
    write_tcp_frame(w, ftype, val.to_json_string().as_bytes())
}

fn read_tcp_frame<R: Read>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    r.read_exact(&mut hdr)?;
    let ftype = hdr[0];
    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > 64 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "tcp frame payload too large",
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)?;
    }
    Ok((ftype, payload))
}

fn read_mux_frame<R: Read>(r: &mut R) -> io::Result<(u32, u8, Vec<u8>)> {
    let mut hdr = [0u8; 9];
    r.read_exact(&mut hdr)?;
    let stream_id = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let ftype = hdr[4];
    let len = u32::from_be_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) as usize;
    if len > 64 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "mux frame payload too large",
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload)?;
    }
    Ok((stream_id, ftype, payload))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn auth_ok(req: &Value, expected_token: &str) -> bool {
    match req.get("token").and_then(|v| v.as_str()) {
        Some(t) => constant_time_eq(t, expected_token),
        None => false,
    }
}

fn push_len_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

fn encode_exec_payload(
    flags: u8,
    cwd: &str,
    log_path: &str,
    program: &str,
    args: &[String],
    env_pairs: &[(String, String)],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    out.push(flags);
    push_len_str(&mut out, cwd);
    push_len_str(&mut out, log_path);
    push_len_str(&mut out, program);
    out.extend_from_slice(&(args.len() as u32).to_be_bytes());
    for a in args {
        push_len_str(&mut out, a);
    }
    out.extend_from_slice(&(env_pairs.len() as u32).to_be_bytes());
    for (k, v) in env_pairs {
        push_len_str(&mut out, k);
        push_len_str(&mut out, v);
    }
    out
}

fn extract_req_common(req: &Value) -> (String, Vec<String>, String, Vec<(String, String)>, bool) {
    let program = req
        .get("program")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let args: Vec<String> = req
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let cwd = req
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let env_pairs: Vec<(String, String)> = req
        .get("env")
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let sudo = req.get("sudo").and_then(|v| v.as_bool()).unwrap_or(false);
    (program, args, cwd, env_pairs, sudo)
}

fn get_active_mux(state: &Arc<SharedState>) -> Option<Arc<MuxConn>> {
    state
        .mux
        .read()
        .ok()
        .and_then(|g| g.clone())
        .filter(|m| m.alive.load(Ordering::Acquire))
}

fn handle_exec_req(stream: TcpStream, state: &Arc<SharedState>, req: &Value) {
    let (program, args, cwd, env_pairs, sudo) = extract_req_common(req);
    let mut writer = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };

    let mux = match get_active_mux(state) {
        Some(m) => m,
        None => {
            let _ = write_tcp_json(
                &mut writer,
                T_EXIT,
                &Value::obj(vec![
                    ("exit_code", Value::Int(127)),
                    ("error", Value::Str("linux broker not ready".to_string())),
                ]),
            );
            return;
        }
    };

    let (stream_id, rx) = mux.alloc_stream();
    let flags = if sudo { FLAG_SUDO } else { 0 };
    let payload = encode_exec_payload(flags, &cwd, "", &program, &args, &env_pairs);
    if let Err(e) = mux.send_mux(stream_id, M_EXEC, &payload) {
        mux.remove_stream(stream_id);
        let _ = write_tcp_json(
            &mut writer,
            T_EXIT,
            &Value::obj(vec![
                ("exit_code", Value::Int(127)),
                ("error", Value::Str(e.to_string())),
            ]),
        );
        return;
    }

    // Blocking TCP reader thread for client STDIN / STDIN_EOF / SIGNAL frames.
    // No read_timeout -> zero partial-frame misalignment on 16MB+ binary streams!
    let mux_in = Arc::clone(&mux);
    let mut rx_stream = stream;
    let _ = rx_stream.set_read_timeout(None);
    let in_handle = thread::spawn(move || loop {
        match read_tcp_frame(&mut rx_stream) {
            Ok((T_STDIN, data)) => {
                if mux_in.send_mux(stream_id, M_STDIN, &data).is_err() {
                    break;
                }
            }
            Ok((T_STDIN_EOF, _)) => {
                let _ = mux_in.send_mux(stream_id, M_STDIN_EOF, &[]);
            }
            Ok((T_SIGNAL, data)) => {
                let sig = data.first().copied().unwrap_or(15);
                let _ = mux_in.send_mux(stream_id, M_SIGNAL, &[sig]);
            }
            Ok(_) => {}
            Err(_) => {
                let _ = mux_in.send_mux(stream_id, M_STDIN_EOF, &[]);
                break;
            }
        }
    });

    // Forward multiplexed events from Rust broker -> TCP client
    while let Ok((ftype, data)) = rx.recv() {
        match ftype {
            M_STARTED => {
                if data.len() >= 8 {
                    let pid = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as i64;
                    let pgid = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as i64;
                    if write_tcp_json(
                        &mut writer,
                        T_STARTED,
                        &Value::obj(vec![("pid", Value::Int(pid)), ("pgid", Value::Int(pgid))]),
                    )
                    .is_err()
                    {
                        let _ = mux.send_mux(stream_id, M_SIGNAL, &[15]);
                        break;
                    }
                }
            }
            M_STDOUT => {
                if write_tcp_frame(&mut writer, T_STDOUT, &data).is_err() {
                    let _ = mux.send_mux(stream_id, M_SIGNAL, &[15]);
                    break;
                }
            }
            M_STDERR => {
                if write_tcp_frame(&mut writer, T_STDERR, &data).is_err() {
                    let _ = mux.send_mux(stream_id, M_SIGNAL, &[15]);
                    break;
                }
            }
            M_EXIT => {
                let exit_code = if data.len() >= 4 {
                    i32::from_be_bytes([data[0], data[1], data[2], data[3]]) as i64
                } else {
                    1
                };
                let mut entries = vec![("exit_code", Value::Int(exit_code))];
                if data.len() > 4 {
                    entries.push((
                        "error",
                        Value::Str(String::from_utf8_lossy(&data[4..]).to_string()),
                    ));
                }
                let _ = write_tcp_json(&mut writer, T_EXIT, &Value::obj(entries));
                break;
            }
            _ => {}
        }
    }

    mux.remove_stream(stream_id);
    let _ = writer.shutdown(Shutdown::Both);
    let _ = in_handle.join();
}

fn handle_bg_start(stream: &mut TcpStream, state: &Arc<SharedState>, req: &Value) {
    let (program, args, cwd, env_pairs, sudo) = extract_req_common(req);
    let log_path = req
        .get("log_path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("/dev/null");

    let mux = match get_active_mux(state) {
        Some(m) => m,
        None => {
            let _ = write_tcp_json(
                stream,
                T_JSON_RESP,
                &Value::obj(vec![
                    ("ok", Value::Bool(false)),
                    ("error", Value::Str("linux broker not ready".to_string())),
                ]),
            );
            return;
        }
    };

    let (stream_id, rx) = mux.alloc_stream();
    let flags = FLAG_BG_START | if sudo { FLAG_SUDO } else { 0 };
    let payload = encode_exec_payload(flags, &cwd, log_path, &program, &args, &env_pairs);
    if let Err(e) = mux.send_mux(stream_id, M_EXEC, &payload) {
        mux.remove_stream(stream_id);
        let _ = write_tcp_json(
            stream,
            T_JSON_RESP,
            &Value::obj(vec![
                ("ok", Value::Bool(false)),
                ("error", Value::Str(e.to_string())),
            ]),
        );
        return;
    }

    let resp = match rx.recv_timeout(Duration::from_secs(10)) {
        Ok((M_BG_STARTED, data)) if data.len() >= 12 => {
            let pid = u32::from_be_bytes([data[0], data[1], data[2], data[3]]) as i64;
            let pgid = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as i64;
            let elen = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
            if pid > 0 && elen == 0 {
                Value::obj(vec![
                    ("ok", Value::Bool(true)),
                    ("detached", Value::Bool(true)),
                    ("pid", Value::Int(pid)),
                    ("pgid", Value::Int(pgid)),
                    ("log_path", Value::Str(log_path.to_string())),
                ])
            } else {
                let err = if elen > 0 && data.len() >= 12 + elen {
                    String::from_utf8_lossy(&data[12..12 + elen]).to_string()
                } else {
                    "bg_start failed".to_string()
                };
                Value::obj(vec![("ok", Value::Bool(false)), ("error", Value::Str(err))])
            }
        }
        _ => Value::obj(vec![
            ("ok", Value::Bool(false)),
            ("error", Value::Str("bg_start timed out".to_string())),
        ]),
    };
    mux.remove_stream(stream_id);
    let _ = write_tcp_json(stream, T_JSON_RESP, &resp);
}

fn handle_bg_stop(stream: &mut TcpStream, state: &Arc<SharedState>, req: &Value) {
    let pgid = req.get("pgid").and_then(|v| v.as_i64()).unwrap_or(0);
    if pgid <= 1 {
        let _ = write_tcp_json(
            stream,
            T_JSON_RESP,
            &Value::obj(vec![
                ("ok", Value::Bool(false)),
                ("error", Value::Str("invalid pgid".to_string())),
            ]),
        );
        return;
    }

    let mux = match get_active_mux(state) {
        Some(m) => m,
        None => {
            let _ = write_tcp_json(
                stream,
                T_JSON_RESP,
                &Value::obj(vec![
                    ("ok", Value::Bool(false)),
                    ("error", Value::Str("linux broker not ready".to_string())),
                ]),
            );
            return;
        }
    };

    let (stream_id, rx) = mux.alloc_stream();
    if let Err(e) = mux.send_mux(stream_id, M_BG_STOP, &pgid.to_be_bytes()) {
        mux.remove_stream(stream_id);
        let _ = write_tcp_json(
            stream,
            T_JSON_RESP,
            &Value::obj(vec![
                ("ok", Value::Bool(false)),
                ("error", Value::Str(e.to_string())),
            ]),
        );
        return;
    }

    let resp = match rx.recv_timeout(Duration::from_secs(10)) {
        Ok((M_BG_STOP_RESP, data)) => {
            let stopped = data.first().copied().unwrap_or(0) != 0;
            Value::obj(vec![
                ("ok", Value::Bool(true)),
                ("stopped", Value::Bool(stopped)),
                ("pgid", Value::Int(pgid)),
            ])
        }
        _ => Value::obj(vec![
            ("ok", Value::Bool(false)),
            ("error", Value::Str("bg_stop timed out".to_string())),
        ]),
    };
    mux.remove_stream(stream_id);
    let _ = write_tcp_json(stream, T_JSON_RESP, &resp);
}

fn handle_client(mut stream: TcpStream, state: Arc<SharedState>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let (ftype, payload) = match read_tcp_frame(&mut stream) {
        Ok(f) => f,
        Err(_) => return,
    };
    let req = match parse(&String::from_utf8_lossy(&payload)) {
        Ok(v) => v,
        Err(_) => return,
    };

    if !auth_ok(&req, &state.token) {
        let err_type = if ftype == T_REQ { T_EXIT } else { T_JSON_RESP };
        let _ = write_tcp_json(
            &mut stream,
            err_type,
            &Value::obj(vec![
                ("ok", Value::Bool(false)),
                ("exit_code", Value::Int(126)),
                ("error", Value::Str("unauthorized".to_string())),
            ]),
        );
        return;
    }

    match ftype {
        T_STATUS => {
            let info = state
                .static_info
                .read()
                .map(|g| g.clone())
                .unwrap_or_else(|_| Value::obj(vec![("ok", Value::Bool(false))]));
            let _ = write_tcp_json(&mut stream, T_JSON_RESP, &info);
        }
        T_REQ => {
            handle_exec_req(stream, &state, &req);
        }
        T_BG_START => {
            handle_bg_start(&mut stream, &state, &req);
        }
        T_BG_STOP => {
            handle_bg_stop(&mut stream, &state, &req);
        }
        _ => {}
    }
}

fn write_broker_info_atomic(
    path: &PathBuf,
    port: u16,
    token: &str,
    distro: &str,
    effective_user: &str,
) -> io::Result<()> {
    let info = Value::obj(vec![
        ("port", Value::Int(port as i64)),
        ("token", Value::Str(token.to_string())),
        ("daemon_pid", Value::Int(std::process::id() as i64)),
        ("distro", Value::Str(distro.to_string())),
        ("user", Value::Str(effective_user.to_string())),
        ("backend", Value::Str("rust-mux".to_string())),
    ]);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, info.to_json_string().as_bytes())?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path)?;
    }
    Ok(())
}

fn ensure_broker_linux_extracted(dir: &PathBuf) -> io::Result<PathBuf> {
    let target = dir.join("broker-linux");
    if let Ok(existing) = fs::read(&target) {
        if existing == EMBEDDED_BROKER_LINUX {
            return Ok(target);
        }
    }
    let tmp = dir.join(format!("broker-linux.tmp-{}", std::process::id()));
    fs::write(&tmp, EMBEDDED_BROKER_LINUX)?;
    if fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&target);
        fs::rename(&tmp, &target)?;
    }
    Ok(target)
}

fn spawn_linux_broker(cfg: &Config, broker_linux_path: &str) -> io::Result<Child> {
    let launch = "cp -f \"$1\" /tmp/.wsl-bridge-broker && chmod 700 /tmp/.wsl-bridge-broker && exec /tmp/.wsl-bridge-broker";
    let mut cmd = Command::new(WSL_EXE);
    cfg.push_wsl_base_args(&mut cmd);
    cmd.args(["--exec", "/bin/sh", "-c", launch, "_", broker_linux_path])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | HIGH_PRIORITY_CLASS);
    cmd.spawn()
}

pub fn run_broker_daemon(cfg: &Config) -> i32 {
    install_ctrl_handler();
    let high_ok = set_current_high_priority();

    let mutex_name = format!("Global\\WslBridgeDaemon-{}", cfg.distro);
    let _guard = match NamedMutex::try_acquire(&mutex_name) {
        Ok(Some(g)) => g,
        Ok(None) => {
            append_daemon_log("daemon already running; exiting duplicate instance");
            return 0;
        }
        Err(_) => {
            let local_name = format!("Local\\WslBridgeDaemon-{}", cfg.distro);
            match NamedMutex::try_acquire(&local_name) {
                Ok(Some(g)) => g,
                Ok(None) => return 0,
                Err(e) => {
                    append_daemon_log(&format!("mutex error: {}", e));
                    return 1;
                }
            }
        }
    };

    let dir = local_data_dir();
    let _ = fs::create_dir_all(&dir);
    let my_pid = std::process::id();
    let _ = fs::write(daemon_pid_path(), my_pid.to_string());
    let _ = fs::remove_file(dir.join("broker.py"));

    let broker_bin_win = match ensure_broker_linux_extracted(&dir) {
        Ok(p) => p,
        Err(e) => {
            append_daemon_log(&format!("failed to extract broker-linux: {}", e));
            return 1;
        }
    };
    let broker_bin_linux = win_to_linux(&broker_bin_win.to_string_lossy());

    append_daemon_log(&format!(
        "daemon started (rust-mux broker) pid={} high_priority={} distro={} user={}",
        my_pid, high_ok, cfg.distro, cfg.user
    ));

    let listener = match TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            append_daemon_log(&format!("failed to bind 127.0.0.1:0: {}", e));
            return 1;
        }
    };
    let port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(e) => {
            append_daemon_log(&format!("failed to get local_addr: {}", e));
            return 1;
        }
    };

    let token = random_token_hex();
    let broker_info_win = broker_client::broker_info_path();
    let _ = fs::remove_file(&broker_info_win);

    let state = Arc::new(SharedState {
        token: token.clone(),
        static_info: RwLock::new(Value::obj(vec![("ok", Value::Bool(false))])),
        mux: RwLock::new(None),
    });

    // Blocking accept loop -> 0ms polling overhead on incoming TCP connections!
    let accept_state = Arc::clone(&state);
    let accept_handle = thread::spawn(move || {
        for incoming in listener.incoming() {
            if ctrl_triggered() {
                break;
            }
            if let Ok(stream) = incoming {
                let st = Arc::clone(&accept_state);
                thread::spawn(move || handle_client(stream, st));
            }
        }
    });

    let mut backoff_sec: u64 = 1;
    while !ctrl_triggered() {
        let started_at = Instant::now();
        let mut child = match spawn_linux_broker(cfg, &broker_bin_linux) {
            Ok(c) => c,
            Err(e) => {
                append_daemon_log(&format!(
                    "failed to spawn rust-mux linux broker: {} (retry in {}s)",
                    e, backoff_sec
                ));
                for _ in 0..(backoff_sec * 10) {
                    if ctrl_triggered() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                backoff_sec = (backoff_sec * 2).min(15);
                continue;
            }
        };

        let child_pid = child.id();
        let child_stdin = match child.stdin.take() {
            Some(s) => s,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                continue;
            }
        };
        let mut child_stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                continue;
            }
        };
        let child_stderr = child.stderr.take();

        // Wait for initial M_READY frame carrying static host probe info
        match read_mux_frame(&mut child_stdout) {
            Ok((0, M_READY, data)) => {
                let text = String::from_utf8_lossy(&data);
                let parsed = parse_status_probe_output(&text);
                let eff_user = parsed
                    .get("effective_user")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                let mux = Arc::new(MuxConn {
                    writer: Mutex::new(child_stdin),
                    streams: Mutex::new(HashMap::new()),
                    next_id: AtomicU32::new(1),
                    alive: AtomicBool::new(true),
                });

                if let Ok(mut w) = state.static_info.write() {
                    *w = parsed;
                }
                if let Ok(mut m) = state.mux.write() {
                    *m = Some(Arc::clone(&mux));
                }

                if let Err(e) = write_broker_info_atomic(
                    &broker_info_win,
                    port,
                    &token,
                    &cfg.distro,
                    &eff_user,
                ) {
                    append_daemon_log(&format!("failed to write broker.json: {}", e));
                } else {
                    append_daemon_log(&format!(
                        "rust-mux broker ready on 127.0.0.1:{} child_pid={} distro={} effective_user={}",
                        port, child_pid, cfg.distro, eff_user
                    ));
                }

                // Read multiplexed frames from Rust broker until EOF or shutdown
                let mux_rd = Arc::clone(&mux);
                let rd_handle = thread::spawn(move || {
                    while let Ok((sid, ftype, payload)) = read_mux_frame(&mut child_stdout) {
                        if sid == 0 {
                            continue;
                        }
                        let tx_opt = mux_rd
                            .streams
                            .lock()
                            .ok()
                            .and_then(|map| map.get(&sid).cloned());
                        if let Some(tx) = tx_opt {
                            let _ = tx.send((ftype, payload));
                        }
                    }
                    mux_rd.fail_all();
                });

                // Monitor ctrl_triggered while child stays alive
                loop {
                    if !mux.alive.load(Ordering::Acquire) {
                        break;
                    }
                    if ctrl_triggered() {
                        let _ = child.kill();
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }

                let _ = rd_handle.join();
                mux.fail_all();
                if let Ok(mut m) = state.mux.write() {
                    *m = None;
                }
            }
            Ok((sid, ftype, _)) => {
                append_daemon_log(&format!(
                    "rust-mux broker unexpected initial frame sid={} type={}",
                    sid, ftype
                ));
                let _ = child.kill();
            }
            Err(e) => {
                append_daemon_log(&format!("rust-mux broker failed before M_READY: {}", e));
                let _ = child.kill();
            }
        }

        let mut err_text = String::new();
        if let Some(mut se) = child_stderr {
            let _ = se.read_to_string(&mut err_text);
        }
        let code = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
        let err_trim = err_text.trim();
        if err_trim.is_empty() {
            append_daemon_log(&format!(
                "rust-mux linux broker exited rc={} after {}s",
                code,
                started_at.elapsed().as_secs()
            ));
        } else {
            append_daemon_log(&format!(
                "rust-mux linux broker exited rc={} after {}s stderr='{}'",
                code,
                started_at.elapsed().as_secs(),
                err_trim
            ));
        }

        if ctrl_triggered() {
            break;
        }
        if started_at.elapsed().as_secs() >= 30 {
            backoff_sec = 1;
        }
        for _ in 0..(backoff_sec * 10) {
            if ctrl_triggered() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        backoff_sec = (backoff_sec * 2).min(15);
    }

    // Wake blocking accept thread
    let _ = TcpStream::connect(("127.0.0.1", port));
    let _ = accept_handle.join();
    let _ = fs::remove_file(daemon_pid_path());
    let _ = fs::remove_file(&broker_info_win);
    append_daemon_log("daemon stopped cleanly");
    0
}
