#[cfg(windows)]
use crate::account::{self, AccountStore};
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

pub const KNOWN_DATA_FILES: &[&str] = &[
    "account.conf",
    "account.tmp",
    "hostkey_ed25519_openssh",
    "authorized_keys",
    "service.log",
];

#[derive(Clone, Debug)]
pub struct InstallOptions {
    pub service_name: String,
    pub port: u16,
    pub bind_addr: String,
    pub data_dir: Option<PathBuf>,
    #[allow(dead_code)]
    pub elevated_relaunch: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceInstallState {
    NotInstalled,
    ManagedCurrent,
    MigratingCurrent,
    UpgradingManaged,
    ReplacingOther,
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


#[cfg(any(windows, test))]
pub const CLI_SHIM_EXES: &[&str] = &["runas-user.exe", "bg.exe", "qjs.exe", "cua.exe", "rdp.exe", "screenshot.exe"];
#[cfg(any(windows, test))]
pub const CLI_SHIM_CMDS: &[(&str, &str)] = &[
    ("runas-user.cmd", "--runas-user"),
    ("bg.cmd", "--bg"),
    ("qjs.cmd", "--qjs"),
    ("cua.cmd", "--cua"),
    ("rdp.cmd", "--rdp"),
    ("cua-repl.cmd", "--cua-mcp"),
    ("screenshot.cmd", "--session-screenshot"),
];

fn is_cua_helper_entry(s: &str) -> bool {
    s.rsplit(['\\', '/']).next().is_some_and(|name| name.eq_ignore_ascii_case("cua-amiya-helper.exe"))
}

/// Unwrap the historical root notify command without reinterpreting other settings.
pub fn sanitize_codex_config_toml_str(content: &str) -> Result<Option<(String, usize)>, String> {
    let mut doc: toml_edit::DocumentMut = content.parse()
        .map_err(|e: toml_edit::TomlError| format!("invalid TOML: {}", e.message()))?;
    let Some(array) = doc.get("notify").and_then(toml_edit::Item::as_array) else {
        return Ok(None);
    };
    if !array.get(0).and_then(toml_edit::Value::as_str).is_some_and(is_cua_helper_entry) {
        return Ok(None);
    }
    let mut hook = array.iter().map(|arg| {
        arg.as_str().map(str::to_owned).ok_or("notify hook contains a non-string argument")
    }).collect::<Result<Vec<_>, _>>()?;
    let mut depth = 0;
    while hook.first().is_some_and(|entry| is_cua_helper_entry(entry)) {
        depth += 1;
        hook = match hook.iter().position(|arg| arg == "--previous-notify") {
            Some(pos) => {
                let previous = hook.get(pos + 1).ok_or("notify hook is missing --previous-notify value")?;
                serde_json::from_str::<Vec<String>>(previous)
                    .map_err(|e| format!("invalid --previous-notify JSON: {}", e))?
            }
            None => Vec::new(),
        };
    }
    if hook.is_empty() {
        doc.remove("notify");
    } else {
        let mut restored: toml_edit::Array = hook.into_iter().collect();
        *restored.decor_mut() = array.decor().clone();
        doc["notify"] = toml_edit::value(restored);
    }
    Ok(Some((doc.to_string(), depth)))
}

fn open_codex_config(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFinalPathNameByHandleW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ,
        };
        // Use one handle for inspection and writing. Do not follow aliases out of a
        // user profile or overwrite a multiply-linked file as the service account.
        let file = options.share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
        let info = file_info(&file)?;
        let mut buf = vec![0; 32_768];
        let len = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0) };
        if len == 0 || len as usize >= buf.len() {
            return Err(io::Error::last_os_error());
        }
        let actual = String::from_utf16_lossy(&buf[..len as usize]);
        let expected = path.to_string_lossy();
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || info.nNumberOfLinks != 1
            || !actual.trim_start_matches(r"\\?\").eq_ignore_ascii_case(expected.trim_start_matches(r"\\?\"))
        {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refusing to edit an aliased Codex config"));
        }
        Ok(file)
    }
    #[cfg(not(windows))]
    options.open(path)
}

/// Preserve the original file identity, owner, and DACL.
fn sanitize_codex_config_file(path: &Path) -> Result<Option<(usize, u64, u64)>, String> {
    use std::io::{Read, Seek};
    let mut file = match open_codex_config(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to open '{}': {}", path.display(), e)),
    };
    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|e| format!("failed to read '{}': {}", path.display(), e))?;
    let Some((cleaned, depth)) = sanitize_codex_config_toml_str(&raw)
        .map_err(|e| format!("{}: {}", path.display(), e))? else {
        return Ok(None);
    };
    file.rewind()
        .and_then(|_| file.write_all(cleaned.as_bytes()))
        .and_then(|_| file.set_len(cleaned.len() as u64))
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("failed to write '{}': {}", path.display(), e))?;
    Ok(Some((depth, raw.len() as u64, cleaned.len() as u64)))
}

fn codex_profile_config(profile: &Path) -> PathBuf {
    profile.join(".codex").join("config.toml")
}

