//! Graceful rolling hot-upgrade (Supervisor + Worker with WSADuplicateSocketW handoff).
//!
//! Architecture:
//! - **Supervisor** holds the listening TCP socket (port 22) and a local Admin/SYSTEM-only
//!   Named Pipe control endpoint (`\\.\pipe\DropbearWin-Control-<service>`).
//! - **Worker** is spawned from a versioned staged copy under `<data_dir>\workers\`
//!   and receives accepted TCP sockets via Windows `WSADuplicateSocketW` / `WSASocketW`.
//! - **Hot-Upgrade** (`--hot-upgrade <new_exe>`) stages and boots a new Worker generation,
//!   waits for its `ready` handshake, atomically routes all new connections to the new Worker
//!   (0 ms listener gap), and sends `drain` to the old Worker so all existing SSH sessions
//!   continue uninterrupted until they naturally disconnect.

use crate::account::AccountStore;
use std::future::Future;
use std::path::Path;

pub fn sanitize_pipe_token(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        crate::service::DEFAULT_SERVICE_NAME.to_string()
    } else {
        cleaned
    }
}

pub fn control_pipe_name(service_name: &str) -> String {
    format!(
        r"\\.\pipe\DropbearWin-Control-{}",
        sanitize_pipe_token(service_name)
    )
}

pub fn worker_pipe_name(sup_pid: u32, generation: u64, nonce: u32) -> String {
    format!(
        r"\\.\pipe\DropbearWin-Worker-{}-g{}-{}",
        sup_pid, generation, nonce
    )
}

pub fn staged_worker_filename(generation: u64, sup_pid: u32) -> String {
    format!("dropbear-worker-g{}-p{}.exe", generation, sup_pid)
}

pub fn is_staged_worker_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("dropbear-worker-g") && lower.ends_with(".exe")
}

