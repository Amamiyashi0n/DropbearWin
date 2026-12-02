#[cfg(windows)]
use crate::account::{self, AccountStore};
#[cfg(windows)]
use crate::server;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

pub const DEFAULT_SERVICE_NAME: &str = "DropbearWin";
#[allow(dead_code)]
pub const SERVICE_DISPLAY_NAME: &str = "Dropbear for Windows";
#[allow(dead_code)]
pub const INSTALLED_MARKER_FILE: &str = "dropbear-win.installed";
#[allow(dead_code)]
pub const UNINSTALL_SCRIPT_FILE: &str = "uninstall-dropbear-service.cmd";

#[derive(Clone, Debug)]
pub struct InstallOptions {
    pub service_name: String,
    pub port: u16,
    pub bind_addr: String,
    pub data_dir: Option<PathBuf>,
}

pub fn build_service_binary_path(exe: &Path, opts: &InstallOptions) -> String {
    let mut parts = vec![
        format!("\"{}\"", exe.display()),
        "\"--service\"".to_string(),
        format!("\"{}\"", opts.service_name),
    ];
    if opts.port != 22 {
        parts.push("\"--port\"".to_string());
        parts.push(format!("\"{}\"", opts.port));
    }
    if opts.bind_addr != "0.0.0.0" && !opts.bind_addr.is_empty() {
        parts.push("\"--bind\"".to_string());
        parts.push(format!("\"{}\"", opts.bind_addr));
    }
    if let Some(ref d) = opts.data_dir {
        parts.push("\"--data-dir\"".to_string());
        parts.push(format!("\"{}\"", d.display()));
    }
    parts.join(" ")
}

pub fn build_uninstall_cmd(exe_file_name: &str, service_name: &str) -> String {
    let svc_arg = if service_name == DEFAULT_SERVICE_NAME {
        String::new()
    } else {
        format!(" --service-name \"{}\"", service_name)
    };
    format!(
        "@echo off\r\nsetlocal\r\n\"%~dp0{}\" --uninstall{} %*\r\nendlocal\r\n",
        exe_file_name, svc_arg
    )
}

pub fn parse_yes_no(line: &str) -> bool {
    let trimmed = line.trim();
    matches!(trimmed.chars().next(), Some('y' | 'Y'))
}

#[allow(dead_code)]
pub fn default_install_dir() -> PathBuf {
    if let Ok(pf) = std::env::var("ProgramFiles") {
        if !pf.trim().is_empty() {
            return Path::new(&pf).join("DropbearWin");
        }
    }
    if let Ok(sd) = std::env::var("SystemDrive") {
        if !sd.trim().is_empty() {
            return Path::new(&sd).join("Program Files").join("DropbearWin");
        }
    }
    PathBuf::from(r"C:Program FilesDropbearWin")
}

/// Migrate known DropbearWin state files (account, hostkey, authorized_keys)
/// from `src_dir` into `dst_dir` when they differ, preserving any existing
/// files already present in `dst_dir`.
pub fn migrate_data_files(src_dir: &Path, dst_dir: &Path) -> Result<usize, String> {
    if paths_equivalent(src_dir, dst_dir) {
        return Ok(0);
    }
    fs::create_dir_all(dst_dir)
        .map_err(|e| format!("failed to create installed data dir {}: {}", dst_dir.display(), e))?;
    let mut copied = 0usize;
    for name in [
        "account.conf",
        "account",
        "hostkey_ed25519_openssh",
        "authorized_keys",
    ] {
        let src = src_dir.join(name);
        let dst = dst_dir.join(name);
        if src.is_file() && !dst.is_file() {
            fs::copy(&src, &dst).map_err(|e| {
                format!(
                    "failed to migrate {} -> {}: {}",
                    src.display(),
                    dst.display(),
                    e
                )
            })?;
            copied += 1;
        }
    }
    Ok(copied)
}

pub fn purge_known_data_files(dir: &Path) -> Result<usize, String> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let known = [
        "account.conf",
        "account",
        "account.tmp",
        "hostkey_ed25519_openssh",
        "hostkey_ed25519",
        "authorized_keys",
        "service.log",
        "dropbear.pid",
    ];
    let mut removed = 0usize;
    for name in known {
        let p = dir.join(name);
        if p.is_file() {
            fs::remove_file(&p)
                .map_err(|e| format!("failed to remove {}: {}", p.display(), e))?;
            removed += 1;
        }
    }
    let _ = fs::remove_dir(dir);
    Ok(removed)
}