pub fn sanitize_all_codex_configs_on_host() -> Vec<serde_json::Value> {
    let mut results = Vec::new();
    let mut candidates = Vec::<PathBuf>::new();
    #[cfg(windows)]
    {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        let users = PathBuf::from(format!(r"{}\Users", drive));
        match fs::read_dir(&users) {
            Ok(entries) => for entry in entries {
                match entry {
                    Ok(entry) => match entry.file_type() {
                        Ok(kind) if kind.is_dir() && !kind.is_symlink() => {
                            candidates.push(codex_profile_config(&entry.path()));
                        }
                        Ok(_) => {}
                        Err(e) => results.push(serde_json::json!({"path": entry.path(), "error": e.to_string()})),
                    },
                    Err(e) => results.push(serde_json::json!({"path": users, "error": e.to_string()})),
                }
            },
            Err(e) => results.push(serde_json::json!({"path": users, "error": e.to_string()})),
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let cfg = codex_profile_config(Path::new(&profile));
        if !candidates.iter().any(|p| paths_equivalent(p, &cfg)) {
            candidates.push(cfg);
        }
    }
    for cfg in candidates {
        match sanitize_codex_config_file(&cfg) {
            Ok(Some((depth, old_bytes, new_bytes))) => results.push(serde_json::json!({
                "path": cfg, "unwrapped_layers": depth, "old_bytes": old_bytes, "new_bytes": new_bytes,
            })),
            Ok(None) => {}
            Err(error) => results.push(serde_json::json!({"path": cfg, "error": error})),
        }
    }
    results
}

#[cfg(windows)]
fn file_info(file: &fs::File) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;
    let mut info = std::mem::MaybeUninit::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { info.assume_init() })
}

#[cfg(any(windows, test))]
fn file_id(file: &fs::File) -> io::Result<(u32, u64)> {
    #[cfg(windows)]
    {
        let info = file_info(file)?;
        Ok((info.dwVolumeSerialNumber, (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow)))
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let info = file.metadata()?;
        Ok((info.dev() as u32, info.ino()))
    }
}

#[cfg(any(windows, test))]
pub fn sibling_stage_path(path: &Path) -> PathBuf {
    path.with_extension(format!("stage.{}.{:016x}", std::process::id(), rand::random::<u64>()))
}

