use super::{OutputSink, resolve_path, write_atomic_preserve_existing};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rquickjs::{Ctx, Exception, Function, Result, TypedArray, Value, qjs};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, atomic::{AtomicU32, Ordering}},
    time::{Duration, Instant, UNIX_EPOCH},
};

#[derive(Default)]
pub(crate) struct ProcEnvironment {
    pub set: HashMap<String, String>,
    pub unset: HashSet<String>,
}

pub(super) struct HostState {
    pub cwd: Arc<Mutex<PathBuf>>,
    pub env: Arc<Mutex<HashMap<String, String>>>,
    pub env_changes: Arc<Mutex<ProcEnvironment>>,
    fds: Arc<Mutex<HashMap<u32, File>>>,
    scripts: Arc<Mutex<Vec<String>>>,
    fetch: FetchQueue,
    pipes: Pipes,
    stdin_is_terminal: bool,
}

pub(crate) fn env_key_eq(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

impl HostState {
    pub fn new(cwd: PathBuf, extra: &HashMap<String, String>, stdin_is_terminal: bool) -> Self {
        let mut env: HashMap<_, _> = std::env::vars().collect();
        for (k, v) in extra {
            env.retain(|key, _| !env_key_eq(k, key));
            env.insert(k.clone(), v.clone());
        }
        Self {
            cwd: Arc::new(Mutex::new(cwd)),
            env: Arc::new(Mutex::new(env)),
            env_changes: Arc::new(Mutex::new(ProcEnvironment { set: extra.clone(), unset: HashSet::new() })),
            fds: Arc::default(),
            scripts: Arc::default(),
            fetch: Arc::default(),
            pipes: Arc::default(),
            stdin_is_terminal,
        }
    }

    pub fn script(&self, name: String) -> ScriptGuard<'_> {
        self.scripts.lock().unwrap().push(name);
        ScriptGuard(&self.scripts)
    }
}

pub(super) struct ScriptGuard<'a>(&'a Mutex<Vec<String>>);
impl Drop for ScriptGuard<'_> {
    fn drop(&mut self) { self.0.lock().unwrap().pop(); }
}

fn js<T>(cx: &Ctx<'_>, result: io::Result<T>) -> Result<T> {
    result.map_err(|e| {
        fn errno(e: &io::Error) -> i32 {
            #[cfg(unix)]
            if let Some(n) = e.raw_os_error() { return n; }
            #[cfg(windows)]
            if e.raw_os_error() == Some(6) { return 9; }
            match e.kind() {
                io::ErrorKind::NotFound => 2,
                io::ErrorKind::PermissionDenied => 13,
                io::ErrorKind::AlreadyExists => 17,
                io::ErrorKind::NotADirectory => 20,
                io::ErrorKind::IsADirectory => 21,
                io::ErrorKind::InvalidInput => 22,
                io::ErrorKind::StorageFull => 28,
                io::ErrorKind::BrokenPipe => 32,
                _ => 5,
            }
        }
        let make = || -> Result<Exception<'_>> {
            let message = if errno(&e) == 9 { "bad file descriptor".into() } else { e.to_string() };
            let exc = Exception::from_message(cx.clone(), &message)?;
            exc.as_object().set("errno", errno(&e))?;
            Ok(exc)
        };
        match make() { Ok(e) => e.throw(), Err(e) => e }
    })
}
fn invalid(message: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidInput, message) }