fn paths_equivalent(a: &Path, b: &Path) -> bool {
    let ca = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    #[cfg(windows)]
    {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        ca == cb
    }
}

pub fn is_interactive_console() -> bool {
    #[cfg(windows)]
    {
        win_scm::is_interactive_console()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub fn prompt_register_autostart_if_interactive(
    opts: &InstallOptions,
    source_data_dir: &Path,
) -> Result<bool, String> {
    if !is_interactive_console() {
        return Ok(false);
    }
    if std::env::var("SSH_CONNECTION")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        if win_scm::service_registered_for_current_exe(&opts.service_name) {
            win_scm::ensure_uninstall_script_if_installed(&opts.service_name);
            return Ok(false);
        }
    }

    print!(
        "Register this server as the Windows service \"{}\"? [y/N] ",
        opts.service_name
    );
    let _ = io::stdout().flush();
    let mut line = String::new();
    let stdin = io::stdin();
    let n = stdin
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("failed to read confirmation: {}", e))?;
    if n == 0 || !parse_yes_no(&line) {
        return Ok(false);
    }

    install_service(opts, source_data_dir)?;
    Ok(true)
}

#[cfg(not(windows))]
pub fn run_service(
    _service_name: &str,
    _bind_addr: &str,
    _port: u16,
    _data_dir: Option<PathBuf>,
) -> Result<(), String> {
    Err("Windows SCM service mode is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn install_service(_opts: &InstallOptions, _source_data_dir: &Path) -> Result<(), String> {
    Err("Windows SCM service installation is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn uninstall_service(
    _service_name: &str,
    _purge_data: bool,
    _explicit_data_dir: Option<&Path>,
) -> Result<(), String> {
    Err("Windows SCM service removal is only supported on Windows".to_string())
}

#[cfg(windows)]
mod win_scm {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use tokio::sync::oneshot;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FreeLibrary, GetLastError, BOOL, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_EXISTS,
        HANDLE, INVALID_HANDLE_VALUE, NO_ERROR,
    };
    use windows_sys::Win32::Security::{
        AllocateAndInitializeSid, CheckTokenMembership, FreeSid, PSID, SECURITY_NT_AUTHORITY,
    };
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
    use windows_sys::Win32::System::Console::{GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE};
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::System::Services::{
        ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
        OpenSCManagerW, OpenServiceW, QueryServiceConfigW, QueryServiceStatus,
        RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
        StartServiceW, QUERY_SERVICE_CONFIGW, SC_HANDLE, SC_MANAGER_ALL_ACCESS,
        SC_MANAGER_CONNECT, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS,
        SERVICE_AUTO_START, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN,
        SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG,
        SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE,
        SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, WaitForSingleObject, INFINITE,
    };

    const SECURITY_BUILTIN_DOMAIN_RID: u32 = 32;
    const DOMAIN_ALIAS_RID_ADMINS: u32 = 544;
    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
    const SW_SHOWNORMAL: i32 = 1;

    #[repr(C)]
    struct ShellExecuteInfoW {
        cb_size: u32,
        f_mask: u32,
        hwnd: *mut core::ffi::c_void,
        lp_verb: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show: i32,
        h_inst_app: *mut core::ffi::c_void,
        lp_id_list: *mut core::ffi::c_void,
        lp_class: *const u16,
        hkey_class: *mut core::ffi::c_void,
        dw_hot_key: u32,
        h_icon_or_monitor: *mut core::ffi::c_void,
        h_process: HANDLE,
    }

    struct ServiceConfig {
        service_name: String,
        bind_addr: String,
        port: u16,
        data_dir: Option<PathBuf>,
    }

    static SVC_CFG: OnceLock<ServiceConfig> = OnceLock::new();
    static STATUS_HANDLE: Mutex<isize> = Mutex::new(0);
    static SHUTDOWN_TX: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    pub fn is_interactive_console() -> bool {
        unsafe {
            let h = GetStdHandle(STD_INPUT_HANDLE);
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut mode: u32 = 0;
            GetConsoleMode(h, &mut mode) != 0
        }
    }

    pub fn is_current_process_admin() -> bool {
        unsafe {
            let authority = SECURITY_NT_AUTHORITY;
            let mut admin_sid: PSID = std::ptr::null_mut();
            if AllocateAndInitializeSid(
                &authority,
                2,
                SECURITY_BUILTIN_DOMAIN_RID,
                DOMAIN_ALIAS_RID_ADMINS,
                0,
                0,
                0,
                0,
                0,
                0,
                &mut admin_sid,
            ) == 0
            {
                return false;
            }
            let mut is_member: BOOL = 0;
            let ok = CheckTokenMembership(std::ptr::null_mut(), admin_sid, &mut is_member);
            FreeSid(admin_sid);
            ok != 0 && is_member != 0
        }
    }

    fn quote_win_arg(arg: &str) -> String {
        if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '"')) {
            return arg.to_string();
        }
        let mut out = String::from("\"");
        let mut backslashes = 0usize;
        for c in arg.chars() {
            if c == '\\' {
                backslashes += 1;
            } else if c == '"' {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            } else {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
        out.push_str(&"\\".repeat(backslashes * 2));
        out.push('"');
        out
    }

    /// Dynamically invoke `shell32.dll!ShellExecuteExW("runas")` so DropbearWin gains
    /// zero static DLL dependency on `shell32.dll` (safe on minimal WinPE / Server Core).
    fn request_uac_elevation(relaunch_args: &[String]) -> Result<(), String> {
        type ShellExecuteExFn = unsafe extern "system" fn(*mut ShellExecuteInfoW) -> BOOL;
        let exe = std::env::current_exe()
            .map_err(|e| format!("failed to resolve current_exe: {}", e))?;
        let params: String = relaunch_args
            .iter()
            .map(|a| quote_win_arg(a))
            .collect::<Vec<_>>()
            .join(" ");

        let dll_w = to_wide("shell32.dll");
        let verb_w = to_wide("runas");
        let file_w = to_wide(&exe.to_string_lossy());
        let params_w = to_wide(&params);

        unsafe {
            let hmod = LoadLibraryW(dll_w.as_ptr());
            if hmod.is_null() {
                return Err(
                    "Administrator privileges are required (run in an elevated console)".to_string(),
                );
            }
            let proc = GetProcAddress(hmod, b"ShellExecuteExW\0".as_ptr());
            let Some(proc_ptr) = proc else {
                FreeLibrary(hmod);
                return Err(
                    "Administrator privileges are required (ShellExecuteExW unavailable)"
                        .to_string(),
                );
            };
            let shell_exec: ShellExecuteExFn = std::mem::transmute(proc_ptr);
            let mut sei: ShellExecuteInfoW = std::mem::zeroed();
            sei.cb_size = std::mem::size_of::<ShellExecuteInfoW>() as u32;
            sei.f_mask = SEE_MASK_NOCLOSEPROCESS;
            sei.lp_verb = verb_w.as_ptr();
            sei.lp_file = file_w.as_ptr();
            sei.lp_parameters = params_w.as_ptr();
            sei.n_show = SW_SHOWNORMAL;

            let ok = shell_exec(&mut sei);
            if ok == 0 {
                let err = GetLastError();
                FreeLibrary(hmod);
                return Err(format!(
                    "Administrator elevation failed or was cancelled (Windows error {})",
                    err
                ));
            }
            let mut exit_code: u32 = 1;
            if !sei.h_process.is_null() {
                let _ = WaitForSingleObject(sei.h_process, INFINITE);
                let _ = GetExitCodeProcess(sei.h_process, &mut exit_code);
                CloseHandle(sei.h_process);
            }
            FreeLibrary(hmod);
            if exit_code == 0 {
                Ok(())
            } else {
                Err(format!(
                    "Elevated installer exited with code {}",
                    exit_code
                ))
            }
        }
    }

    fn wait_service_stopped(svc: SC_HANDLE, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut st: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        while Instant::now() < deadline {
            if unsafe { QueryServiceStatus(svc, &mut st) } != 0
                && st.dwCurrentState == SERVICE_STOPPED
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn service_registered_for_current_exe(service_name: &str) -> bool {
        let Ok(cur_exe) = std::env::current_exe() else {
            return false;
        };
        let name_w = to_wide(service_name);
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return false;
            }
            let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_CONFIG);
            CloseServiceHandle(scm);
            if svc.is_null() {
                return false;
            }
            let mut needed: u32 = 0;
            let _ = QueryServiceConfigW(svc, std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                CloseServiceHandle(svc);
                return false;
            }
            let mut buf = vec![0u8; needed as usize];
            let cfg_ptr = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
            let ok = QueryServiceConfigW(svc, cfg_ptr, needed, &mut needed);
            CloseServiceHandle(svc);
            if ok == 0 {
                return false;
            }
            let bin_ptr = (*cfg_ptr).lpBinaryPathName;
            if bin_ptr.is_null() {
                return false;
            }
            let mut len = 0usize;
            while *bin_ptr.add(len) != 0 {
                len += 1;
            }
            let raw = String::from_utf16_lossy(std::slice::from_raw_parts(bin_ptr, len));
            let trimmed = raw.trim();
            let exe_part = if let Some(after_q) = trimmed.strip_prefix('"') {
                after_q.split('"').next().unwrap_or("")
            } else {
                trimmed.split_whitespace().next().unwrap_or("")
            };
            paths_equivalent(Path::new(exe_part), &cur_exe)
        }
    }

    pub fn ensure_uninstall_script_if_installed(service_name: &str) {
        let Ok(cur_exe) = std::env::current_exe() else {
            return;
        };
        let Some(dir) = cur_exe.parent() else {
            return;
        };
        if !dir.join(INSTALLED_MARKER_FILE).is_file() {
            return;
        }
        let script_path = dir.join(UNINSTALL_SCRIPT_FILE);
        if !script_path.is_file() {
            if let Some(fname) = cur_exe.file_name().and_then(|n| n.to_str()) {
                let _ = fs::write(&script_path, build_uninstall_cmd(fname, service_name));
            }
        }
    }

    fn log_service_error(data_dir: Option<&Path>, msg: &str) {
        let dir = data_dir
            .map(|p| p.to_path_buf())
            .or_else(account::installed_data_path)
            .unwrap_or_else(std::env::temp_dir);
        let _ = fs::create_dir_all(&dir);
        let log_path = dir.join("service.log");
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let _ = writeln!(f, "{}", msg);
        }
    }

    fn set_status(state: u32, exit_code: u32, wait_hint: u32) {
        let h = *STATUS_HANDLE.lock().unwrap() as SERVICE_STATUS_HANDLE;
        if h.is_null() {
            return;
        }
        let controls = if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint,
        };
        unsafe {
            SetServiceStatus(h, &status);
        }
    }

    unsafe extern "system" fn ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut core::ffi::c_void,
        _context: *mut core::ffi::c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                set_status(SERVICE_STOP_PENDING, NO_ERROR, 5000);
                if let Some(tx) = SHUTDOWN_TX.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                NO_ERROR
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR,
            _ => NO_ERROR,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        let cfg = match SVC_CFG.get() {
            Some(c) => c,
            None => return,
        };
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let _ = std::env::set_current_dir(dir);
            }
        }
        let name_w = to_wide(&cfg.service_name);
        let h = RegisterServiceCtrlHandlerExW(
            name_w.as_ptr(),
            Some(ctrl_handler),
            std::ptr::null_mut(),
        );
        if h.is_null() {
            return;
        }
        *STATUS_HANDLE.lock().unwrap() = h as isize;
        set_status(SERVICE_START_PENDING, NO_ERROR, 5000);

        let (tx, rx) = oneshot::channel::<()>();
        *SHUTDOWN_TX.lock().unwrap() = Some(tx);

        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(r) => r,
            Err(e) => {
                log_service_error(
                    cfg.data_dir.as_deref(),
                    &format!("service runtime build failed: {}", e),
                );
                set_status(SERVICE_STOPPED, 1, 0);
                return;
            }
        };

        let accounts = match AccountStore::new(cfg.data_dir.clone()) {
            Ok(a) => a,
            Err(e) => {
                log_service_error(
                    cfg.data_dir.as_deref(),
                    &format!("service AccountStore init failed: {}", e),
                );
                set_status(SERVICE_STOPPED, 1, 0);
                return;
            }
        };
        if let Err(e) = accounts.load_account() {
            log_service_error(
                Some(&accounts.data_dir),
                &format!(
                    "service requires an existing account.conf ({}); run interactive setup or --set-account first",
                    e
                ),
            );
            set_status(SERVICE_STOPPED, 1, 0);
            return;
        }

        set_status(SERVICE_RUNNING, NO_ERROR, 0);
        let res = rt.block_on(server::run_ssh_server_with_shutdown(
            &cfg.bind_addr,
            cfg.port,
            accounts,
            async {
                let _ = rx.await;
            },
        ));
        if let Err(ref e) = res {
            log_service_error(
                cfg.data_dir.as_deref(),
                &format!("service exited with error: {}", e),
            );
        }
        let exit_code = if res.is_ok() { NO_ERROR } else { 1 };
        set_status(SERVICE_STOPPED, exit_code, 0);
    }

    pub fn run_service(
        service_name: &str,
        bind_addr: &str,
        port: u16,
        data_dir: Option<PathBuf>,
    ) -> Result<(), String> {
        let _ = SVC_CFG.set(ServiceConfig {
            service_name: service_name.to_string(),
            bind_addr: bind_addr.to_string(),
            port,
            data_dir,
        });
        let mut name_w = to_wide(service_name);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: name_w.as_mut_ptr(),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: std::ptr::null_mut(),
                lpServiceProc: None,
            },
        ];
        unsafe {
            if StartServiceCtrlDispatcherW(table.as_ptr()) == 0 {
                return Err(format!(
                    "StartServiceCtrlDispatcherW failed: error {}",
                    GetLastError()
                ));
            }
        }
        Ok(())
    }

    pub fn install_service(opts: &InstallOptions, source_data_dir: &Path) -> Result<(), String> {
        if !is_current_process_admin() {
            let mut relaunch = vec!["--install-autostart".to_string()];
            if opts.service_name != DEFAULT_SERVICE_NAME {
                relaunch.push("--service-name".to_string());
                relaunch.push(opts.service_name.clone());
            }
            if opts.port != 22 {
                relaunch.push("--port".to_string());
                relaunch.push(opts.port.to_string());
            }
            if opts.bind_addr != "0.0.0.0" && !opts.bind_addr.is_empty() {
                relaunch.push("--bind".to_string());
                relaunch.push(opts.bind_addr.clone());
            }
            if let Some(ref d) = opts.data_dir {
                relaunch.push("--data-dir".to_string());
                relaunch.push(d.to_string_lossy().into_owned());
            }
            return request_uac_elevation(&relaunch);
        }

        let current_exe = std::env::current_exe()
            .map_err(|e| format!("failed to resolve current_exe: {}", e))?;
        let exe_name = current_exe
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dropbear-win-x64.exe")
            .to_string();

        let install_dir = default_install_dir();
        let installed_exe = install_dir.join(&exe_name);
        let target_data_dir = opts
            .data_dir
            .clone()
            .or_else(account::installed_data_path)
            .unwrap_or_else(|| source_data_dir.to_path_buf());

        // 1. Migrate account & hostkey into installed data dir (%ProgramData%DropbearWin)
        let _ = migrate_data_files(source_data_dir, &target_data_dir)?;

        let name_w = to_wide(&opts.service_name);
        let disp_w = to_wide(SERVICE_DISPLAY_NAME);

        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
            if scm.is_null() {
                return Err(format!(
                    "OpenSCManagerW failed: error {} (run as Administrator)",
                    GetLastError()
                ));
            }

            // 2. If an existing service is running, stop it first so we can replace the installed EXE cleanly
            let existing = OpenServiceW(scm, name_w.as_ptr(), SERVICE_ALL_ACCESS);
            if !existing.is_null() {
                let mut st: SERVICE_STATUS = std::mem::zeroed();
                let _ = ControlService(existing, SERVICE_CONTROL_STOP, &mut st);
                wait_service_stopped(existing, Duration::from_secs(10));
            }

            // 3. Copy executable to %ProgramFiles%DropbearWin if running from elsewhere
            fs::create_dir_all(&install_dir).map_err(|e| {
                if !existing.is_null() {
                    CloseServiceHandle(existing);
                }
                CloseServiceHandle(scm);
                format!(
                    "failed to create install directory {}: {}",
                    install_dir.display(),
                    e
                )
            })?;

            if !paths_equivalent(&current_exe, &installed_exe) {
                let backup = install_dir.join(format!("{}.old", exe_name));
                if installed_exe.is_file() {
                    let _ = fs::remove_file(&backup);
                    let _ = fs::rename(&installed_exe, &backup);
                }
                if let Err(e) = fs::copy(&current_exe, &installed_exe) {
                    if backup.is_file() && !installed_exe.is_file() {
                        let _ = fs::rename(&backup, &installed_exe);
                    }
                    if !existing.is_null() {
                        CloseServiceHandle(existing);
                    }
                    CloseServiceHandle(scm);
                    return Err(format!(
                        "failed to copy executable to {}: {}",
                        installed_exe.display(),
                        e
                    ));
                }
                let _ = fs::remove_file(&backup);
            }

            // 4. Write installed marker & companion uninstall-dropbear-service.cmd
            let _ = fs::write(install_dir.join(INSTALLED_MARKER_FILE), b"installed\n");
            let _ = fs::write(
                install_dir.join(UNINSTALL_SCRIPT_FILE),
                build_uninstall_cmd(&exe_name, &opts.service_name),
            );

            // 5. Register or update Windows SCM service (AUTO_START, LocalSystem)
            let bin_path = build_service_binary_path(&installed_exe, opts);
            let bin_w = to_wide(&bin_path);

            let svc = if !existing.is_null() {
                let ok = ChangeServiceConfigW(
                    existing,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    bin_w.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    disp_w.as_ptr(),
                );
                if ok == 0 {
                    let err = GetLastError();
                    CloseServiceHandle(existing);
                    CloseServiceHandle(scm);
                    return Err(format!("ChangeServiceConfigW failed: error {}", err));
                }
                existing
            } else {
                let created = CreateServiceW(
                    scm,
                    name_w.as_ptr(),
                    disp_w.as_ptr(),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    bin_w.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                );
                if created.is_null() {
                    let err = GetLastError();
                    if err == ERROR_SERVICE_EXISTS {
                        let reopen = OpenServiceW(scm, name_w.as_ptr(), SERVICE_ALL_ACCESS);
                        if !reopen.is_null() {
                            let _ = ChangeServiceConfigW(
                                reopen,
                                SERVICE_WIN32_OWN_PROCESS,
                                SERVICE_AUTO_START,
                                SERVICE_ERROR_NORMAL,
                                bin_w.as_ptr(),
                                std::ptr::null(),
                                std::ptr::null_mut(),
                                std::ptr::null(),
                                std::ptr::null(),
                                std::ptr::null(),
                                disp_w.as_ptr(),
                            );
                            reopen
                        } else {
                            CloseServiceHandle(scm);
                            return Err(format!("CreateServiceW failed: error {}", err));
                        }
                    } else {
                        CloseServiceHandle(scm);
                        return Err(format!("CreateServiceW failed: error {}", err));
                    }
                } else {
                    created
                }
            };

            let started = StartServiceW(svc, 0, std::ptr::null());
            let start_err = GetLastError();
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);

            if started == 0 && start_err != ERROR_SERVICE_ALREADY_RUNNING {
                return Err(format!(
                    "Service '{}' registered (AUTO_START) at {}, but StartServiceW failed: error {} (run 'net start {}')",
                    opts.service_name,
                    installed_exe.display(),
                    start_err,
                    opts.service_name
                ));
            }
        }

        println!("Installed executable: {}", installed_exe.display());
        println!("Service data dir    : {}", target_data_dir.display());
        println!(
            "Uninstall script    : {}",
            install_dir.join(UNINSTALL_SCRIPT_FILE).display()
        );
        Ok(())
    }

    pub fn uninstall_service(
        service_name: &str,
        purge_data: bool,
        explicit_data_dir: Option<&Path>,
    ) -> Result<(), String> {
        if !is_current_process_admin() {
            let mut relaunch = vec!["--uninstall".to_string()];
            if service_name != DEFAULT_SERVICE_NAME {
                relaunch.push("--service-name".to_string());
                relaunch.push(service_name.to_string());
            }
            if purge_data {
                relaunch.push("--purge-data".to_string());
            }
            if let Some(d) = explicit_data_dir {
                relaunch.push("--data-dir".to_string());
                relaunch.push(d.to_string_lossy().into_owned());
            }
            return request_uac_elevation(&relaunch);
        }

        let name_w = to_wide(service_name);
        unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
            if scm.is_null() {
                return Err(format!(
                    "OpenSCManagerW failed: error {} (run as Administrator)",
                    GetLastError()
                ));
            }
            let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_ALL_ACCESS);
            if svc.is_null() {
                let err = GetLastError();
                CloseServiceHandle(scm);
                return Err(format!(
                    "OpenServiceW('{}') failed: error {}",
                    service_name, err
                ));
            }
            let mut st: SERVICE_STATUS = std::mem::zeroed();
            let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut st);
            wait_service_stopped(svc, Duration::from_secs(10));
            let ok = DeleteService(svc);
            let err = GetLastError();
            CloseServiceHandle(svc);
            CloseServiceHandle(scm);
            if ok == 0 {
                return Err(format!("DeleteService failed: error {}", err));
            }
        }

        // Remove installation marker & uninstall script in install dir if present
        let install_dir = default_install_dir();
        let _ = fs::remove_file(install_dir.join(UNINSTALL_SCRIPT_FILE));
        let _ = fs::remove_file(install_dir.join(INSTALLED_MARKER_FILE));

        if let Ok(cur_exe) = std::env::current_exe() {
            if let Some(dir) = cur_exe.parent() {
                if paths_equivalent(dir, &install_dir) {
                    let exe_w = to_wide(&cur_exe.to_string_lossy());
                    unsafe {
                        let _ = MoveFileExW(
                            exe_w.as_ptr(),
                            std::ptr::null(),
                            MOVEFILE_DELAY_UNTIL_REBOOT,
                        );
                    }
                }
            }
        }

        if purge_data {
            let target_dir = explicit_data_dir
                .map(|p| p.to_path_buf())
                .or_else(account::installed_data_path);
            if let Some(dir) = target_dir {
                let n = purge_known_data_files(&dir)?;
                println!("Purged {} data file(s) from {}", n, dir.display());
            }
        }

        let _ = SERVICE_NO_CHANGE;
        Ok(())
    }
}