#[cfg(any(windows, test))]
pub fn publish_executable(staged: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(staged, dst) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(e) if matches!(e.raw_os_error(), Some(5 | 32)) => {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
            // A mapped executable can block replacement but can still be renamed.
            let prev = dst.with_extension(format!("exe.prev.{}.{:016x}", std::process::id(), rand::random::<u64>()));
            fs::rename(dst, &prev)?;
            if let Err(publish) = fs::rename(staged, dst) {
                return match fs::rename(&prev, dst) {
                    Ok(()) => Err(publish),
                    Err(rollback) => Err(io::Error::other(format!("{publish}; rollback from '{}': {rollback}", prev.display()))),
                };
            }
            // The backup is no longer a live entry point. Deletion is housekeeping.
            let wide: Vec<u16> = prev.as_os_str().encode_wide().chain(Some(0)).collect();
            if unsafe { MoveFileExW(wide.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) } == 0 {
                eprintln!("could not schedule removal of '{}': {}", prev.display(), io::Error::last_os_error());
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Refresh hard links by file identity, not by name, and never fall back to EXE copies.
#[cfg(any(windows, test))]
pub fn ensure_cli_shims_in_dir(install_dir: &Path, target_exe: &Path) -> io::Result<()> {
    let target_id = file_id(&fs::File::open(target_exe)?)?;
    let exe_name = target_exe.file_name().expect("install executable path").to_string_lossy();
    for shim_name in CLI_SHIM_EXES {
        let shim = install_dir.join(shim_name);
        match fs::File::open(&shim) {
            Ok(file) if file_id(&file)? == target_id => continue,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {}", shim.display(), e))),
        }
        let stage = sibling_stage_path(&shim);
        fs::hard_link(target_exe, &stage)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {}", shim.display(), e)))?;
        if let Err(e) = publish_executable(&stage, &shim) {
            let _ = fs::remove_file(stage);
            return Err(io::Error::new(e.kind(), format!("{}: {}", shim.display(), e)));
        }
    }
    for (name, flag) in CLI_SHIM_CMDS {
        let path = install_dir.join(name);
        let body = format!("@echo off\r\n\"%~dp0{}\" {} %*\r\n", exe_name, flag);
        fs::write(&path, body).map_err(|e| io::Error::new(e.kind(), format!("{}: {}", path.display(), e)))?;
    }
    Ok(())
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

pub fn prompt_text_for_state(state: ServiceInstallState, service_name: &str) -> String {
    match state {
        ServiceInstallState::MigratingCurrent => format!(
            "\nA service named \"{}\" points to this EXE, but this copy is not a managed installation.\n             Installing will migrate the EXE to the system drive's Program Files\\DropbearWin directory,\n             move its data to the installed ProgramData directory, and update the service for automatic startup.\n             Continue with the installation? [y/N] ",
            service_name
        ),
        ServiceInstallState::UpgradingManaged => format!(
            "\nAn existing {} installation was found.\n             Installing this version will remove the old installed program and replace its service configuration.\n             The installed SSH account and host key will be preserved.\n             Continue with the upgrade? [y/N] ",
            service_name
        ),
        ServiceInstallState::ReplacingOther => format!(
            "\nA service named \"{}\" already exists and points to another program.\n             Installing this version will stop that service and replace its service configuration.\n             Continue with the replacement? [y/N] ",
            service_name
        ),
        ServiceInstallState::NotInstalled | ServiceInstallState::ManagedCurrent => format!(
            "\nRegister this server as the Windows service \"{}\"? [y/N] ",
            service_name
        ),
    }
}

#[allow(dead_code)]
pub fn default_install_dir() -> PathBuf {
    if let Ok(sd) = std::env::var("SystemDrive") {
        let trimmed = sd.trim();
        if trimmed.len() == 2 && trimmed.ends_with(':') {
            return PathBuf::from(format!("{}\\Program Files\\DropbearWin", trimmed));
        }
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        if !pf.trim().is_empty() {
            return Path::new(&pf).join("DropbearWin");
        }
    }
    PathBuf::from(r"C:\Program Files\DropbearWin")
}

pub fn same_file_bytes(left: &Path, right: &Path) -> bool {
    let Ok(a) = fs::read(left) else {
        return false;
    };
    let Ok(b) = fs::read(right) else {
        return false;
    };
    a == b
}

/// Strictly migrate the native account, host key, and authorized keys from `src_dir` into `dst_dir`:
/// - Never overwrites an existing, different file; aborts with a clear conflict error.
/// - Returns the list of newly created destination files so callers can roll back on failure.
pub fn migrate_data_files_strict(src_dir: &Path, dst_dir: &Path) -> Result<Vec<PathBuf>, String> {
    if paths_equivalent(src_dir, dst_dir) {
        return Ok(Vec::new());
    }
    fs::create_dir_all(dst_dir).map_err(|e| {
        format!(
            "failed to create installed data dir {}: {}",
            dst_dir.display(),
            e
        )
    })?;

    let mut created: Vec<PathBuf> = Vec::new();
    for name in ["account.conf", "hostkey_ed25519_openssh", "authorized_keys"] {
        let src = src_dir.join(name);
        let dst = dst_dir.join(name);
        if !src.exists() {
            continue;
        }
        if src.is_dir() {
            rollback_files(&created);
            return Err(format!("invalid portable data entry (directory): {}", name));
        }
        if dst.exists() {
            if dst.is_dir() || !same_file_bytes(&src, &dst) {
                rollback_files(&created);
                return Err(format!(
                    "Installed {} differs from the portable copy; preserving both.",
                    name
                ));
            }
            continue;
        }
        if let Err(e) = fs::copy(&src, &dst) {
            let _ = fs::remove_file(&dst);
            rollback_files(&created);
            return Err(format!(
                "failed to migrate {} -> {}: {}",
                src.display(),
                dst.display(),
                e
            ));
        }
        if !same_file_bytes(&src, &dst) {
            let _ = fs::remove_file(&dst);
            rollback_files(&created);
            return Err(format!(
                "migrated {} failed byte verification; rolled back.",
                name
            ));
        }
        created.push(dst);
    }
    Ok(created)
}

fn rollback_files(files: &[PathBuf]) {
    for p in files {
        let _ = fs::remove_file(p);
    }
}

pub fn purge_known_data_files(dir: &Path) -> Result<usize, String> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut removed = 0usize;
    // Historical artifacts may still exist on installed hosts. Only an explicit
    // uninstall with --purge-data removes them; they are never read or migrated.
    let purge_only = ["account", "hostkey_ed25519", "dropbear.pid"];
    for name in KNOWN_DATA_FILES.iter().copied().chain(purge_only) {
        let p = dir.join(name);
        if p.is_file() {
            fs::remove_file(&p)
                .map_err(|e| format!("failed to remove {}: {}", p.display(), e))?;
            removed += 1;
        }
    }
    let rdp_dir = dir.join("rdp");
    if rdp_dir.is_dir() {
        let dpapi = rdp_dir.join("profile.dpapi");
        if dpapi.is_file() {
            fs::remove_file(&dpapi).map_err(|e| format!("failed to remove {}: {}", dpapi.display(), e))?;
            removed += 1;
        }
        if let Ok(entries) = fs::read_dir(&rdp_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if p.is_file() && fname.starts_with("session-") && fname.ends_with(".json") {
                    fs::remove_file(&p).map_err(|e| format!("failed to remove {}: {}", p.display(), e))?;
                    removed += 1;
                }
            }
        }
        let _ = fs::remove_dir(&rdp_dir);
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

fn read_yes_confirmation(prompt: &str) -> Result<bool, String> {
    print!("{}", prompt);
    let _ = io::stdout().flush();
    let mut line = String::new();
    let stdin = io::stdin();
    let n = stdin
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("failed to read confirmation: {}", e))?;
    Ok(n > 0 && parse_yes_no(&line))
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
    let state = win_scm::inspect_existing_service_state(&opts.service_name);
    #[cfg(not(windows))]
    let state = ServiceInstallState::NotInstalled;

    if state == ServiceInstallState::ManagedCurrent {
        #[cfg(windows)]
        win_scm::ensure_uninstall_script_if_installed(&opts.service_name);
        return Ok(false);
    }

    let prompt = prompt_text_for_state(state, &opts.service_name);
    if !read_yes_confirmation(&prompt)? {
        return Ok(false);
    }

    install_service(opts, source_data_dir, true)?;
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
pub fn install_service(
    _opts: &InstallOptions,
    _source_data_dir: &Path,
    _already_confirmed: bool,
) -> Result<(), String> {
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

#[cfg(not(windows))]
pub fn run_cleanup_portable(_args: &[String]) -> i32 {
    1
}

#[cfg(windows)]
mod win_scm {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use tokio::sync::oneshot;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FreeLibrary, GetLastError, LocalFree, BOOL, ERROR_ACCESS_DENIED,
        ERROR_INVALID_PARAMETER, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
        ERROR_SERVICE_EXISTS, ERROR_SERVICE_MARKED_FOR_DELETE, ERROR_SERVICE_NOT_ACTIVE, HANDLE,
        INVALID_HANDLE_VALUE, NO_ERROR, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        AllocateAndInitializeSid, CheckTokenMembership, FreeSid, SetFileSecurityW,
        DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_NT_AUTHORITY,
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
        SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_QUERY_CONFIG, SERVICE_RUNNING,
        SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED,
        SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, WaitForSingleObject, CREATE_BREAKAWAY_FROM_JOB,
        CREATE_NO_WINDOW, INFINITE,
    };

    const SECURITY_BUILTIN_DOMAIN_RID: u32 = 32;
    const DOMAIN_ALIAS_RID_ADMINS: u32 = 544;
    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
    const SW_SHOWNORMAL: i32 = 1;
    const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;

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

    /// Apply the supplied DACL to installed state.
    fn apply_sddl_dacl(path: &Path, sddl: &str) -> Result<(), String> {
        let sddl_w = to_wide(sddl);
        let path_w = to_wide(&path.to_string_lossy());
        unsafe {
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(format!(
                    "ConvertStringSecurityDescriptorToSecurityDescriptorW failed: error {}",
                    GetLastError()
                ));
            }
            let ok = SetFileSecurityW(path_w.as_ptr(), DACL_SECURITY_INFORMATION, sd);
            let err = GetLastError();
            LocalFree(sd);
            if ok == 0 {
                return Err(format!(
                    "SetFileSecurityW('{}') failed: error {}",
                    path.display(),
                    err
                ));
            }
        }
        Ok(())
    }

    fn secure_installed_data_dir(dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {}", dir.display(), e))?;
        apply_sddl_dacl(dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
    }

    fn secure_installed_data_file(file: &Path) -> Result<(), String> {
        if !file.is_file() {
            return Ok(());
        }
        apply_sddl_dacl(file, "D:P(A;;FA;;;SY)(A;;FA;;;BA)")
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
                    "Administrator request failed or was cancelled: Windows error {}",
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

    fn query_service_exe_path(svc: SC_HANDLE) -> Option<PathBuf> {
        unsafe {
            let mut needed: u32 = 0;
            let _ = QueryServiceConfigW(svc, std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                return None;
            }
            let mut buf = vec![0u8; needed as usize];
            let cfg_ptr = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
            if QueryServiceConfigW(svc, cfg_ptr, needed, &mut needed) == 0 {
                return None;
            }
            let bin_ptr = (*cfg_ptr).lpBinaryPathName;
            if bin_ptr.is_null() {
                return None;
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
            if exe_part.is_empty() {
                None
            } else {
                Some(PathBuf::from(exe_part))
            }
        }
    }

    pub fn inspect_existing_service_state(service_name: &str) -> ServiceInstallState {
        let Ok(cur_exe) = std::env::current_exe() else {
            return ServiceInstallState::NotInstalled;
        };
        let exe_name = cur_exe
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dropbear-win-x64.exe");
        let install_dir = default_install_dir();
        let installed_exe = install_dir.join(exe_name);
        let marker_ok = install_dir.join(INSTALLED_MARKER_FILE).is_file();

        let name_w = to_wide(service_name);
        let svc_exe = unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
            if scm.is_null() {
                return ServiceInstallState::NotInstalled;
            }
            let svc = OpenServiceW(scm, name_w.as_ptr(), SERVICE_QUERY_CONFIG);
            CloseServiceHandle(scm);
            if svc.is_null() {
                return ServiceInstallState::NotInstalled;
            }
            let p = query_service_exe_path(svc);
            CloseServiceHandle(svc);
            p
        };

        let Some(svc_exe) = svc_exe else {
            return ServiceInstallState::ReplacingOther;
        };

        let current_match = paths_equivalent(&svc_exe, &cur_exe);
        let installed_match = paths_equivalent(&svc_exe, &installed_exe);
        let valid_install = installed_match && marker_ok;

        if current_match && valid_install && paths_equivalent(&cur_exe, &installed_exe) {
            ServiceInstallState::ManagedCurrent
        } else if current_match {
            ServiceInstallState::MigratingCurrent
        } else if valid_install {
            ServiceInstallState::UpgradingManaged
        } else {
            ServiceInstallState::ReplacingOther
        }
    }

    fn stop_service_for_replacement(svc: SC_HANDLE, service_name: &str) -> Result<(), String> {
        unsafe {
            let mut st: SERVICE_STATUS = std::mem::zeroed();
            if QueryServiceStatus(svc, &mut st) == 0 {
                return Err(format!(
                    "Could not query status of service '{}': error {}",
                    service_name,
                    GetLastError()
                ));
            }
            if st.dwCurrentState == SERVICE_STOPPED {
                return Ok(());
            }
            if std::env::var("SSH_CONNECTION")
                .map(|v| !v.is_empty())
                .unwrap_or(false)
            {
                return Err(
                    "Run the replacement from a local Windows console; stopping the SSH service would end this command."
                        .to_string(),
                );
            }
            if st.dwCurrentState != SERVICE_STOP_PENDING
                && ControlService(svc, SERVICE_CONTROL_STOP, &mut st) == 0
                && GetLastError() != ERROR_SERVICE_NOT_ACTIVE
            {
                return Err(format!(
                    "Could not stop the existing {} service: error {}",
                    service_name,
                    GetLastError()
                ));
            }
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if QueryServiceStatus(svc, &mut st) == 0 {
                    return Err(format!(
                        "Could not query status while stopping '{}': error {}",
                        service_name,
                        GetLastError()
                    ));
                }
                if st.dwCurrentState == SERVICE_STOPPED {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(format!(
                "The existing {} service did not stop within 30 seconds.",
                service_name
            ))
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

    fn remove_installed_file(path: &Path, restart_required: &mut bool) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        if path.is_dir() {
            return Err(format!("expected file, found directory: {}", path.display()));
        }
        if fs::remove_file(path).is_ok() {
            return Ok(());
        }
        let w = to_wide(&path.to_string_lossy());
        if unsafe { MoveFileExW(w.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) } != 0 {
            *restart_required = true;
            return Ok(());
        }
        Err(format!(
            "failed to remove or schedule removal of {}: error {}",
            path.display(),
            unsafe { GetLastError() }
        ))
    }

    fn clean_portable_data(source_exe: &Path, portable_data: &Path, installed_data: &Path) {
        if paths_equivalent(portable_data, installed_data) {
            return;
        }
        let Some(src_parent) = source_exe.parent() else {
            return;
        };
        let expected_portable = src_parent.join("dropbear-win-data");
        if !paths_equivalent(portable_data, &expected_portable) {
            return;
        }
        for name in KNOWN_DATA_FILES {
            let p = portable_data.join(name);
            if p.is_file() {
                if let Err(e) = fs::remove_file(&p) {
                    eprintln!("Installed, but could not remove portable {}: {}", p.display(), e);
                    return;
                }
            }
        }
        if portable_data.is_dir() && fs::remove_dir(portable_data).is_err() {
            eprintln!(
                "Installed; portable data directory is not empty: {}",
                portable_data.display()
            );
        }
    }

    /// Spawn the newly installed EXE with `--cleanup-portable <pid> <source_exe> <portable_data>`
    /// so it waits for this portable process to exit and deletes the portable EXE & known data files.
    fn launch_portable_cleanup(
        installed_exe: &Path,
        source_exe: &Path,
        portable_data: &Path,
    ) -> bool {
        let Some(work_dir) = installed_exe.parent() else {
            return false;
        };
        let pid_str = std::process::id().to_string();
        let mut cmd = std::process::Command::new(installed_exe);
        cmd.arg("--cleanup-portable")
            .arg(&pid_str)
            .arg(source_exe)
            .arg(portable_data)
            .current_dir(work_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);

        match cmd.spawn() {
            Ok(_) => {
                println!(
                    "Portable cleanup will finish after this process exits: {}",
                    source_exe.display()
                );
                true
            }
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                let mut fallback = std::process::Command::new(installed_exe);
                fallback
                    .arg("--cleanup-portable")
                    .arg(&pid_str)
                    .arg(source_exe)
                    .arg(portable_data)
                    .current_dir(work_dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW);
                if fallback.spawn().is_ok() {
                    println!(
                        "Portable cleanup will finish after this process exits: {}",
                        source_exe.display()
                    );
                    true
                } else {
                    false
                }
            }
            Err(_) => false,
        }
    }

    pub fn run_cleanup_portable(args: &[String]) -> i32 {
        if args.len() != 3 {
            return 1;
        }
        let Ok(parent_pid) = args[0].parse::<u32>() else {
            return 1;
        };
        if parent_pid == 0 {
            return 1;
        }
        let source_exe = PathBuf::from(&args[1]);
        let requested_data = PathBuf::from(&args[2]);

        let Ok(current) = std::env::current_exe() else {
            return 1;
        };
        let install_dir = default_install_dir();
        let Some(cur_name) = current.file_name().and_then(|n| n.to_str()) else {
            return 1;
        };
        let installed_exe = install_dir.join(cur_name);
        if !paths_equivalent(&current, &installed_exe) {
            return 1;
        }
        if !install_dir.join(INSTALLED_MARKER_FILE).is_file() {
            return 1;
        }
        if paths_equivalent(&source_exe, &current) {
            return 1;
        }
        let Some(src_name) = source_exe.file_name().and_then(|n| n.to_str()) else {
            return 1;
        };
        if !src_name.eq_ignore_ascii_case(cur_name) {
            return 1;
        }
        let Some(src_dir) = source_exe.parent() else {
            return 1;
        };
        let expected_data = src_dir.join("dropbear-win-data");
        let Some(installed_data) = account::installed_data_path() else {
            return 1;
        };
        if !paths_equivalent(&expected_data, &requested_data)
            || paths_equivalent(&requested_data, &installed_data)
        {
            return 1;
        }

        unsafe {
            let parent = OpenProcess(SYNCHRONIZE_ACCESS, 0, parent_pid);
            if !parent.is_null() {
                let waited = WaitForSingleObject(parent, 60_000);
                CloseHandle(parent);
                if waited != WAIT_OBJECT_0 {
                    return 1;
                }
            } else if GetLastError() != ERROR_INVALID_PARAMETER {
                return 1;
            }
        }

        clean_portable_data(&source_exe, &requested_data, &installed_data);
        for _ in 0..40 {
            if !source_exe.exists() || fs::remove_file(&source_exe).is_ok() {
                let _ = fs::remove_dir(src_dir);
                return 0;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        1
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
        let res = rt.block_on(crate::hot_upgrade::run_supervisor_with_shutdown(
            &cfg.service_name,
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

    pub fn install_service(
        opts: &InstallOptions,
        source_data_dir: &Path,
        already_confirmed: bool,
    ) -> Result<(), String> {
        if !is_current_process_admin() {
            if opts.elevated_relaunch {
                return Err(
                    "Administrator rights are required to install the automatic Windows service."
                        .to_string(),
                );
            }
            let mut relaunch = vec!["--install-autostart-elevated".to_string()];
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

        let state = inspect_existing_service_state(&opts.service_name);
        if !already_confirmed
            && is_interactive_console()
            && matches!(
                state,
                ServiceInstallState::UpgradingManaged | ServiceInstallState::ReplacingOther
            )
        {
            let prompt = prompt_text_for_state(state, &opts.service_name);
            if !read_yes_confirmation(&prompt)? {
                return Err("Installation cancelled by user.".to_string());
            }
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

        // When upgrading an existing managed installation, preserve the already-installed ProgramData files
        let migration_source = if state == ServiceInstallState::UpgradingManaged
            && target_data_dir.join("account.conf").is_file()
        {
            target_data_dir.as_path()
        } else {
            source_data_dir
        };

        // 1. Harden %ProgramData%\DropbearWin ACL (SYSTEM + Administrators only) & strictly migrate data
        secure_installed_data_dir(&target_data_dir)?;
        let created_data_files = migrate_data_files_strict(migration_source, &target_data_dir)?;
        for name in ["account.conf", "hostkey_ed25519_openssh"] {
            let f = target_data_dir.join(name);
            if let Err(e) = secure_installed_data_file(&f) {
                rollback_files(&created_data_files);
                return Err(e);
            }
        }

        let name_w = to_wide(&opts.service_name);
        let disp_w = to_wide(SERVICE_DISPLAY_NAME);
        let backup_exe = install_dir.join(format!("{}.install-backup-{}", exe_name, std::process::id()));
        let mut backed_up_exe = false;
        let mut copied_exe = false;
        let marker_path = install_dir.join(INSTALLED_MARKER_FILE);
        let had_marker = marker_path.is_file();

        let scm_result: Result<(), String> = (|| unsafe {
            let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
            if scm.is_null() {
                return Err(format!(
                    "OpenSCManagerW failed: error {} (run as Administrator)",
                    GetLastError()
                ));
            }

            // 2. If an existing service exists, stop it cleanly (refusing inside SSH_CONNECTION)
            let existing = OpenServiceW(scm, name_w.as_ptr(), SERVICE_ALL_ACCESS);
            if !existing.is_null() {
                if let Err(e) = stop_service_for_replacement(existing, &opts.service_name) {
                    CloseServiceHandle(existing);
                    CloseServiceHandle(scm);
                    return Err(e);
                }
            } else {
                let open_err = GetLastError();
                if open_err != ERROR_SERVICE_DOES_NOT_EXIST {
                    CloseServiceHandle(scm);
                    return Err(format!(
                        "Could not inspect {}: error {}",
                        opts.service_name, open_err
                    ));
                }
            }

            // 3. Copy executable to %ProgramFiles%\DropbearWin\ with atomic backup/rollback
            if let Err(e) = fs::create_dir_all(&install_dir) {
                if !existing.is_null() {
                    CloseServiceHandle(existing);
                }
                CloseServiceHandle(scm);
                return Err(format!(
                    "failed to create install directory {}: {}",
                    install_dir.display(),
                    e
                ));
            }

            let prepare_files = (|| -> io::Result<()> {
                if !paths_equivalent(&current_exe, &installed_exe) {
                    let stage = sibling_stage_path(&installed_exe);
                    let result = (|| {
                        fs::copy(&current_exe, &stage)?;
                        match fs::rename(&installed_exe, &backup_exe) {
                            Ok(()) => backed_up_exe = true,
                            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                            Err(e) => return Err(e),
                        }
                        fs::rename(&stage, &installed_exe)?;
                        copied_exe = true;
                        Ok(())
                    })();
                    if result.is_err() {
                        let _ = fs::remove_file(&stage);
                    }
                    result?;
                }

                // The marker is also the worker's proof that this is a managed install.
                if !had_marker {
                    fs::write(&marker_path, b"installed\n")?;
                }
                fs::write(
                    install_dir.join(UNINSTALL_SCRIPT_FILE),
                    build_uninstall_cmd(&exe_name, &opts.service_name),
                )
            })();
            if let Err(e) = prepare_files {
                if !existing.is_null() {
                    CloseServiceHandle(existing);
                }
                CloseServiceHandle(scm);
                return Err(format!("failed to prepare install files in '{}': {}", install_dir.display(), e));
            }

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
            Ok(())
        })();

        if let Err(e) = scm_result {
            if copied_exe {
                let _ = fs::remove_file(&installed_exe);
            }
            if backed_up_exe && !installed_exe.is_file() {
                let _ = fs::rename(&backup_exe, &installed_exe);
            }
            if !had_marker {
                let _ = fs::remove_file(&marker_path);
            }
            rollback_files(&created_data_files);
            return Err(e);
        }

        if backed_up_exe {
            let _ = fs::remove_file(&backup_exe);
        }

        if let Err(e) = ensure_cli_shims_in_dir(&install_dir, &installed_exe) {
            return Err(format!("Service installed, but CLI shim refresh failed: {}", e));
        }
        let configs = sanitize_all_codex_configs_on_host();
        if configs.iter().any(|entry| entry.get("error").is_some()) {
            return Err(format!("Service installed, but Codex config cleanup failed: {}", serde_json::Value::Array(configs)));
        }

        println!("Installed executable: {}", installed_exe.display());
        println!("Service data dir    : {}", target_data_dir.display());
        println!(
            "Uninstall script    : {}",
            install_dir.join(UNINSTALL_SCRIPT_FILE).display()
        );

        // 6. Clean up the portable copy after the installer exits
        if !paths_equivalent(&current_exe, &installed_exe) {
            if !launch_portable_cleanup(&installed_exe, &current_exe, source_data_dir) {
                clean_portable_data(&current_exe, source_data_dir, &target_data_dir);
                let src_w = to_wide(&current_exe.to_string_lossy());
                if unsafe {
                    MoveFileExW(src_w.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT)
                } != 0
                {
                    println!(
                        "Portable EXE scheduled for removal at next restart: {}",
                        current_exe.display()
                    );
                } else {
                    eprintln!("Installed, but the portable EXE must be removed manually.");
                }
            }
        }

        Ok(())
    }

    pub fn uninstall_service(
        service_name: &str,
        purge_data: bool,
        explicit_data_dir: Option<&Path>,
    ) -> Result<(), String> {
        if std::env::var("SSH_CONNECTION")
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        {
            return Err(
                "Run uninstall from a local Windows console; stopping SSH would end this command."
                    .to_string(),
            );
        }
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
            if !svc.is_null() {
                if let Err(e) = stop_service_for_replacement(svc, service_name) {
                    CloseServiceHandle(svc);
                    CloseServiceHandle(scm);
                    return Err(e);
                }
                let ok = DeleteService(svc);
                let err = GetLastError();
                CloseServiceHandle(svc);
                CloseServiceHandle(scm);
                if ok == 0 && err != ERROR_SERVICE_MARKED_FOR_DELETE {
                    return Err(format!("DeleteService failed: error {}", err));
                }
            } else {
                let err = GetLastError();
                CloseServiceHandle(scm);
                if err != ERROR_SERVICE_DOES_NOT_EXIST {
                    return Err(format!(
                        "OpenServiceW('{}') failed: error {}",
                        service_name, err
                    ));
                }
            }
        }

        let target_data_dir = explicit_data_dir
            .map(|p| p.to_path_buf())
            .or_else(account::installed_data_path);
        let mut purge_failed = false;
        if purge_data {
            if let Some(ref dir) = target_data_dir {
                if let Err(e) = purge_known_data_files(dir) {
                    eprintln!(
                        "Installed data could not be fully deleted ({}); continuing program removal.",
                        e
                    );
                    purge_failed = true;
                }
            }
        }

        let install_dir = default_install_dir();
        let mut restart_required = false;
        for name in [
            UNINSTALL_SCRIPT_FILE,
            "wsl-bridge.exe",
            "dropbear-win-x64.exe",
            "dropbear-win-x86.exe",
            INSTALLED_MARKER_FILE,
        ].into_iter().chain(CLI_SHIM_EXES.iter().copied()).chain(CLI_SHIM_CMDS.iter().map(|(name, _)| *name)) {
            let p = install_dir.join(name);
            let _ = remove_installed_file(&p, &mut restart_required);
        }
        if let Ok(cur_exe) = std::env::current_exe() {
            if let Some(dir) = cur_exe.parent() {
                if paths_equivalent(dir, &install_dir) {
                    let _ = remove_installed_file(&cur_exe, &mut restart_required);
                }
            }
        }
        if install_dir.is_dir() && fs::remove_dir(&install_dir).is_err() {
            let dir_w = to_wide(&install_dir.to_string_lossy());
            if unsafe {
                MoveFileExW(dir_w.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT)
            } != 0
            {
                restart_required = true;
            }
        }

        let data_desc = target_data_dir
            .as_ref()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        println!(
            "{} uninstalled. Data {}: {}",
            service_name,
            if purge_data {
                if purge_failed {
                    "partly removed"
                } else {
                    "removed"
                }
            } else {
                "preserved"
            },
            data_desc
        );
        if restart_required {
            println!("Restart Windows to finish removing in-use files.");
        }

        if purge_failed {
            Err("Installed data could not be fully removed".to_string())
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
pub use win_scm::{
    is_current_process_admin,install_service, run_cleanup_portable, run_service, uninstall_service};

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
            elevated_relaunch: false,
        };
        let p = build_service_binary_path(
            Path::new(r"C:\Program Files\DropbearWin\dropbear-win-x64.exe"),
            &opts,
        );
        assert_eq!(
            p,
            r#""C:\Program Files\DropbearWin\dropbear-win-x64.exe" "--service" "DropbearWin""#
        );

        let opts2 = InstallOptions {
            service_name: "DropbearCustom".to_string(),
            port: 2222,
            bind_addr: "127.0.0.1".to_string(),
            data_dir: Some(PathBuf::from(r"C:\Data\DB")),
            elevated_relaunch: false,
        };
        let p2 = build_service_binary_path(
            Path::new(r"C:\Program Files\DropbearWin\dropbear-win-x64.exe"),
            &opts2,
        );
        assert!(p2.contains(r#""--service" "DropbearCustom""#));
        assert!(p2.contains(r#""--port" "2222""#));
        assert!(p2.contains(r#""--bind" "127.0.0.1""#));
        assert!(p2.contains(r#""--data-dir" "C:\Data\DB""#));

        let inst = default_install_dir();
        let inst_s = inst.to_string_lossy();
        assert!(
            inst_s.ends_with(r":\Program Files\DropbearWin") || inst_s.ends_with("DropbearWin"),
            "unexpected install dir: {}",
            inst_s
        );
        assert!(!inst_s.contains("C:Program"), "drive-relative path bug: {}", inst_s);

        let cmd = build_uninstall_cmd("dropbear-win-x64.exe", DEFAULT_SERVICE_NAME);
        assert!(cmd.contains(r#""%~dp0dropbear-win-x64.exe" --uninstall %*"#));

        assert!(parse_yes_no("y"));
        assert!(parse_yes_no("  Yes\n"));
        assert!(!parse_yes_no("n"));
        assert!(!parse_yes_no(""));

        assert!(prompt_text_for_state(ServiceInstallState::ReplacingOther, "DropbearWin")
            .contains("points to another program"));
        assert!(prompt_text_for_state(ServiceInstallState::UpgradingManaged, "DropbearWin")
            .contains("Continue with the upgrade"));
        assert!(prompt_text_for_state(ServiceInstallState::MigratingCurrent, "DropbearWin")
            .contains("not a managed installation"));
    }

    #[test]
    fn test_strict_migrate_conflict_and_purge() {
        let base = std::env::temp_dir().join(format!("db-svc-mig-{}", std::process::id()));
        let src = base.join("src");
        let dst = base.join("dst");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("account.conf"), b"u\nh1\n").unwrap();
        fs::write(src.join("authorized_keys"), b"ssh-ed25519 AAAA\n").unwrap();
        fs::write(src.join("unrelated.txt"), b"keep").unwrap();
        fs::write(src.join("hostkey_ed25519"), b"historical file").unwrap();

        // 1. Fresh migration succeeds and copies only known files
        let created = migrate_data_files_strict(&src, &dst).unwrap();
        assert_eq!(created.len(), 2);
        assert!(dst.join("account.conf").is_file());
        assert!(dst.join("authorized_keys").is_file());
        assert!(!dst.join("unrelated.txt").is_file());
        assert!(!dst.join("hostkey_ed25519").exists());

        // 2. Identical bytes on second run succeeds with 0 new files
        assert_eq!(migrate_data_files_strict(&src, &dst).unwrap().len(), 0);

        // 3. Different bytes in target aborts with conflict error and preserves both
        fs::write(src.join("account.conf"), b"u\nh2_different\n").unwrap();
        let err = migrate_data_files_strict(&src, &dst).unwrap_err();
        assert!(err.contains("differs from the portable copy"), "err={}", err);
        assert_eq!(fs::read(dst.join("account.conf")).unwrap(), b"u\nh1\n");

        // 4. Purge removes known files (including sealed RDP profile.dpapi & session states) cleanly
        fs::write(dst.join("hostkey_ed25519"), b"historical file").unwrap();
        fs::create_dir_all(dst.join("rdp")).unwrap();
        fs::write(dst.join("rdp").join("profile.dpapi"), b"sealed-dpapi-blob").unwrap();
        fs::write(dst.join("rdp").join("session-zcode.json"), b"{}").unwrap();
        let purged = purge_known_data_files(&dst).unwrap();
        assert_eq!(purged, 5);
        assert!(!dst.exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn shims_follow_published_executable_not_its_backup() {
        let dir = std::env::temp_dir().join(format!("db-shims-{:016x}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        let installed = dir.join("dropbear-win-x64.exe");
        let prev = dir.join("dropbear-win-x64.exe.prev");
        fs::write(&installed, b"legacy").unwrap();
        ensure_cli_shims_in_dir(&dir, &installed).unwrap();
        fs::rename(&installed, &prev).unwrap();
        fs::write(&installed, b"current").unwrap();
        ensure_cli_shims_in_dir(&dir, &installed).unwrap();
        ensure_cli_shims_in_dir(&dir, &installed).unwrap();
        fs::write(&installed, b"updated in-place").unwrap();
        for name in CLI_SHIM_EXES {
            assert_eq!(fs::read(dir.join(name)).unwrap(), b"updated in-place");
        }
        for (name, arg) in CLI_SHIM_CMDS {
            let cmd = fs::read_to_string(dir.join(name)).unwrap();
            assert!(cmd.contains(&format!("\"%~dp0dropbear-win-x64.exe\" {} %*", arg)));
        }
        assert_eq!(fs::read(&prev).unwrap(), b"legacy");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_previous_hook_keeps_existing_config() {
        let dir = std::env::temp_dir().join(format!("db-config-{:016x}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        let path = codex_profile_config(&dir);
        assert_eq!(path.as_os_str(), dir.join(".codex").join("config.toml").as_os_str());
        fs::create_dir(path.parent().unwrap()).unwrap();
        let invalid = r#"notify = ["cua-amiya-helper.exe", "turn-ended", "--previous-notify", "invalid json"]"#;
        fs::write(&path, invalid).unwrap();
        assert!(sanitize_codex_config_file(&path).unwrap_err().contains("invalid --previous-notify JSON"));
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn test_sanitize_codex_config_exponential_notify_and_preserve_inner() {
        let helper = r"C:\Users\Amamiya\Dev-ws\repos\DropbearWin\vendor\cua\cua-amiya-helper.exe";
        let mut cur: Vec<String> = Vec::new();
        for _ in 0..12 {
            if cur.is_empty() {
                cur = vec![helper.to_string(), "turn-ended".to_string()];
            } else {
                let prev = serde_json::to_string(&cur).unwrap();
                cur = vec![
                    helper.to_string(),
                    "turn-ended".to_string(),
                    "--previous-notify".to_string(),
                    prev,
                ];
            }
        }
        let outer_prev = cur[3].clone();
        let polluted = format!(
            "model = \"gpt-6.2-sol\"\nnotify = ['{}', \"turn-ended\", \"--previous-notify\", '{}']\n\n[mcp_servers.dropbear_win]\nargs = [\"--mcp\"]\n",
            helper, outer_prev
        );
        assert!(polluted.len() > 40_000, "expected exponential bloat, got {}", polluted.len());
        let (cleaned, depth) = sanitize_codex_config_toml_str(&polluted).unwrap().unwrap();
        assert_eq!(depth, 12);
        assert!(!cleaned.contains("cua-amiya-helper"));
        assert!(!cleaned.contains("notify ="));
        assert!(cleaned.contains("model = \"gpt-6.2-sol\""));
        assert!(cleaned.contains("[mcp_servers.dropbear_win]"));
        assert!(sanitize_codex_config_toml_str(&cleaned).unwrap().is_none());

        // Also preserve genuine user inner hook when present
        let user_hook = vec!["C:\\Tools\\my-hook.exe".to_string(), "--done".to_string()];
        let wrapped1 = serde_json::to_string(&user_hook).unwrap();
        let wrapped2 = serde_json::to_string(&vec![
            helper.to_string(),
            "turn-ended".to_string(),
            "--previous-notify".to_string(),
            wrapped1,
        ])
        .unwrap();
        let with_inner = format!(
            "model = \"o3\"\nnotify = ['{}', \"turn-ended\", \"--previous-notify\", '{}']\n",
            helper, wrapped2
        );
        let (cleaned2, depth2) = sanitize_codex_config_toml_str(&with_inner).unwrap().unwrap();
        assert_eq!(depth2, 2);
        let doc: toml_edit::DocumentMut = cleaned2.parse().unwrap();
        let actual = doc["notify"].as_array().unwrap().iter()
            .map(|item| item.as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(actual, user_hook);
    }
}