fn metadata(m: Metadata) -> Json {
    fn ms(time: io::Result<std::time::SystemTime>) -> Option<f64> {
        let t = time.ok()?;
        Some(match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs_f64() * 1000.0,
            Err(d) => -d.duration().as_secs_f64() * 1000.0,
        })
    }
    #[cfg(unix)]
    let (mode, ctime) = {
        use std::os::unix::fs::MetadataExt;
        (m.mode(), Some(m.ctime() as f64 * 1000.0 + m.ctime_nsec() as f64 / 1e6))
    };
    #[cfg(windows)]
    let (mode, ctime) = {
        let kind = if m.is_symlink() { 0o120000 } else if m.is_dir() { 0o040000 } else { 0o100000 };
        let perms = if m.permissions().readonly() { 0o444 } else { 0o666 };
        (kind | perms | if m.is_dir() { 0o111 } else { 0 }, ms(m.created()))
    };
    json!({
        "is_file": m.is_file(), "is_dir": m.is_dir(), "is_symlink": m.is_symlink(),
        "size": m.len(), "readonly": m.permissions().readonly(), "mode": mode,
        "mtimeMs": ms(m.modified()), "atimeMs": ms(m.accessed()), "ctimeMs": ctime,
    })
}

pub(super) fn canonical(path: &std::path::Path) -> io::Result<PathBuf> {
    let path = fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{unc}")));
        }
        if let Some(drive) = s.strip_prefix(r"\\?\").filter(|s| s.as_bytes().get(1) == Some(&b':')) {
            return Ok(PathBuf::from(drive));
        }
    }
    Ok(path)
}

fn seek_from(offset: i64, whence: u8) -> io::Result<SeekFrom> {
    match whence {
        0 => Ok(SeekFrom::Start(u64::try_from(offset).map_err(|_| invalid("negative file position"))?)),
        1 => Ok(SeekFrom::Current(offset)),
        2 => Ok(SeekFrom::End(offset)),
        _ => Err(invalid("invalid seek origin")),
    }
}
fn bad_fd() -> io::Error { io::Error::from_raw_os_error(if cfg!(windows) { 6 } else { 9 }) }

type FetchQueue = Arc<(Mutex<VecDeque<String>>, Condvar)>;

type Fds = Arc<Mutex<HashMap<u32, File>>>;
fn with_file<T>(fds: &Fds, fd: u32, op: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
    let mut table = fds.lock().unwrap();
    let file = table.get_mut(&fd).ok_or_else(bad_fd)?;
    op(file)
}
fn at<T>(file: &mut File, position: Option<u64>, op: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
    let Some(pos) = position else { return op(file); };
    let saved = file.stream_position()?;
    file.seek(SeekFrom::Start(pos))?;
    let result = op(file);
    let restored = file.seek(SeekFrom::Start(saved));
    result.and_then(|v| restored.map(|_| v))
}

fn kill(pid: u32, signal: i32) -> io::Result<()> {
    if pid == 0 || pid > i32::MAX as u32 { return Err(invalid("invalid process ID")); }
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess}};
        let access = if signal == 0 { PROCESS_QUERY_LIMITED_INFORMATION } else { PROCESS_TERMINATE };
        unsafe {
            let handle = OpenProcess(access, 0, pid);
            if handle.is_null() { return Err(io::Error::last_os_error()); }
            let result = if signal == 0 || TerminateProcess(handle, signal as u32) != 0 {
                Ok(())
            } else { Err(io::Error::last_os_error()) };
            CloseHandle(handle);
            result
        }
    }
    #[cfg(unix)]
    {
        unsafe extern "C" { #[link_name = "kill"] fn sys_kill(pid: i32, sig: i32) -> i32; }
        if unsafe { sys_kill(pid as i32, signal) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

fn tty_size(fd: u32) -> Option<[u16; 2]> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle,
            STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        let selector = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].get(fd as usize)?;
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(*selector), &mut info) } == 0 {
            return None;
        }
        let r = info.srWindow;
        Some([(r.Right - r.Left + 1) as u16, (r.Bottom - r.Top + 1) as u16])
    }
    #[cfg(target_os = "linux")]
    {
        unsafe extern "C" { fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32; }
        let mut ws = [0u16; 4];
        (fd < 3 && unsafe { ioctl(fd as i32, 0x5413, ws.as_mut_ptr()) } == 0).then(|| [ws[1], ws[0]])
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    { let _ = fd; None }
}