pub fn validate_pe_binary(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot stat '{}': {}", path.display(), e))?;
    if !meta.is_file() {
        return Err(format!("'{}' is not a regular file", path.display()));
    }
    if meta.len() < 64 {
        return Err(format!(
            "'{}' is too small ({} bytes) to be a valid Windows executable",
            path.display(),
            meta.len()
        ));
    }
    use std::io::Read;
    let mut f = std::fs::File::open(path)
        .map_err(|e| format!("cannot open '{}': {}", path.display(), e))?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .map_err(|e| format!("cannot read PE header of '{}': {}", path.display(), e))?;
    if &magic != b"MZ" {
        return Err(format!(
            "'{}' is not a valid Windows PE executable (missing MZ header)",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(any(windows, test))]
async fn wait_for_installed_worker(
    installed: &Path,
    worker: &Path,
    timeout: std::time::Duration,
) -> std::io::Result<bool> {
    use std::io::ErrorKind;
    let expected = tokio::fs::read(worker).await?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tokio::fs::metadata(installed).await {
            Ok(meta) if meta.len() == expected.len() as u64 => match tokio::fs::read(installed).await {
                Ok(bytes) if bytes == expected => return Ok(true),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                #[cfg(windows)]
                Err(e) if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32) => {}
                Err(e) => return Err(e),
            },
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(false);
        }
        tokio::time::sleep_until((now + std::time::Duration::from_millis(250)).min(deadline)).await;
    }
}

#[cfg(not(windows))]
pub async fn run_supervisor_with_shutdown<F>(
    _service_name: &str,
    bind_addr: &str,
    port: u16,
    accounts: AccountStore,
    shutdown: F,
) -> Result<(), String>
where
    F: Future<Output = ()> + Send,
{
    crate::server::run_ssh_server_with_shutdown(bind_addr, port, accounts, shutdown).await
}

#[cfg(not(windows))]
pub async fn run_worker(
    _worker_pipe: &str,
    _port: u16,
    _accounts: AccountStore,
) -> Result<(), String> {
    Err("hot-upgrade worker mode is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn cli_hot_upgrade(
    _service_name: &str,
    _exe_path: &str,
    _sync_installed: bool,
) -> Result<String, String> {
    Err("--hot-upgrade is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn cli_hot_reload(_service_name: &str) -> Result<String, String> {
    Err("--hot-reload is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn cli_hot_status(_service_name: &str) -> Result<String, String> {
    Err("--hot-status is only supported on Windows".to_string())
}

#[cfg(windows)]
pub use imp::{
    cli_hot_reload, cli_hot_status, cli_hot_upgrade, run_supervisor_with_shutdown, run_worker,
};

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::{agent, server, wsl::WslSupervisor};
    use serde_json::{json, Value};
    use std::ffi::OsStr;
    use std::path::PathBuf;
    use std::net::SocketAddr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawSocket, FromRawSocket};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Once};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeServer, ServerOptions,
    };
    use tokio::net::{TcpListener, TcpStream};
    use tokio::process::{Child, Command};
    use tokio::sync::{Mutex, Notify};
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HLOCAL};
    use windows_sys::Win32::Networking::WinSock::{
        WSADuplicateSocketW, WSAGetLastError, WSASocketW, WSAStartup, FROM_PROTOCOL_INFO,
        INVALID_SOCKET, WSADATA, WSAPROTOCOL_INFOW, WSA_FLAG_OVERLAPPED,
    };
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};

    const SDDL_REVISION_1: u32 = 1;
    const PIPE_SDDL_ADMIN_SYSTEM: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)";

    static WINSOCK_INIT: Once = Once::new();

    fn ensure_winsock_initialized() {
        WINSOCK_INIT.call_once(|| unsafe {
            let mut wsa: WSADATA = std::mem::zeroed();
            let _ = WSAStartup(0x0202, &mut wsa);
        });
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn create_secured_pipe_server(
        pipe_name: &str,
        first_instance: bool,
    ) -> std::io::Result<NamedPipeServer> {
        let mut opts = ServerOptions::new();
        opts.first_pipe_instance(first_instance)
            .reject_remote_clients(true);

        if crate::service::is_current_process_admin() {
            let sddl_w = to_wide(PIPE_SDDL_ADMIN_SYSTEM);
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl_w.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            };
            if ok != 0 && !sd.is_null() {
                let mut sa = SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: sd,
                    bInheritHandle: 0,
                };
                let res = unsafe {
                    opts.create_with_security_attributes_raw(
                        pipe_name,
                        (&mut sa as *mut SECURITY_ATTRIBUTES).cast(),
                    )
                };
                unsafe {
                    LocalFree(sd as HLOCAL);
                }
                return res;
            }
        }
        opts.create(pipe_name)
    }

    fn duplicate_socket_for_pid(raw_sock: usize, target_pid: u32) -> Result<Vec<u8>, String> {
        ensure_winsock_initialized();
        let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
        let rc = unsafe { WSADuplicateSocketW(raw_sock, target_pid, &mut info) };
        if rc != 0 {
            let err = unsafe { WSAGetLastError() };
            return Err(format!("WSADuplicateSocketW failed: WSA error {}", err));
        }
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&info as *const WSAPROTOCOL_INFOW).cast::<u8>(),
                std::mem::size_of::<WSAPROTOCOL_INFOW>(),
            )
        };
        Ok(bytes.to_vec())
    }

    fn restore_socket_from_info(bytes: &[u8]) -> Result<std::net::TcpStream, String> {
        ensure_winsock_initialized();
        if bytes.len() != std::mem::size_of::<WSAPROTOCOL_INFOW>() {
            return Err(format!(
                "invalid WSAPROTOCOL_INFOW size: got {}, expected {}",
                bytes.len(),
                std::mem::size_of::<WSAPROTOCOL_INFOW>()
            ));
        }
        let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                (&mut info as *mut WSAPROTOCOL_INFOW).cast::<u8>(),
                bytes.len(),
            );
        }
        let sock = unsafe {
            WSASocketW(
                FROM_PROTOCOL_INFO,
                FROM_PROTOCOL_INFO,
                FROM_PROTOCOL_INFO,
                &info,
                0,
                WSA_FLAG_OVERLAPPED,
            )
        };
        if sock == INVALID_SOCKET {
            let err = unsafe { WSAGetLastError() };
            return Err(format!("WSASocketW failed: WSA error {}", err));
        }
        let std_stream = unsafe { std::net::TcpStream::from_raw_socket(sock as _) };
        std_stream
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {}", e))?;
        Ok(std_stream)
    }

    async fn write_json_line<W: AsyncWriteExt + Unpin>(
        w: &mut W,
        val: &Value,
    ) -> Result<(), String> {
        let mut line = serde_json::to_string(val)
            .map_err(|e| format!("json serialize error: {}", e))?;
        line.push('\n');
        w.write_all(line.as_bytes())
            .await
            .map_err(|e| format!("pipe write error: {}", e))?;
        w.flush()
            .await
            .map_err(|e| format!("pipe flush error: {}", e))
    }

    async fn read_json_line<R: AsyncBufReadExt + Unpin>(
        r: &mut R,
        timeout: Duration,
    ) -> Result<Option<Value>, String> {
        let mut line = String::new();
        let n = tokio::time::timeout(timeout, r.read_line(&mut line))
            .await
            .map_err(|_| "pipe read timed out".to_string())?
            .map_err(|e| format!("pipe read error: {}", e))?;
        if n == 0 {
            return Ok(None);
        }
        let v: Value = serde_json::from_str(line.trim())
            .map_err(|e| format!("invalid json from pipe: {}", e))?;
        Ok(Some(v))
    }

    struct SessionGuard {
        active: Arc<AtomicUsize>,
        zero_notify: Arc<Notify>,
    }

    impl Drop for SessionGuard {
        fn drop(&mut self) {
            let prev = self.active.fetch_sub(1, Ordering::SeqCst);
            if prev <= 1 {
                self.zero_notify.notify_waiters();
            }
        }
    }

    pub async fn run_worker(
        worker_pipe: &str,
        port: u16,
        accounts: AccountStore,
    ) -> Result<(), String> {
        ensure_winsock_initialized();
        let config = server::build_ssh_config(&accounts)?;
        let wsl_supervisor = WslSupervisor::start();

        let client = {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                match ClientOptions::new().open(worker_pipe) {
                    Ok(c) => break c,
                    Err(e) => {
                        if std::time::Instant::now() >= deadline {
                            wsl_supervisor.stop();
                            return Err(format!(
                                "worker failed to connect to pipe '{}': {}",
                                worker_pipe, e
                            ));
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        };

        if std::env::var_os("DROPBEAR_SUPERVISOR_MANAGES_INSTALL").is_none() {
            match legacy_install_target(&client) {
                Ok(Some(installed)) => {
                    tokio::spawn(reconcile_legacy_install(installed, accounts.data_dir.clone()));
                }
                Ok(None) => {}
                Err(e) => eprintln!("worker could not locate the Supervisor installation: {}", e),
            }
        }

        let (rd_half, mut wr_half) = tokio::io::split(client);
        let mut rd = BufReader::new(rd_half);

        write_json_line(
            &mut wr_half,
            &json!({
                "type": "ready",
                "pid": std::process::id(),
                "version": agent::SERVER_VERSION,
            }),
        )
        .await?;

        let active_sessions = Arc::new(AtomicUsize::new(0));
        let total_sessions = Arc::new(AtomicUsize::new(0));
        let zero_notify = Arc::new(Notify::new());
        let mut immediate_shutdown = false;

        loop {
            let mut line = String::new();
            let n = match rd.read_line(&mut line).await {
                Ok(n) => n,
                Err(_) => break,
            };
            if n == 0 {
                // Supervisor disconnected; drain existing sessions gracefully.
                break;
            }
            let msg: Value = match serde_json::from_str(line.trim()) {
                Ok(v) => v,
                Err(_) => continue,
            };
            match msg.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                "socket" => {
                    let peer = msg
                        .get("peer")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse::<SocketAddr>().ok());
                    let info_hex = msg.get("info").and_then(|v| v.as_str()).unwrap_or("");
                    let restored = hex::decode(info_hex)
                        .map_err(|e| format!("hex decode failed: {}", e))
                        .and_then(|b| restore_socket_from_info(&b))
                        .and_then(|std_s| {
                            TcpStream::from_std(std_s)
                                .map_err(|e| format!("tokio TcpStream::from_std failed: {}", e))
                        });
                    match restored {
                        Ok(tcp_stream) => {
                            let _ = write_json_line(&mut wr_half, &json!({ "type": "accepted" }))
                                .await;
                            active_sessions.fetch_add(1, Ordering::SeqCst);
                            total_sessions.fetch_add(1, Ordering::SeqCst);
                            let guard = SessionGuard {
                                active: active_sessions.clone(),
                                zero_notify: zero_notify.clone(),
                            };
                            let cfg = config.clone();
                            let acc = accounts.clone();
                            tokio::spawn(async move {
                                let _guard = guard;
                                let _ = server::run_single_connection(
                                    cfg, acc, port, tcp_stream, peer,
                                )
                                .await;
                            });
                        }
                        Err(e) => {
                            let _ = write_json_line(
                                &mut wr_half,
                                &json!({ "type": "error", "error": e }),
                            )
                            .await;
                        }
                    }
                }
                "ping" => {
                    let _ = write_json_line(
                        &mut wr_half,
                        &json!({
                            "type": "pong",
                            "active_sessions": active_sessions.load(Ordering::SeqCst),
                            "total_sessions": total_sessions.load(Ordering::SeqCst),
                        }),
                    )
                    .await;
                }
                "drain" => {
                    let cur = active_sessions.load(Ordering::SeqCst);
                    let _ = write_json_line(
                        &mut wr_half,
                        &json!({
                            "type": "draining",
                            "active_sessions": cur,
                        }),
                    )
                    .await;
                    break;
                }
                "shutdown" => {
                    let _ = write_json_line(&mut wr_half, &json!({ "type": "shutting_down" }))
                        .await;
                    immediate_shutdown = true;
                    break;
                }
                _ => {}
            }
        }

        // Drop IPC pipe before draining so supervisor knows drain ack completed.
        drop(rd);
        drop(wr_half);

        if !immediate_shutdown {
            while active_sessions.load(Ordering::SeqCst) > 0 {
                zero_notify.notified().await;
            }
        }

        wsl_supervisor.stop();
        crate::sftp::cleanup_ephemeral_temp_dir();
        Ok(())
    }

    struct ActiveWorker {
        generation: u64,
        pid: u32,
        version: String,
        staged_exe: PathBuf,
        rd: BufReader<ReadHalf<NamedPipeServer>>,
        wr: WriteHalf<NamedPipeServer>,
        child: Child,
    }

    #[derive(Clone)]
    struct DrainingWorkerInfo {
        generation: u64,
        pid: u32,
        version: String,
        staged_exe: PathBuf,
        initial_active_sessions: usize,
    }

    struct SupervisorState {
        sup_pid: u32,
        bind_addr: String,
        port: u16,
        data_dir: PathBuf,
        workers_dir: PathBuf,
        latest_source_exe: PathBuf,
        installed_exe: PathBuf,
        next_gen: u64,
        nonce: u32,
        active: Option<ActiveWorker>,
        draining: Arc<Mutex<Vec<DrainingWorkerInfo>>>,
    }

    impl SupervisorState {
        fn cleanup_stale_workers(workers_dir: &Path) {
            let Ok(entries) = std::fs::read_dir(workers_dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if is_staged_worker_filename(name) {
                        // Windows refuses to delete executables currently running; safe best-effort.
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }

        async fn spawn_worker_from(&mut self, source_exe: &Path) -> Result<ActiveWorker, String> {
            validate_pe_binary(source_exe)?;
            std::fs::create_dir_all(&self.workers_dir).map_err(|e| {
                format!(
                    "failed to create workers dir '{}': {}",
                    self.workers_dir.display(),
                    e
                )
            })?;

            let gen = self.next_gen;
            self.next_gen += 1;
            self.nonce = self.nonce.wrapping_add(1);

            let staged_exe = self
                .workers_dir
                .join(staged_worker_filename(gen, self.sup_pid));
            let _ = std::fs::remove_file(&staged_exe);
            std::fs::copy(source_exe, &staged_exe).map_err(|e| {
                format!(
                    "failed to stage worker '{}' -> '{}': {}",
                    source_exe.display(),
                    staged_exe.display(),
                    e
                )
            })?;

            let pipe_name = worker_pipe_name(self.sup_pid, gen, self.nonce);
            let pipe_server = create_secured_pipe_server(&pipe_name, true).map_err(|e| {
                let _ = std::fs::remove_file(&staged_exe);
                format!("failed to create worker pipe '{}': {}", pipe_name, e)
            })?;

            let mut cmd = Command::new(&staged_exe);
            cmd.env("DROPBEAR_SUPERVISOR_MANAGES_INSTALL", "1")
                .arg("--worker")
                .arg("--worker-pipe")
                .arg(&pipe_name)
                .arg("--port")
                .arg(self.port.to_string())
                .arg("--data-dir")
                .arg(&self.data_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::inherit());

            let mut child = cmd.spawn().map_err(|e| {
                let _ = std::fs::remove_file(&staged_exe);
                format!("failed to spawn worker '{}': {}", staged_exe.display(), e)
            })?;

            let connect_res = tokio::time::timeout(
                Duration::from_secs(15),
                pipe_server.connect(),
            )
            .await;

            match connect_res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let _ = child.kill().await;
                    let _ = std::fs::remove_file(&staged_exe);
                    return Err(format!("worker pipe connect failed: {}", e));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = std::fs::remove_file(&staged_exe);
                    return Err("timed out waiting for new worker to connect".to_string());
                }
            }

            let (rd_half, wr_half) = tokio::io::split(pipe_server);
            let mut rd = BufReader::new(rd_half);

            let ready = match read_json_line(&mut rd, Duration::from_secs(15)).await {
                Ok(Some(v)) if v.get("type").and_then(|t| t.as_str()) == Some("ready") => v,
                Ok(other) => {
                    let _ = child.kill().await;
                    let _ = std::fs::remove_file(&staged_exe);
                    return Err(format!("unexpected worker handshake: {:?}", other));
                }
                Err(e) => {
                    let _ = child.kill().await;
                    let _ = std::fs::remove_file(&staged_exe);
                    return Err(format!("worker ready handshake failed: {}", e));
                }
            };

            let pid = ready
                .get("pid")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .or_else(|| child.id())
                .unwrap_or(0);
            let version = ready
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();

            Ok(ActiveWorker {
                generation: gen,
                pid,
                version,
                staged_exe,
                rd,
                wr: wr_half,
                child,
            })
        }

        async fn drain_old_worker(&self, mut old: ActiveWorker) -> usize {
            let mut initial_active = 0usize;
            if write_json_line(&mut old.wr, &json!({ "type": "drain" }))
                .await
                .is_ok()
            {
                if let Ok(Some(ack)) = read_json_line(&mut old.rd, Duration::from_secs(3)).await {
                    initial_active = ack
                        .get("active_sessions")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                }
            }
            drop(old.rd);
            drop(old.wr);

            let info = DrainingWorkerInfo {
                generation: old.generation,
                pid: old.pid,
                version: old.version.clone(),
                staged_exe: old.staged_exe.clone(),
                initial_active_sessions: initial_active,
            };
            self.draining.lock().await.push(info);

            let draining_list = self.draining.clone();
            let pid = old.pid;
            let staged_exe = old.staged_exe;
            let mut child = old.child;
            tokio::spawn(async move {
                let _ = child.wait().await;
                let _ = std::fs::remove_file(&staged_exe);
                let mut list = draining_list.lock().await;
                list.retain(|w| w.pid != pid);
            });

            initial_active
        }

        async fn query_active_stats(&mut self) -> Option<(usize, usize)> {
            let worker = self.active.as_mut()?;
            if write_json_line(&mut worker.wr, &json!({ "type": "ping" }))
                .await
                .is_err()
            {
                return None;
            }
            let pong = read_json_line(&mut worker.rd, Duration::from_secs(3))
                .await
                .ok()??;
            let active = pong
                .get("active_sessions")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let total = pong
                .get("total_sessions")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            Some((active, total))
        }

        async fn handoff_socket(
            &mut self,
            std_stream: &std::net::TcpStream,
            peer: SocketAddr,
        ) -> Result<(), String> {
            let raw_sock = std_stream.as_raw_socket() as usize;
            for attempt in 0..2 {
                if self.active.is_none() {
                    let src = self.latest_source_exe.clone();
                    let w = self.spawn_worker_from(&src).await?;
                    self.active = Some(w);
                }
                let target_pid = self.active.as_ref().unwrap().pid;
                let info_bytes = duplicate_socket_for_pid(raw_sock, target_pid);
                let send_res = match info_bytes {
                    Ok(bytes) => {
                        let worker = self.active.as_mut().unwrap();
                        let msg = json!({
                            "type": "socket",
                            "peer": peer.to_string(),
                            "info": hex::encode(&bytes),
                        });
                        match write_json_line(&mut worker.wr, &msg).await {
                            Ok(()) => {
                                match read_json_line(&mut worker.rd, Duration::from_secs(5)).await {
                                    Ok(Some(v))
                                        if v.get("type").and_then(|t| t.as_str())
                                            == Some("accepted") =>
                                    {
                                        Ok(())
                                    }
                                    Ok(other) => {
                                        Err(format!("worker rejected socket: {:?}", other))
                                    }
                                    Err(e) => Err(e),
                                }
                            }
                            Err(e) => Err(e),
                        }
                    }
                    Err(e) => Err(e),
                };

                match send_res {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        eprintln!(
                            "[dropbear-supervisor] socket handoff failed (attempt {}): {}; respawning worker",
                            attempt + 1,
                            e
                        );
                        if let Some(dead) = self.active.take() {
                            let _ = self.drain_old_worker(dead).await;
                        }
                        if attempt == 1 {
                            return Err(e);
                        }
                    }
                }
            }
            Err("socket handoff exhausted retries".to_string())
        }
    }

    fn legacy_install_target(client: &tokio::net::windows::named_pipe::NamedPipeClient) -> Result<Option<PathBuf>, String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
        use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};

        let mut pid = 0;
        if unsafe { GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let mut buf = vec![0; 32_768];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) };
        let error = std::io::Error::last_os_error();
        unsafe { CloseHandle(process); }
        if ok == 0 {
            return Err(error.to_string());
        }
        let image = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        let Some(dir) = image.parent().filter(|p| managed_install(p)) else {
            return Ok(None);
        };
        let name = image.file_name().expect("Supervisor image name").to_string_lossy();
        // The live Supervisor can already be running from the renamed image (.exe.prev or .exe.prev.<rand>).
        let installed_name = super::base_installed_name(&name);
        Ok(Some(dir.join(installed_name)))
    }

    fn managed_install(dir: &Path) -> bool {
        dir.join(crate::service::INSTALLED_MARKER_FILE).is_file()
    }

    fn sweep_unlocked_prev_binaries(install_dir: &Path) -> usize {
        let mut removed = 0usize;
        if let Ok(rd) = std::fs::read_dir(install_dir) {
            for entry in rd.flatten() {
                let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if fname.ends_with(".exe.prev") || fname.contains(".exe.prev.") {
                    if std::fs::remove_file(entry.path()).is_ok() {
                        removed += 1;
                    }
                }
            }
        }
        removed
    }

    fn install_maintenance(installed: &Path) -> Value {
        let install_dir = installed.parent().expect("installation directory");
        let shims = crate::service::ensure_cli_shims_in_dir(install_dir, installed);
        let swept_prev = sweep_unlocked_prev_binaries(install_dir);
        let configs = crate::service::sanitize_all_codex_configs_on_host();
        let ok = shims.is_ok() && configs.iter().all(|r| r.get("error").is_none());
        json!({
            "ok": ok,
            "cli_shims_error": shims.err().map(|e| e.to_string()),
            "swept_prev_binaries": swept_prev,
            "codex_configs_cleaned": configs,
        })
    }

    fn log_install_maintenance(data_dir: &Path, details: &Value) {
        use std::io::Write;
        let path = data_dir.join("service.log");
        let pid = std::process::id();
        let line = format!("install maintenance pid={} {}\n", pid, details);
        if let Err(e) = std::fs::OpenOptions::new().create(true).append(true).open(&path)
            .and_then(|mut file| file.write_all(line.as_bytes()))
        {
            eprintln!("{}: {}", path.display(), e);
            eprint!("{}", line);
        }
    }

    async fn reconcile_legacy_install(installed: PathBuf, data_dir: PathBuf) {
        // Old supervisors send no sync flag and copy the image only after Ready.
        // Neither the staged worker nor the supervisor's renamed .prev is the shim target.
        let result = async {
            let worker = std::env::current_exe().map_err(|e| e.to_string())?;
            if !wait_for_installed_worker(&installed, &worker, Duration::from_secs(30)).await
                .map_err(|e| e.to_string())?
            {
                // This is also the expected outcome for --no-sync-installed.
                return Ok(json!({"status": "installed_image_did_not_match_worker"}));
            }
            let installed = installed.clone();
            tokio::task::spawn_blocking(move || install_maintenance(&installed)).await
                .map_err(|e| e.to_string())
        }.await;
        let report = result.unwrap_or_else(|e| json!({"ok": false, "error": e, "installed": installed}));
        log_install_maintenance(&data_dir, &report);
    }

    fn sync_installed_executable(new_exe: &Path, current_exe: &Path) -> Result<bool, String> {
        let source = std::fs::canonicalize(new_exe).map_err(|e| format!("{}: {}", new_exe.display(), e))?;
        if crate::service::same_file_bytes(&source, current_exe) {
            return Ok(false);
        }
        // Copy to a sibling first. Overwriting the existing inode in place
        // would also overwrite shims still linked to that image.
        let staged = crate::service::sibling_stage_path(current_exe);
        if let Err(e) = std::fs::copy(&source, &staged)
            .and_then(|_| crate::service::publish_executable(&staged, current_exe))
        {
            let _ = std::fs::remove_file(&staged);
            return Err(format!("failed to publish '{}' at '{}': {}", source.display(), current_exe.display(), e));
        }

        // Refresh embedded wsl-bridge if present alongside the installed directory.
        if let Some(install_dir) = current_exe.parent() {
            let _ = std::process::Command::new(current_exe)
                .arg("--wsl-bridge")
                .arg("--extract")
                .arg(install_dir)
                .status();
            let wsl_shims = Path::new(r"C:\Program Files\wsl-bridge");
            if wsl_shims.is_dir() {
                let _ = std::process::Command::new(current_exe)
                    .arg("--wsl-bridge")
                    .arg("--install-shims")
                    .arg(wsl_shims)
                    .status();
            }
        }
        Ok(true)
    }

    async fn handle_control_request(
        state: &Arc<Mutex<SupervisorState>>,
        req: Value,
    ) -> Value {
        let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        match cmd {
            "hot_status" => {
                let mut st = state.lock().await;
                let stats = st.query_active_stats().await;
                let active_json = st.active.as_ref().map(|w| {
                    let (act, tot) = stats.unwrap_or((0, 0));
                    json!({
                        "generation": w.generation,
                        "pid": w.pid,
                        "version": w.version,
                        "staged_exe": w.staged_exe.to_string_lossy(),
                        "active_sessions": act,
                        "total_sessions": tot,
                    })
                });
                let draining: Vec<Value> = st
                    .draining
                    .lock()
                    .await
                    .iter()
                    .map(|d| {
                        json!({
                            "generation": d.generation,
                            "pid": d.pid,
                            "version": d.version,
                            "staged_exe": d.staged_exe.to_string_lossy(),
                            "initial_active_sessions": d.initial_active_sessions,
                        })
                    })
                    .collect();
                json!({
                    "ok": true,
                    "supervisor_pid": st.sup_pid,
                    "supervisor_version": agent::SERVER_VERSION,
                    "bind_addr": st.bind_addr,
                    "port": st.port,
                    "active_worker": active_json,
                    "draining_workers": draining,
                })
            }
            "hot_upgrade" | "hot_reload" => {
                let (source_exe, sync_installed) = if cmd == "hot_reload" {
                    (PathBuf::new(), false)
                } else {
                    let p = match req.get("exe").and_then(|v| v.as_str()) {
                        Some(s) if !s.trim().is_empty() => PathBuf::from(s.trim()),
                        _ => {
                            return json!({
                                "ok": false,
                                "error": "missing 'exe' path in hot_upgrade request",
                            });
                        }
                    };
                    let sync = req
                        .get("sync_installed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    (p, sync)
                };

                let mut st = state.lock().await;
                let source_exe = if cmd == "hot_reload" { st.latest_source_exe.clone() } else { source_exe };
                let new_worker = match st.spawn_worker_from(&source_exe).await {
                    Ok(w) => w,
                    Err(e) => {
                        return json!({
                            "ok": false,
                            "error": format!("new worker failed to start (old worker kept active): {}", e),
                        });
                    }
                };

                let new_gen = new_worker.generation;
                let new_pid = new_worker.pid;
                let new_ver = new_worker.version.clone();
                let staged_exe = new_worker.staged_exe.clone();
                let old_worker = st.active.replace(new_worker);
                st.latest_source_exe = staged_exe.clone();

                let (old_pid, old_ver, old_sessions) = match old_worker {
                    Some(old) => {
                        let pid = old.pid;
                        let ver = old.version.clone();
                        let sessions = st.drain_old_worker(old).await;
                        (Some(pid), Some(ver), sessions)
                    }
                    None => (None, None, 0),
                };

                let (synced, sync_warning) = if sync_installed {
                    match sync_installed_executable(&staged_exe, &st.installed_exe) {
                        Ok(changed) => (changed, None),
                        Err(e) => (false, Some(e)),
                    }
                } else {
                    (false, None)
                };

                if sync_installed && sync_warning.is_none() {
                    st.latest_source_exe = st.installed_exe.clone();
                }
                let maintenance = (sync_installed && sync_warning.is_none()
                    && st.installed_exe.parent().is_some_and(managed_install))
                    .then(|| install_maintenance(&st.installed_exe));
                let draining_count = st.draining.lock().await.len();
                let mut resp = json!({
                    "ok": true,
                    "generation": new_gen,
                    "old_pid": old_pid,
                    "new_pid": new_pid,
                    "old_version": old_ver,
                    "new_version": new_ver,
                    "old_active_sessions": old_sessions,
                    "draining_workers": draining_count,
                    "synced_installed": synced,
                    "install_maintenance": maintenance,
                });
                if let Some(w) = sync_warning {
                    resp["sync_warning"] = Value::String(w);
                }
                resp
            }
            other => json!({
                "ok": false,
                "error": format!("unknown control command: '{}'", other),
            }),
        }
    }

    pub async fn run_supervisor_with_shutdown<F>(
        service_name: &str,
        bind_addr: &str,
        port: u16,
        accounts: AccountStore,
        shutdown: F,
    ) -> Result<(), String>
    where
        F: Future<Output = ()> + Send,
    {
        ensure_winsock_initialized();
        // Ensure hostkey exists before spawning the first worker so all workers share one key.
        let _ = accounts.load_or_create_hostkey()?;

        let addr = format!("{}:{}", bind_addr, port);
        let listener = TcpListener::bind(&addr)
            .await
            .map_err(|e| format!("failed to bind {}: {}", addr, e))?;

        let sup_pid = std::process::id();
        let current_exe = std::env::current_exe()
            .map_err(|e| format!("cannot resolve current_exe: {}", e))?;
        if current_exe.parent().is_some_and(managed_install) {
            let report = install_maintenance(&current_exe);
            log_install_maintenance(&accounts.data_dir, &report);
        }
        let workers_dir = accounts.data_dir.join("workers");
        SupervisorState::cleanup_stale_workers(&workers_dir);

        let mut initial_state = SupervisorState {
            sup_pid,
            bind_addr: bind_addr.to_string(),
            port,
            data_dir: accounts.data_dir.clone(),
            workers_dir,
            latest_source_exe: current_exe.clone(),
            installed_exe: current_exe.clone(),
            next_gen: 1,
            nonce: 1,
            active: None,
            draining: Arc::new(Mutex::new(Vec::new())),
        };

        let first_worker = initial_state.spawn_worker_from(&current_exe).await?;
        eprintln!(
            "[{}] supervisor (pid={}) listening on {} -> worker g{} (pid={}) [control={}]",
            agent::SERVER_VERSION,
            sup_pid,
            addr,
            first_worker.generation,
            first_worker.pid,
            control_pipe_name(service_name)
        );
        initial_state.active = Some(first_worker);

        let state = Arc::new(Mutex::new(initial_state));

        // Control Named Pipe server task
        let ctrl_pipe_name = control_pipe_name(service_name);
        let ctrl_state = state.clone();
        let ctrl_stop = Arc::new(Notify::new());
        let ctrl_stop_rx = ctrl_stop.clone();

        let ctrl_task = tokio::spawn(async move {
            let mut server = match create_secured_pipe_server(&ctrl_pipe_name, true) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!(
                        "[dropbear-supervisor] failed to create control pipe '{}': {}",
                        ctrl_pipe_name, e
                    );
                    return;
                }
            };
            loop {
                tokio::select! {
                    _ = ctrl_stop_rx.notified() => break,
                    res = server.connect() => {
                        if res.is_err() {
                            break;
                        }
                        let connected = server;
                        server = match create_secured_pipe_server(&ctrl_pipe_name, false) {
                            Ok(s) => s,
                            Err(_) => break,
                        };
                        let st = ctrl_state.clone();
                        tokio::spawn(async move {
                            let (rd_h, mut wr_h) = tokio::io::split(connected);
                            let mut rd = BufReader::new(rd_h);
                            if let Ok(Some(req)) = read_json_line(&mut rd, Duration::from_secs(10)).await {
                                let resp = handle_control_request(&st, req).await;
                                let _ = write_json_line(&mut wr_h, &resp).await;
                            }
                        });
                    }
                }
            }
        });

        tokio::pin!(shutdown);
        let result: Result<(), String> = loop {
            tokio::select! {
                _ = &mut shutdown => {
                    break Ok(());
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer)) => {
                            match stream.into_std() {
                                Ok(std_stream) => {
                                    let mut st = state.lock().await;
                                    if let Err(e) = st.handoff_socket(&std_stream, peer).await {
                                        eprintln!("[dropbear-supervisor] failed to hand off {}: {}", peer, e);
                                    }
                                    // std_stream dropped here AFTER worker accepted & duplicated it.
                                }
                                Err(e) => {
                                    eprintln!("[dropbear-supervisor] stream.into_std failed: {}", e);
                                }
                            }
                        }
                        Err(e) => {
                            eprintln!("[dropbear-supervisor] accept error: {}", e);
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        };

        // Graceful shutdown: stop control pipe & notify active worker
        ctrl_stop.notify_waiters();
        ctrl_task.abort();
        let mut st = state.lock().await;
        if let Some(mut active) = st.active.take() {
            let _ = write_json_line(&mut active.wr, &json!({ "type": "shutdown" })).await;
            drop(active.rd);
            drop(active.wr);
            let _ = tokio::time::timeout(Duration::from_secs(5), active.child.wait()).await;
            let _ = std::fs::remove_file(&active.staged_exe);
        }
        result
    }

    fn send_control_command_sync(service_name: &str, req: Value) -> Result<Value, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("failed to build runtime: {}", e))?;
        rt.block_on(async move {
            let pipe_name = control_pipe_name(service_name);
            let client = ClientOptions::new().open(&pipe_name).map_err(|e| {
                format!(
                    "cannot connect to DropbearWin supervisor control pipe '{}' (is the service running in supervisor mode?): {}",
                    pipe_name, e
                )
            })?;
            let (rd_h, mut wr_h) = tokio::io::split(client);
            let mut rd = BufReader::new(rd_h);
            write_json_line(&mut wr_h, &req).await?;
            let resp = read_json_line(&mut rd, Duration::from_secs(30))
                .await?
                .ok_or_else(|| "supervisor closed control pipe without response".to_string())?;
            Ok(resp)
        })
    }

    pub fn cli_hot_upgrade(
        service_name: &str,
        exe_path: &str,
        sync_installed: bool,
    ) -> Result<String, String> {
        let abs = std::path::absolute(exe_path).map_err(|e| format!("{}: {}", exe_path, e))?;
        // Strip Windows verbatim prefix \? if canonicalize added it, for cleaner display/passing.
        let clean_str = abs.to_string_lossy().to_string();
        let clean_path = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
        validate_pe_binary(Path::new(clean_path))?;

        let mut resp = send_control_command_sync(
            service_name,
            json!({
                "cmd": "hot_upgrade",
                "exe": clean_path,
                "sync_installed": sync_installed,
            }),
        )?;
        if sync_installed
            && resp["ok"] == true
            && (resp.get("install_maintenance").is_none() || resp["synced_installed"] != true)
        {
            let inst_dir = crate::service::default_install_dir();
            let inst_exe = inst_dir.join("dropbear-win-x64.exe");
            if managed_install(&inst_dir) && inst_exe.exists() {
                match sync_installed_executable(Path::new(clean_path), &inst_exe) {
                    Ok(did_sync) => {
                        if let Some(m) = resp.as_object_mut() {
                            m.remove("sync_warning");
                        }
                        if did_sync || resp["synced_installed"] == true {
                            resp["synced_installed"] = Value::Bool(true);
                        }
                        if resp["new_version"] == agent::SERVER_VERSION {
                            resp["install_maintenance"] = install_maintenance(&inst_exe);
                        } else {
                            resp["install_maintenance"] = json!({
                                "ok": true,
                                "status": "delegated_to_worker",
                            });
                        }
                    }
                    Err(e) => {
                        resp["sync_warning"] = Value::String(e);
                    }
                }
            } else if resp.get("install_maintenance").is_none() {
                resp["install_maintenance"] = json!({
                    "status": "delegated_to_worker",
                    "details": "Legacy Supervisor cannot report the worker's maintenance outcome. Check service.log for the new worker PID.",
                });
            }
        }
        let pretty = serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.to_string());
        if resp["ok"] != true {
            let err = resp["error"].as_str().unwrap_or("hot_upgrade failed");
            Err(format!("{}\n{}", err, pretty))
        } else if resp.get("sync_warning").is_some() || resp["install_maintenance"]["ok"] == false {
            Err(format!("Worker switched, but install synchronization or maintenance failed\n{}", pretty))
        } else {
            Ok(pretty)
        }
    }

    pub fn cli_hot_reload(service_name: &str) -> Result<String, String> {
        let resp = send_control_command_sync(service_name, json!({ "cmd": "hot_reload" }))?;
        let pretty = serde_json::to_string_pretty(&resp)
            .unwrap_or_else(|_| resp.to_string());
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(pretty)
        } else {
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("hot_reload failed");
            Err(format!("{}\n{}", err, pretty))
        }
    }

    pub fn cli_hot_status(service_name: &str) -> Result<String, String> {
        let resp = send_control_command_sync(service_name, json!({ "cmd": "hot_status" }))?;
        let pretty = serde_json::to_string_pretty(&resp)
            .unwrap_or_else(|_| resp.to_string());
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(pretty)
        } else {
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("hot_status failed");
            Err(format!("{}\n{}", err, pretty))
        }
    }
}