#[cfg(windows)]
pub use win_scm::{install_service, run_service, uninstall_service};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_service_binary_path_and_uninstall_cmd() {
        let opts = InstallOptions {
            service_name: DEFAULT_SERVICE_NAME.to_string(),
            port: 22,
            bind_addr: "0.0.0.0".to_string(),
            data_dir: None,
        };
        let p = build_service_binary_path(Path::new(r"C:Program FilesDropbearWindropbear-win-x64.exe"), &opts);
        assert_eq!(
            p,
            r#""C:Program FilesDropbearWindropbear-win-x64.exe" "--service" "DropbearWin""#
        );

        let opts2 = InstallOptions {
            service_name: "DropbearCustom".to_string(),
            port: 2222,
            bind_addr: "127.0.0.1".to_string(),
            data_dir: Some(PathBuf::from(r"C:DataDB")),
        };
        let p2 = build_service_binary_path(Path::new(r"C:Program FilesDropbearWindropbear-win-x64.exe"), &opts2);
        assert!(p2.contains(r#""--service" "DropbearCustom""#));
        assert!(p2.contains(r#""--port" "2222""#));
        assert!(p2.contains(r#""--bind" "127.0.0.1""#));
        assert!(p2.contains(r#""--data-dir" "C:DataDB""#));

        let cmd = build_uninstall_cmd("dropbear-win-x64.exe", DEFAULT_SERVICE_NAME);
        assert!(cmd.contains(r#""%~dp0dropbear-win-x64.exe" --uninstall %*"#));

        assert!(parse_yes_no("y"));
        assert!(parse_yes_no("  Yes\n"));
        assert!(!parse_yes_no("n"));
        assert!(!parse_yes_no(""));
    }

    #[test]
    fn test_migrate_and_purge_data_files() {
        let base = std::env::temp_dir().join(format!("db-svc-mig-{}", std::process::id()));
        let src = base.join("src");
        let dst = base.join("dst");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("account.conf"), b"u\nh\n").unwrap();
        fs::write(src.join("authorized_keys"), b"ssh-ed25519 AAAA\n").unwrap();
        fs::write(src.join("unrelated.txt"), b"keep").unwrap();

        let copied = migrate_data_files(&src, &dst).unwrap();
        assert_eq!(copied, 2);
        assert!(dst.join("account.conf").is_file());
        assert!(dst.join("authorized_keys").is_file());
        assert!(!dst.join("unrelated.txt").is_file());

        // Second migration does not overwrite existing files
        assert_eq!(migrate_data_files(&src, &dst).unwrap(), 0);

        let purged = purge_known_data_files(&dst).unwrap();
        assert_eq!(purged, 2);
        assert!(!dst.exists());
        let _ = fs::remove_dir_all(&base);
    }
}