const PIPE_START: u32 = 0x4000_0000;
type Pipes = Arc<Mutex<HashMap<u32, LivePipe>>>;

enum PipeEnd {
    Read(std::process::ChildStdout),
    Write(std::process::ChildStdin),
}
impl PipeEnd {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self { Self::Read(r) => r.read(buf), Self::Write(_) => Err(bad_fd()) }
    }
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self { Self::Write(w) => w.write(buf), Self::Read(_) => Err(bad_fd()) }
    }
}
struct LivePipe {
    child: std::process::Child,
    end: Option<PipeEnd>,
    forwarding: Vec<std::thread::JoinHandle<io::Result<()>>>,
}
impl LivePipe {
    fn close(mut self) -> io::Result<i32> {
        self.end.take();
        let result = self.child.wait()?;
        for pump in self.forwarding.drain(..) {
            pump.join().expect("output sink panicked")?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            Ok(result.code().unwrap_or_else(|| 128 + result.signal().unwrap_or_default()))
        }
        #[cfg(windows)]
        Ok(result.code().expect("Windows processes have an exit code"))
    }
}
impl Drop for LivePipe {
    fn drop(&mut self) {
        self.end.take();
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn with_pipe<T>(pipes: &Pipes, fd: u32, position: Option<u64>, f: impl FnOnce(&mut PipeEnd) -> io::Result<T>) -> io::Result<T> {
    if position.is_some() { return Err(invalid("pipe is not seekable")); }
    let mut pipes = pipes.lock().unwrap();
    f(pipes.get_mut(&fd).and_then(|p| p.end.as_mut()).ok_or_else(bad_fd)?)
}

fn spawn_pipe(cmd: &str, writing: bool, cwd: &std::path::Path, vars: &HashMap<String, String>, outputs: &[OutputSink; 2]) -> io::Result<LivePipe> {
    use std::process::{Command, Stdio};
    struct Sink(OutputSink);
    impl Write for Sink {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> { (self.0)(data); Ok(data.len()) }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    fn forward(mut from: impl Read + Send + 'static, to: OutputSink) -> std::thread::JoinHandle<io::Result<()>> {
        std::thread::spawn(move || io::copy(&mut from, &mut Sink(to)).map(drop))
    }
    #[cfg(windows)]
    let mut child = {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        let comspec = vars.iter().find(|(k, _)| k.eq_ignore_ascii_case("ComSpec")).map(|(_, v)| v.as_str()).unwrap_or("cmd.exe");
        let mut child = Command::new(comspec);
        child.args(["/D", "/S", "/C"]).raw_arg(format!("\"{cmd}\"")).creation_flags(CREATE_NO_WINDOW);
        child
    };
    #[cfg(unix)]
    let mut child = {
        let mut child = Command::new("/bin/sh");
        child.args(["-c", cmd]);
        child
    };
    let mut child = child.current_dir(cwd).env_clear().envs(vars)
        .stdin(if writing { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut forwarding = vec![forward(child.stderr.take().unwrap(), outputs[1].clone())];
    let out = child.stdout.take().unwrap();
    let end = if writing {
        forwarding.push(forward(out, outputs[0].clone()));
        PipeEnd::Write(child.stdin.take().unwrap())
    } else { PipeEnd::Read(out) };
    Ok(LivePipe { child, end: Some(end), forwarding })
}

pub(super) fn register<'js>(cx: &Ctx<'js>, state: &HostState, outputs: [OutputSink; 2]) -> Result<()> {
    let g = cx.globals();
    macro_rules! bind { ($n:literal, $f:expr) => { g.set($n, Function::new(cx.clone(), $f)?)? }; }
    macro_rules! cwd { () => { state.cwd.clone() }; }
    let mono = Instant::now();
    bind!("__host_monotonic_ms", move || mono.elapsed().as_secs_f64() * 1000.0);
    bind!("__host_sleep", |ms: f64| {
        if ms.is_finite() && ms > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(ms.min(2_147_483_647.0) / 1000.0));
        }
    });
    bind!("__host_gc", |c: Ctx<'js>| c.run_gc());
    if state.stdin_is_terminal {
        bind!("__host_stdin_read", |c: Ctx<'js>, a: TypedArray<'js, u8>| {
            let mut raw = a.as_raw().ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
            let n = std::io::stdin().lock().read(unsafe { raw.as_mut() });
            js(&c, n)
        });
    }
    bind!("__host_tty_size", |fd: u32| serde_json::to_string(&tty_size(fd)).unwrap());

    let ids = AtomicU32::new(0);
    let fetch = state.fetch.clone();
    bind!("__host_fetch_start", move |c: Ctx<'js>, request: String| {
        let id = ids.fetch_add(1, Ordering::Relaxed);
        let queue = fetch.clone();
        js(&c, std::thread::Builder::new().name("qjs-fetch".into()).spawn(move || {
            let result = match crate::qjs_net::http_request_json(&request) {
                Ok(response) => json!([id, response, null]),
                Err(error) => json!([id, null, error]),
            };
            queue.0.lock().unwrap().push_back(result.to_string());
            queue.1.notify_one();
        }))?;
        Ok::<_, rquickjs::Error>(id)
    });
    let fetch = state.fetch.clone();
    bind!("__host_fetch_poll", move || fetch.0.lock().unwrap().pop_front());
    let fetch = state.fetch.clone();
    bind!("__host_wait", move |ms: i32| {
        let ready = fetch.0.lock().unwrap();
        if ms < 0 {
            drop(fetch.1.wait_while(ready, |queue| queue.is_empty()).unwrap());
        } else {
            drop(fetch.1.wait_timeout_while(ready, Duration::from_millis(ms as u64), |queue| queue.is_empty()).unwrap());
        }
    });

    let scripts = state.scripts.clone();
    bind!("__host_script", move || scripts.lock().unwrap().last().cloned());

    let vars = state.env.clone();
    bind!("__host_env_get", move |k: String| {
        vars.lock().unwrap().iter().find(|(key, _)| env_key_eq(key, &k))
            .map_or_else(String::new, |(_, v)| format!("1{v}"))
    });
    let vars = state.env.clone();
    bind!("__host_env_all", move || serde_json::to_string(&*vars.lock().unwrap()).unwrap());
    let vars = state.env.clone();
    let changes = state.env_changes.clone();
    bind!("__host_env_set", move |c: Ctx<'js>, k: String, v: Option<String>| {
        if k.is_empty() || k.contains(['=', '\0']) || v.as_ref().is_some_and(|v| v.contains('\0')) {
            return Err(Exception::throw_message(&c, "invalid environment entry"));
        }
        let mut vars = vars.lock().unwrap();
        let mut changes = changes.lock().unwrap();
        vars.retain(|key, _| !env_key_eq(key, &k));
        changes.set.retain(|key, _| !env_key_eq(key, &k));
        changes.unset.retain(|key| !env_key_eq(key, &k));
        if let Some(v) = v {
            vars.insert(k.clone(), v.clone());
            changes.set.insert(k, v);
        } else { changes.unset.insert(k); }
        Ok(())
    });
    let cwd = cwd!();
    bind!("__host_chdir", move |c: Ctx<'js>, p: String| {
        let mut cwd = cwd.lock().unwrap();
        let next = js(&c, canonical(&resolve_path(&cwd, &p)))?;
        if !js(&c, fs::metadata(&next))?.is_dir() {
            return Err(Exception::throw_message(&c, "not a directory"));
        }
        *cwd = next;
        Ok(())
    });