pub(crate) fn base_installed_name(name: &str) -> String {
    if let Some((stem, _)) = name.split_once(".exe.prev.") {
        format!("{}.exe", stem)
    } else if let Some(stem) = name.strip_suffix(".exe.prev") {
        format!("{}.exe", stem)
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_base_installed_name_strips_both_prev_forms() {
        assert_eq!(super::base_installed_name("dropbear-win-x64.exe"), "dropbear-win-x64.exe");
        assert_eq!(super::base_installed_name("dropbear-win-x64.exe.prev"), "dropbear-win-x64.exe");
        assert_eq!(super::base_installed_name("dropbear-win-x64.exe.prev.1234.abcd"), "dropbear-win-x64.exe");
    }
    use super::*;

    #[tokio::test]
    async fn legacy_supervisor_must_publish_the_worker_image_before_maintenance() {
        let dir = std::env::temp_dir().join(format!("db-legacy-install-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let installed = dir.join("dropbear-win-x64.exe");
        let previous = dir.join("dropbear-win-x64.exe.prev");
        let worker = dir.join("worker.exe");
        std::fs::write(&installed, b"old").unwrap();
        std::fs::write(&worker, b"new").unwrap();

        let timeout = std::time::Duration::ZERO;
        assert!(!wait_for_installed_worker(&installed, &worker, timeout).await.unwrap());
        std::fs::rename(&installed, &previous).unwrap();
        assert!(!wait_for_installed_worker(&installed, &worker, timeout).await.unwrap());
        std::fs::copy(&worker, &installed).unwrap();
        assert!(wait_for_installed_worker(&installed, &worker, timeout).await.unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn test_pipe_name_sanitization() {
        assert_eq!(
            control_pipe_name("DropbearWin"),
            r"\\.\pipe\DropbearWin-Control-DropbearWin"
        );
        assert_eq!(
            control_pipe_name("Dropbear Win/Test:1"),
            r"\\.\pipe\DropbearWin-Control-Dropbear_Win_Test_1"
        );
        assert_eq!(
            control_pipe_name(""),
            r"\\.\pipe\DropbearWin-Control-DropbearWin"
        );
        assert_eq!(
            worker_pipe_name(4242, 3, 7),
            r"\\.\pipe\DropbearWin-Worker-4242-g3-7"
        );
    }

    #[test]
    fn test_staged_worker_filename_matching() {
        let fname = staged_worker_filename(12, 999);
        assert_eq!(fname, "dropbear-worker-g12-p999.exe");
        assert!(is_staged_worker_filename(&fname));
        assert!(is_staged_worker_filename("DROPBEAR-WORKER-G1-P42.EXE"));
        assert!(!is_staged_worker_filename("dropbear-win-x64.exe"));
        assert!(!is_staged_worker_filename("dropbear-worker-g1.tmp"));
    }

    #[test]
    fn test_validate_pe_binary_rejects_invalid_and_accepts_mz() {
        let tmp = std::env::temp_dir().join(format!(
            "dropbear-hot-test-{}.bin",
            std::process::id()
        ));
        // Too small
        std::fs::write(&tmp, b"MZ123").unwrap();
        assert!(validate_pe_binary(&tmp).is_err());

        // Wrong magic
        std::fs::write(&tmp, vec![0x7f; 128]).unwrap();
        assert!(validate_pe_binary(&tmp).is_err());

        // Valid MZ header + >= 64 bytes
        let mut pe = vec![0u8; 128];
        pe[0] = b'M';
        pe[1] = b'Z';
        std::fs::write(&tmp, &pe).unwrap();
        assert!(validate_pe_binary(&tmp).is_ok());

        let _ = std::fs::remove_file(&tmp);
    }
}