    let cwd = cwd!();
    bind!("__host_fs_read_bytes", move |c: Ctx<'js>, p: String| {
        let bytes = js(&c, fs::read(resolve_path(&cwd.lock().unwrap(), &p)))?;
        TypedArray::<u8>::new(c, bytes)
    });
    let cwd = cwd!();
    bind!("__host_fs_write_bytes", move |c: Ctx<'js>, p: String, a: TypedArray<'js, u8>, atomic: bool| {
        let path = resolve_path(&cwd.lock().unwrap(), &p);
        // No calls into JS until the host write has consumed this borrowed view.
        let data = unsafe { a.as_bytes() }.ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
        let result = if atomic { write_atomic_preserve_existing(&path, data) } else { fs::write(&path, data) };
        js(&c, result)
    });

    let pipes = state.pipes.clone();
    let cwd = cwd!();
    let vars = state.env.clone();
    bind!("__host_popen", move |c: Ctx<'js>, command: String, writing: bool| {
        let cwd = cwd.lock().unwrap().clone();
        let vars = vars.lock().unwrap().clone();
        let pipe = js(&c, spawn_pipe(&command, writing, &cwd, &vars, &outputs))?;
        let mut pipes = pipes.lock().unwrap();
        let fd = (PIPE_START..).find(|fd| !pipes.contains_key(fd)).unwrap();
        pipes.insert(fd, pipe);
        Ok::<_, rquickjs::Error>(fd)
    });

    let cwd = cwd!();
    let fds = state.fds.clone();
    bind!("__host_fd_open", move |c: Ctx<'js>, p: String, flags: u32, mode: u32| {
        let access = flags & 3;
        if access == 3 || flags & !0x6c3 != 0 { return Err(Exception::throw_message(&c, "invalid open flags")); }
        let mut opts = OpenOptions::new();
        opts.read(access != 1).write(access != 0).append(flags & 1024 != 0)
            .create(flags & 64 != 0).truncate(flags & 512 != 0).create_new(flags & 128 != 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        #[cfg(windows)]
        let _ = mode;
        let f = js(&c, opts.open(resolve_path(&cwd.lock().unwrap(), &p)))?;
        let mut table = fds.lock().unwrap();
        let fd = (3..).find(|fd| !table.contains_key(fd)).unwrap();
        table.insert(fd, f);
        Ok(fd)
    });

    let fds = state.fds.clone();
    let pipes = state.pipes.clone();
    bind!("__host_fd_read", move |c: Ctx<'js>, fd: u32, a: TypedArray<'js, u8>, position: Option<u64>| {
        let mut raw = a.as_raw().ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
        // Exclusive until read returns. Nothing here re-enters QuickJS.
        let buf = unsafe { raw.as_mut() };
        let result = if fd >= PIPE_START { with_pipe(&pipes, fd, position, |pipe| pipe.read(buf)) }
            else { with_file(&fds, fd, |f| at(f, position, |f| f.read(buf))) };
        js(&c, result)
    });
    let fds = state.fds.clone();
    let pipes = state.pipes.clone();
    bind!("__host_fd_write", move |c: Ctx<'js>, fd: u32, a: TypedArray<'js, u8>, position: Option<u64>| {
        let data = unsafe { a.as_bytes() }.ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
        let result = if fd >= PIPE_START { with_pipe(&pipes, fd, position, |pipe| pipe.write(data)) }
            else { with_file(&fds, fd, |f| at(f, position, |f| f.write(data))) };
        js(&c, result)
    });
    let fds = state.fds.clone();
    bind!("__host_fd_seek", move |c: Ctx<'js>, fd: u32, off: i64, whence: u8| {
        js(&c, with_file(&fds, fd, |f| f.seek(seek_from(off, whence)?)))
    });
    let fds = state.fds.clone();
    bind!("__host_fd_seek_big", move |c: Ctx<'js>, fd: u32, off: String, whence: u8| {
        let pos = off.parse().map_err(|_| invalid("invalid file position")).and_then(|off| seek_from(off, whence));
        js(&c, pos.and_then(|pos| with_file(&fds, fd, |f| f.seek(pos)))).map(|pos| pos.to_string())
    });
    let fds = state.fds.clone();
    bind!("__host_fd_stat", move |c: Ctx<'js>, fd: u32| {
        js(&c, with_file(&fds, fd, |f| f.metadata())).map(|m| metadata(m).to_string())
    });
    let fds = state.fds.clone();
    bind!("__host_fd_sync", move |c: Ctx<'js>, fd: u32| js(&c, with_file(&fds, fd, |f| f.sync_all())));
    let fds = state.fds.clone();
    let pipes = state.pipes.clone();
    bind!("__host_fd_close", move |c: Ctx<'js>, fd: u32| {
        if fd >= PIPE_START {
            let pipe = js(&c, pipes.lock().unwrap().remove(&fd).ok_or_else(bad_fd))?;
            return js(&c, pipe.close());
        }
        js(&c, fds.lock().unwrap().remove(&fd).map(|_| 0).ok_or_else(bad_fd))
    });
    let cwd = cwd!();
    bind!("__host_fs_ls", move |c: Ctx<'js>, p: String| {
        let entries = js(&c, fs::read_dir(resolve_path(&cwd.lock().unwrap(), &p)))?;
        let names = js(&c, entries.map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned())).collect::<io::Result<Vec<_>>>())?;
        Ok::<_, rquickjs::Error>(serde_json::to_string(&names).unwrap())
    });
    let cwd = cwd!();
    bind!("__host_fs_rename", move |c: Ctx<'js>, a: String, b: String| {
        let cwd = cwd.lock().unwrap();
        js(&c, super::rename_replace(&resolve_path(&cwd, &a), &resolve_path(&cwd, &b)))
    });

    let cwd = cwd!();
    bind!("__host_fs_stat", move |c: Ctx<'js>, p: String, follow: bool| {
        let p = resolve_path(&cwd.lock().unwrap(), &p);
        js(&c, if follow { fs::metadata(p) } else { fs::symlink_metadata(p) }).map(|m| metadata(m).to_string())
    });
    let cwd = cwd!();
    bind!("__host_fs_realpath", move |c: Ctx<'js>, p: String| {
        js(&c, canonical(&resolve_path(&cwd.lock().unwrap(), &p))).map(|p| p.to_string_lossy().into_owned())
    });
    let cwd = cwd!();
    bind!("__host_fs_readlink", move |c: Ctx<'js>, p: String| {
        js(&c, fs::read_link(resolve_path(&cwd.lock().unwrap(), &p))).map(|p| p.to_string_lossy().into_owned())
    });
    let cwd = cwd!();
    bind!("__host_fs_symlink", move |c: Ctx<'js>, target: String, p: String, directory: Option<bool>| {
        let path = resolve_path(&cwd.lock().unwrap(), &p);
        #[cfg(windows)]
        let result = if directory.unwrap_or_else(|| path.parent().unwrap().join(&target).is_dir()) {
            std::os::windows::fs::symlink_dir(target, path)
        } else { std::os::windows::fs::symlink_file(target, path) };
        #[cfg(unix)]
        let result = { let _ = directory; std::os::unix::fs::symlink(target, path) };
        js(&c, result)
    });
    let cwd = cwd!();
    bind!("__host_fs_chmod", move |c: Ctx<'js>, p: String, mode: u32, boolean: bool| {
        let path = resolve_path(&cwd.lock().unwrap(), &p);
        let mut perms = js(&c, fs::metadata(&path))?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(if boolean {
                if mode != 0 { perms.mode() & !0o222 } else { perms.mode() | 0o200 }
            } else { mode });
        }
        #[cfg(windows)]
        perms.set_readonly(if boolean { mode != 0 } else { mode & 0o222 == 0 });
        js(&c, fs::set_permissions(path, perms))
    });
    let cwd = cwd!();
    bind!("__host_os_remove", move |c: Ctx<'js>, p: String| {
        let path = resolve_path(&cwd.lock().unwrap(), &p);
        let m = js(&c, fs::symlink_metadata(&path))?;
        #[cfg(windows)]
        let directory = {
            use std::os::windows::fs::FileTypeExt;
            m.is_dir() || m.file_type().is_symlink_dir()
        };
        #[cfg(unix)]
        let directory = m.is_dir();
        js(&c, if directory { fs::remove_dir(&path) } else { fs::remove_file(&path) })
    });
    let cwd = cwd!();
    bind!("__host_os_mkdir", move |c: Ctx<'js>, p: String, mode: u32| {
        let path = resolve_path(&cwd.lock().unwrap(), &p);
        #[cfg(unix)]
        let result = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(mode).create(path)
        };
        #[cfg(windows)]
        let result = { let _ = mode; fs::create_dir(path) };
        js(&c, result)
    });
    bind!("__host_pid", std::process::id);
    bind!("__host_kill", |c: Ctx<'js>, pid: u32, signal: i32| js(&c, kill(pid, signal)));

    bind!("__host_encode", |c: Ctx<'js>, s: String| TypedArray::<u8>::new(c, s.into_bytes()));
    bind!("__host_decode", |c: Ctx<'js>, a: TypedArray<'js, u8>, fatal: bool| {
        let bytes = unsafe { a.as_bytes() }.ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
        if fatal {
            let result = std::str::from_utf8(bytes).map(str::to_owned);
            result.map_err(|e| Exception::throw_message(&c, &e.to_string()))
        } else { Ok(String::from_utf8_lossy(bytes).into_owned()) }
    });
    bind!("__host_random", |c: Ctx<'js>, a: TypedArray<'js, u8>| {
        let mut raw = a.as_raw().ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
        let result = rand::rngs::OsRng.try_fill_bytes(unsafe { raw.as_mut() });
        result.map_err(|e| Exception::throw_message(&c, &e.to_string()))
    });
    bind!("__host_digest", |c: Ctx<'js>, a: TypedArray<'js, u8>, key: Option<TypedArray<'js, u8>>| {
        let key = key.as_ref().map(|k| k.as_raw().ok_or_else(|| Exception::throw_message(&c, "detached buffer"))).transpose()?;
        let data = a.as_raw().ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
        // Both views are stable until the next JS call.
        let dig = if let Some(key) = key {
            let mut h = Hmac::<Sha256>::new_from_slice(unsafe { key.as_ref() }).expect("HMAC accepts keys of any length");
            h.update(unsafe { data.as_ref() });
            h.finalize().into_bytes()
        } else { Sha256::digest(unsafe { data.as_ref() }) };
        TypedArray::<u8>::new_copy(c, dig)
    });

    bind!("__host_bjson_write", |c: Ctx<'js>, v: Value<'js>| {
        let mut len = 0;
        // QuickJS owns the serialization allocation. No bytecode flag is enabled.
        let p = unsafe { qjs::JS_WriteObject(c.as_raw().as_ptr(), &mut len, v.as_raw(), qjs::JS_WRITE_OBJ_REFERENCE as i32) };
        if p.is_null() { return Err(rquickjs::Error::Exception); }
        let bytes = unsafe { std::slice::from_raw_parts(p, len as usize).to_vec() };
        unsafe { qjs::js_free(c.as_raw().as_ptr(), p.cast()); }
        TypedArray::<u8>::new(c, bytes)
    });
    bind!("__host_bjson_read", |c: Ctx<'js>, a: TypedArray<'js, u8>| {
        let bytes = unsafe { a.as_bytes() }.ok_or_else(|| Exception::throw_message(&c, "detached buffer"))?;
        // Parsing data without JS_READ_OBJ_BYTECODE cannot execute script code.
        let raw = unsafe { qjs::JS_ReadObject(c.as_raw().as_ptr(), bytes.as_ptr(), bytes.len() as _, qjs::JS_READ_OBJ_REFERENCE as i32) };
        if unsafe { qjs::JS_IsException(raw) } { return Err(rquickjs::Error::Exception); }
        Ok(unsafe { Value::from_raw(c, raw) })
    });
    Ok(())
}
