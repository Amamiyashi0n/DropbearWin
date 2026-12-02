#[cfg(windows)]
use serde_json::Value;
use std::env;
use std::fs;
#[cfg(windows)]
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
const WSL_SHARED_DIR: &str = r"C:\ProgramData\wsl-bridge";
#[cfg(windows)]
const WSL_OWNER_CACHE: &str = r"C:\ProgramData\wsl-bridge\wsl-owner.conf";
#[cfg(windows)]
const WSL_BROKER_JSON: &str = r"C:\ProgramData\wsl-bridge\broker.json";

#[cfg(has_embedded_wsl_bridge)]
const EMBEDDED_WSL_BRIDGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wsl-bridge-embedded.bin"));

#[cfg(not(has_embedded_wsl_bridge))]
const EMBEDDED_WSL_BRIDGE: &[u8] = &[];

#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct WslHostInfo {
    pub available: bool,
    pub running_as_system: bool,
    pub distro: String,
    pub default_uid: u32,
    pub owner_sid: String,
    pub owner_domain: String,
    pub owner_user: String,
}

pub fn has_embedded() -> bool {
    !EMBEDDED_WSL_BRIDGE.is_empty()
}

fn write_embedded_if_changed(target: &Path) -> Result<(), String> {
    if EMBEDDED_WSL_BRIDGE.is_empty() {
        return Err("no embedded wsl-bridge.exe in this binary".to_string());
    }
    if let Ok(existing) = fs::read(target) {
        if existing == EMBEDDED_WSL_BRIDGE {
            return Ok(());
        }
    }
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = target.with_extension(format!("exe.tmp-{}", std::process::id()));
    fs::write(&tmp, EMBEDDED_WSL_BRIDGE)
        .map_err(|e| format!("failed to write {}: {}", tmp.display(), e))?;
    if fs::rename(&tmp, target).is_err() {
        let _ = fs::remove_file(target);
        fs::rename(&tmp, target).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("failed to replace {}: {}", target.display(), e)
        })?;
    }
    Ok(())
}

pub fn extract_to_dir(dir: &Path, also_shims: bool) -> Result<PathBuf, String> {
    if !has_embedded() {
        return Err("embedded wsl-bridge.exe is not present in this build".to_string());
    }
    fs::create_dir_all(dir)
        .map_err(|e| format!("failed to create directory {}: {}", dir.display(), e))?;
    let main_exe = dir.join("wsl-bridge.exe");
    write_embedded_if_changed(&main_exe)?;
    if also_shims {
        for shim in ["bash.exe", "sh.exe"] {
            let p = dir.join(shim);
            let _ = write_embedded_if_changed(&p);
        }
    }
    Ok(main_exe)
}

#[cfg(not(windows))]
pub fn resolve_executable() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
pub fn resolve_executable() -> Option<PathBuf> {
    // 1. Auto-extract beside current DropbearWin executable when embedded
    if has_embedded() {
        if let Ok(exe) = env::current_exe() {
            if let Some(dir) = exe.parent() {
                let beside = dir.join("wsl-bridge.exe");
                if write_embedded_if_changed(&beside).is_ok() && beside.is_file() {
                    return Some(beside);
                }
                if beside.is_file() {
                    return Some(beside);
                }
            }
        }
        // Fallback extract to C:\ProgramData\wsl-bridge\wsl-bridge.exe
        let shared = PathBuf::from(WSL_SHARED_DIR).join("wsl-bridge.exe");
        if write_embedded_if_changed(&shared).is_ok() && shared.is_file() {
            return Some(shared);
        }
    }

    // 2. Adjacent to current exe
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("wsl-bridge.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    // 3. Standard install locations
    for fixed in [
        r"C:\Program Files\DropbearWin\wsl-bridge.exe",
        r"C:\Program Files\wsl-bridge\wsl-bridge.exe",
        r"C:\ProgramData\wsl-bridge\wsl-bridge.exe",
    ] {
        let p = PathBuf::from(fixed);
        if p.is_file() {
            return Some(p);
        }
    }

    // 4. PATH lookup
    for dir in crate::sysinfo::live_path().split(';') {
        let d = dir.trim();
        if d.is_empty() {
            continue;
        }
        let cand = Path::new(d).join("wsl-bridge.exe");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[cfg(windows)]
pub fn broker_is_reachable() -> bool {
    let text = match fs::read_to_string(WSL_BROKER_JSON) {
        Ok(t) => t,
        Err(_) => return false,
    };
    let val: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let port = match val.get("port").and_then(|v| v.as_u64()) {
        Some(p) if p > 0 && p <= 65535 => p as u16,
        _ => return false,
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

#[cfg(windows)]
fn save_owner_cache(info: &WslHostInfo) {
    let _ = fs::create_dir_all(WSL_SHARED_DIR);
    let content = format!(
        "DISTRO={}\nUID={}\nSID={}\nDOMAIN={}\nUSER={}\n",
        info.distro, info.default_uid, info.owner_sid, info.owner_domain, info.owner_user
    );
    let _ = fs::write(WSL_OWNER_CACHE, content.as_bytes());
}

#[cfg(windows)]
fn load_owner_cache(info: &mut WslHostInfo) -> bool {
    let text = match fs::read_to_string(WSL_OWNER_CACHE) {
        Ok(t) => t,
        Err(_) => return false,
    };
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim();
            match k.trim() {
                "DISTRO" => info.distro = val.to_string(),
                "UID" => info.default_uid = val.parse().unwrap_or(0),
                "SID" => info.owner_sid = val.to_string(),
                "DOMAIN" => info.owner_domain = val.to_string(),
                "USER" => info.owner_user = val.to_string(),
                _ => {}
            }
        }
    }
    if !info.distro.is_empty() && !info.owner_user.is_empty() {
        info.available = true;
        true
    } else {
        false
    }
}

pub fn is_available() -> bool {
    if !has_embedded() && resolve_executable().is_none() {
        return false;
    }
    probe_host().available
}

pub fn distro_name() -> String {
    #[cfg(windows)]
    if let Ok(text) = fs::read_to_string(WSL_BROKER_JSON) {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(d) = v.get("distro").and_then(|x| x.as_str()) {
                if !d.is_empty() {
                    return d.to_string();
                }
            }
        }
    }
    let info = probe_host();
    if info.available && !info.distro.is_empty() {
        return info.distro;
    }
    env::var("WSL_BRIDGE_DISTRO").unwrap_or_else(|_| "Debian".to_string())
}

/// Handle local `--wsl-bridge ...` CLI invocations.
pub fn run_wsl_bridge_cli(cli_args: &[String]) -> i32 {
    if let Some(first) = cli_args.first().map(|s| s.as_str()) {
        if first == "--extract" || first == "--install-shims" {
            let also_shims = first == "--install-shims";
            let target_dir = if cli_args.len() >= 2 {
                PathBuf::from(&cli_args[1])
            } else {
                env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\DropbearWin"))
            };
            match extract_to_dir(&target_dir, also_shims) {
                Ok(p) => {
                    println!(
                        "Extracted wsl-bridge.exe{} to {}",
                        if also_shims { " + bash.exe/sh.exe shims" } else { "" },
                        p.display()
                    );
                    return 0;
                }
                Err(e) => {
                    eprintln!("--wsl-bridge {}: {}", first, e);
                    return 1;
                }
            }
        }
    }

    let exe = match resolve_executable() {
        Some(p) => p,
        None => {
            eprintln!("wsl-bridge.exe not found (not embedded and not on disk)");
            return 1;
        }
    };
    match Command::new(&exe).args(cli_args).status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("failed to run {}: {}", exe.display(), e);
            1
        }
    }
}

pub struct WslSupervisor {
    stop_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WslSupervisor {
    pub fn start() -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let handle = thread::Builder::new()
            .name("wsl-bridge-supervisor".to_string())
            .spawn(move || supervisor_loop(stop_clone))
            .ok();
        Self { stop_flag, handle }
    }

    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WslSupervisor {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(windows)]
fn sleep_interruptible(stop_flag: &AtomicBool, total: Duration) {
    let start = Instant::now();
    while !stop_flag.load(Ordering::Acquire) && start.elapsed() < total {
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(not(windows))]
pub fn probe_host() -> WslHostInfo {
    WslHostInfo::default()
}

#[cfg(not(windows))]
fn supervisor_loop(_stop_flag: Arc<AtomicBool>) {}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::{c_void, OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{
        CloseHandle, FreeLibrary, GetLastError, LocalFree, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE, LUID,
    };
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, DuplicateTokenEx, GetSecurityDescriptorDacl, LookupAccountSidW,
        LookupPrivilegeValueW, SetTokenInformation, SecurityImpersonation, TokenPrimary,
        TokenSessionId, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES,
        PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_ALL_ACCESS, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Environment::{
        CreateEnvironmentBlock, DestroyEnvironmentBlock,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegLoadKeyW, RegOpenKeyExW, RegQueryValueExW, RegUnLoadKeyW,
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, KEY_READ, REG_DWORD,
        REG_EXPAND_SZ, REG_SZ,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSActive, WTSConnected, WTSEnumerateSessionsW, WTSFreeMemory,
        WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName, WTS_CURRENT_SERVER_HANDLE,
        WTS_SESSION_INFOW,
    };
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, StartServiceW,
        SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
        SERVICE_START_PENDING, SERVICE_STATUS,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, CreateProcessW, GetCurrentProcess, OpenProcessToken,
        TerminateProcess, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        CREATE_UNICODE_ENVIRONMENT, HIGH_PRIORITY_CLASS, PROCESS_INFORMATION,
        STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOW,
    };

    const WAIT_OBJECT_0: u32 = 0;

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
        let slice = std::slice::from_raw_parts(ptr, len);
        OsString::from_wide(slice).to_string_lossy().into_owned()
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

    fn is_current_process_system() -> bool {
        let sec = crate::sysinfo::runtime_security();
        sec.session_id == 0
            && (sec.windows_user.ends_with('$')
                || sec.windows_user.to_ascii_uppercase().contains("SYSTEM"))
    }

    unsafe fn enable_privilege(priv_name: &str) {
        let mut tok: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut tok,
        ) == 0
        {
            return;
        }
        let priv_w = to_wide(priv_name);
        let mut luid = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        if LookupPrivilegeValueW(std::ptr::null(), priv_w.as_ptr(), &mut luid) != 0 {
            let tp = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: SE_PRIVILEGE_ENABLED,
                }],
            };
            AdjustTokenPrivileges(tok, 0, &tp, 0, std::ptr::null_mut(), std::ptr::null_mut());
        }
        CloseHandle(tok);
    }

    unsafe fn read_reg_string(hkey: HKEY, name: &str) -> Option<(String, u32)> {
        let name_w = to_wide(name);
        let mut rtype: u32 = 0;
        let mut cb: u32 = 0;
        if RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            std::ptr::null_mut(),
            &mut cb,
        ) != 0
            || cb == 0
            || (rtype != REG_SZ && rtype != REG_EXPAND_SZ)
        {
            return None;
        }
        let mut buf = vec![0u16; (cb as usize + 1) / 2];
        if RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            buf.as_mut_ptr() as *mut u8,
            &mut cb,
        ) != 0
        {
            return None;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let s = OsString::from_wide(&buf).to_string_lossy().into_owned();
        if s.is_empty() {
            None
        } else {
            Some((s, rtype))
        }
    }

    unsafe fn read_reg_dword(hkey: HKEY, name: &str) -> Option<u32> {
        let name_w = to_wide(name);
        let mut rtype: u32 = 0;
        let mut val: u32 = 0;
        let mut cb: u32 = std::mem::size_of::<u32>() as u32;
        if RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            &mut val as *mut u32 as *mut u8,
            &mut cb,
        ) == 0
            && rtype == REG_DWORD
        {
            Some(val)
        } else {
            None
        }
    }

    unsafe fn read_lxss_key(root: HKEY, subpath: &str) -> Option<(String, u32)> {
        let sub_w = to_wide(subpath);
        let mut lxss: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut lxss) != 0 {
            return None;
        }

        // 1. Try DefaultDistribution
        if let Some((def_guid, _)) = read_reg_string(lxss, "DefaultDistribution") {
            let guid_w = to_wide(&def_guid);
            let mut dk: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(lxss, guid_w.as_ptr(), 0, KEY_READ, &mut dk) == 0 {
                let dname = read_reg_string(dk, "DistributionName").map(|(s, _)| s);
                let uid = read_reg_dword(dk, "DefaultUid").unwrap_or(0);
                RegCloseKey(dk);
                if let Some(name) = dname {
                    RegCloseKey(lxss);
                    return Some((name, uid));
                }
            }
        }

        // 2. Fallback: first subkey with DistributionName
        let mut idx: u32 = 0;
        loop {
            let mut sub_buf = [0u16; 128];
            let mut sub_len = sub_buf.len() as u32;
            if RegEnumKeyExW(
                lxss,
                idx,
                sub_buf.as_mut_ptr(),
                &mut sub_len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) != 0
            {
                break;
            }
            idx += 1;
            let mut dk: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(lxss, sub_buf.as_ptr(), 0, KEY_READ, &mut dk) == 0 {
                let dname = read_reg_string(dk, "DistributionName").map(|(s, _)| s);
                let uid = read_reg_dword(dk, "DefaultUid").unwrap_or(0);
                RegCloseKey(dk);
                if let Some(name) = dname {
                    RegCloseKey(lxss);
                    return Some((name, uid));
                }
            }
        }

        RegCloseKey(lxss);
        None
    }

    unsafe fn sid_string_to_account(sid_str: &str) -> Option<(String, String)> {
        type ConvSidFn = unsafe extern "system" fn(*const u16, *mut *mut c_void) -> i32;
        let adv_w = to_wide("advapi32.dll");
        let adv = GetModuleHandleW(adv_w.as_ptr());
        if adv.is_null() {
            return None;
        }
        let sym = GetProcAddress(adv, b"ConvertStringSidToSidW\0".as_ptr())?;
        let conv_sid: ConvSidFn = std::mem::transmute(sym);
        let sid_w = to_wide(sid_str);
        let mut psid: *mut c_void = std::ptr::null_mut();
        if conv_sid(sid_w.as_ptr(), &mut psid) == 0 || psid.is_null() {
            return None;
        }
        let mut user_buf = [0u16; 256];
        let mut dom_buf = [0u16; 256];
        let mut ulen = user_buf.len() as u32;
        let mut dlen = dom_buf.len() as u32;
        let mut use_kind: i32 = 0;
        let ok = LookupAccountSidW(
            std::ptr::null(),
            psid,
            user_buf.as_mut_ptr(),
            &mut ulen,
            dom_buf.as_mut_ptr(),
            &mut dlen,
            &mut use_kind,
        );
        LocalFree(psid as _);
        if ok == 0 {
            return None;
        }
        let user = OsString::from_wide(&user_buf[..ulen as usize])
            .to_string_lossy()
            .into_owned();
        let dom = OsString::from_wide(&dom_buf[..dlen as usize])
            .to_string_lossy()
            .into_owned();
        Some((dom, user))
    }

    pub fn probe_host() -> WslHostInfo {
        let mut info = WslHostInfo {
            running_as_system: is_current_process_system(),
            ..Default::default()
        };
        if !Path::new(r"C:\Windows\System32\wsl.exe").is_file() {
            return info;
        }

        unsafe {
            // 1. Check HKCU when running as a regular user
            if !info.running_as_system {
                if let Some((distro, uid)) =
                    read_lxss_key(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Lxss")
                {
                    info.distro = distro;
                    info.default_uid = uid;
                    info.owner_user = env::var("USERNAME").unwrap_or_default();
                    info.owner_domain = env::var("USERDOMAIN").unwrap_or_default();
                    info.available = true;
                    return info;
                }
            }

            // 2. Scan loaded HKEY_USERS hives
            let mut idx: u32 = 0;
            loop {
                let mut sid_buf = [0u16; 128];
                let mut sid_len = sid_buf.len() as u32;
                if RegEnumKeyExW(
                    HKEY_USERS,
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
                if !sid_str.starts_with("S-1-5-21-") || sid_str.contains("_Classes") {
                    continue;
                }
                let lxss_path = format!(r"{}\Software\Microsoft\Windows\CurrentVersion\Lxss", sid_str);
                if let Some((distro, uid)) = read_lxss_key(HKEY_USERS, &lxss_path) {
                    info.distro = distro;
                    info.default_uid = uid;
                    info.owner_sid = sid_str.clone();
                    if let Some((dom, usr)) = sid_string_to_account(&sid_str) {
                        info.owner_domain = dom;
                        info.owner_user = usr;
                    }
                    info.available = true;
                    save_owner_cache(&info);
                    return info;
                }
            }

            // 3. Cold-boot cache check
            if load_owner_cache(&mut info) {
                return info;
            }

            // 4. Cold-boot unloaded NTUSER.DAT hive probe via ProfileList (SYSTEM only)
            if info.running_as_system {
                enable_privilege("SeBackupPrivilege");
                enable_privilege("SeRestorePrivilege");
                let plist_w = to_wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList");
                let mut plist: HKEY = std::ptr::null_mut();
                if RegOpenKeyExW(HKEY_LOCAL_MACHINE, plist_w.as_ptr(), 0, KEY_READ, &mut plist) == 0
                {
                    let mut pidx: u32 = 0;
                    loop {
                        let mut sid_buf = [0u16; 128];
                        let mut sid_len = sid_buf.len() as u32;
                        if RegEnumKeyExW(
                            plist,
                            pidx,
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
                        pidx += 1;
                        let sid_str = OsString::from_wide(&sid_buf[..sid_len as usize])
                            .to_string_lossy()
                            .into_owned();
                        if !sid_str.starts_with("S-1-5-21-") {
                            continue;
                        }
                        let mut pk: HKEY = std::ptr::null_mut();
                        if RegOpenKeyExW(plist, sid_buf.as_ptr(), 0, KEY_READ, &mut pk) == 0 {
                            let img_opt = read_reg_string(pk, "ProfileImagePath").map(|(s, rt)| {
                                if rt == REG_EXPAND_SZ {
                                    expand_env_vars(&s)
                                } else {
                                    s
                                }
                            });
                            RegCloseKey(pk);
                            if let Some(img) = img_opt {
                                let ntuser = Path::new(&img).join("NTUSER.DAT");
                                if ntuser.is_file() {
                                    let tmp_hive = "DropbearWslProbeTmp";
                                    let tmp_w = to_wide(tmp_hive);
                                    let ntuser_w = to_wide(&ntuser.to_string_lossy());
                                    if RegLoadKeyW(HKEY_USERS, tmp_w.as_ptr(), ntuser_w.as_ptr())
                                        == 0
                                    {
                                        let lxss_path = format!(
                                            r"{}\Software\Microsoft\Windows\CurrentVersion\Lxss",
                                            tmp_hive
                                        );
                                        let hit = read_lxss_key(HKEY_USERS, &lxss_path);
                                        RegUnLoadKeyW(HKEY_USERS, tmp_w.as_ptr());
                                        if let Some((distro, uid)) = hit {
                                            info.distro = distro;
                                            info.default_uid = uid;
                                            info.owner_sid = sid_str.clone();
                                            if let Some((dom, usr)) = sid_string_to_account(&sid_str)
                                            {
                                                info.owner_domain = dom;
                                                info.owner_user = usr;
                                            }
                                            info.available = true;
                                            save_owner_cache(&info);
                                            RegCloseKey(plist);
                                            return info;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    RegCloseKey(plist);
                }
            }
        }

        info
    }

    unsafe fn ensure_shared_dir_acl(owner_sid: &str) {
        let _ = fs::create_dir_all(Path::new(WSL_SHARED_DIR).join("tmp"));
        if owner_sid.is_empty() {
            return;
        }
        type ConvSddlFn = unsafe extern "system" fn(
            *const u16,
            u32,
            *mut *mut c_void,
            *mut u32,
        ) -> i32;
        type SetNamedSecFn = unsafe extern "system" fn(
            *mut u16,
            u32,
            u32,
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> u32;

        let adv_w = to_wide("advapi32.dll");
        let adv = GetModuleHandleW(adv_w.as_ptr());
        if adv.is_null() {
            return;
        }
        let s1 = GetProcAddress(
            adv,
            b"ConvertStringSecurityDescriptorToSecurityDescriptorW\0".as_ptr(),
        );
        let s2 = GetProcAddress(adv, b"SetNamedSecurityInfoW\0".as_ptr());
        let (Some(s1), Some(s2)) = (s1, s2) else {
            return;
        };
        let conv_sddl: ConvSddlFn = std::mem::transmute(s1);
        let set_sec: SetNamedSecFn = std::mem::transmute(s2);

        let sddl = format!(
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{})",
            owner_sid
        );
        let sddl_w = to_wide(&sddl);
        let mut sd: *mut c_void = std::ptr::null_mut();
        if conv_sddl(sddl_w.as_ptr(), 1, &mut sd, std::ptr::null_mut()) != 0 && !sd.is_null() {
            let mut dacl_present: i32 = 0;
            let mut dacl_defaulted: i32 = 0;
            let mut dacl = std::ptr::null_mut();
            if GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl, &mut dacl_defaulted) != 0
                && dacl_present != 0
                && !dacl.is_null()
            {
                let mut dir_w = to_wide(WSL_SHARED_DIR);
                set_sec(
                    dir_w.as_mut_ptr(),
                    1, // SE_FILE_OBJECT
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    dacl as *mut c_void,
                    std::ptr::null_mut(),
                );
            }
            LocalFree(sd as _);
        }
    }

    unsafe fn ensure_lxss_service() {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return;
        }
        let name_w = to_wide("LxssManager");
        let svc = OpenServiceW(
            scm,
            name_w.as_ptr(),
            SERVICE_QUERY_STATUS | SERVICE_START,
        );
        if !svc.is_null() {
            let mut st: SERVICE_STATUS = std::mem::zeroed();
            if QueryServiceStatus(svc, &mut st) != 0
                && st.dwCurrentState != SERVICE_RUNNING
                && st.dwCurrentState != SERVICE_START_PENDING
            {
                let _ = StartServiceW(svc, 0, std::ptr::null());
            }
            CloseServiceHandle(svc);
        }
        CloseServiceHandle(scm);
    }

    unsafe fn acquire_wts_token(owner_user: &str) -> Option<HANDLE> {
        if owner_user.is_empty() {
            return None;
        }
        let mut sessions_ptr: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        if WTSEnumerateSessionsW(
            WTS_CURRENT_SERVER_HANDLE,
            0,
            1,
            &mut sessions_ptr,
            &mut count,
        ) == 0
            || sessions_ptr.is_null()
        {
            return None;
        }
        let mut chosen: Option<u32> = None;
        let mut fallback: Option<u32> = None;
        let slice = std::slice::from_raw_parts(sessions_ptr, count as usize);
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
            if uname.eq_ignore_ascii_case(owner_user) {
                if s.State == WTSActive || s.State == WTSConnected {
                    chosen = Some(s.SessionId);
                    break;
                }
                if fallback.is_none() {
                    fallback = Some(s.SessionId);
                }
            }
        }
        WTSFreeMemory(sessions_ptr as *mut c_void);

        let sid = chosen.or(fallback)?;
        let mut tok: HANDLE = std::ptr::null_mut();
        if WTSQueryUserToken(sid, &mut tok) != 0 && !tok.is_null() {
            Some(tok)
        } else {
            None
        }
    }

    #[repr(C)]
    struct LsaString {
        length: u16,
        maximum_length: u16,
        buffer: *const u8,
    }

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[repr(C)]
    struct TokenSource {
        source_name: [u8; 8],
        source_identifier: LUID,
    }

    #[repr(C)]
    struct Msv10S4uLogon {
        message_type: u32,
        flags: u32,
        user_principal_name: UnicodeString,
        domain_name: UnicodeString,
    }

    #[repr(C)]
    struct ProfileInfoW {
        dw_size: u32,
        dw_flags: u32,
        lp_user_name: *mut u16,
        lp_profile_path: *mut u16,
        lp_default_path: *mut u16,
        lp_server_name: *mut u16,
        lp_policy_path: *mut u16,
        h_profile: HANDLE,
    }

    unsafe fn acquire_s4u_token(owner_user: &str, owner_domain: &str) -> Option<HANDLE> {
        if owner_user.is_empty() {
            return None;
        }
        enable_privilege("SeTcbPrivilege");
        let sec_w = to_wide("secur32.dll");
        let sec = LoadLibraryExW(sec_w.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
        if sec.is_null() {
            return None;
        }

        type LsaRegFn = unsafe extern "system" fn(*const LsaString, *mut HANDLE, *mut u32) -> i32;
        type LsaConnFn = unsafe extern "system" fn(*mut HANDLE) -> i32;
        type LsaLookupFn = unsafe extern "system" fn(HANDLE, *const LsaString, *mut u32) -> i32;
        type LsaLogonFn = unsafe extern "system" fn(
            HANDLE,
            *const LsaString,
            u32,
            u32,
            *const c_void,
            u32,
            *const c_void,
            *const TokenSource,
            *mut *mut c_void,
            *mut u32,
            *mut LUID,
            *mut HANDLE,
            *mut c_void,
            *mut i32,
        ) -> i32;
        type LsaFreeFn = unsafe extern "system" fn(*mut c_void) -> i32;
        type LsaDeregFn = unsafe extern "system" fn(HANDLE) -> i32;

        let f_reg = GetProcAddress(sec, b"LsaRegisterLogonProcess\0".as_ptr());
        let f_conn = GetProcAddress(sec, b"LsaConnectUntrusted\0".as_ptr());
        let f_look = GetProcAddress(sec, b"LsaLookupAuthenticationPackage\0".as_ptr());
        let f_logon = GetProcAddress(sec, b"LsaLogonUser\0".as_ptr());
        let f_free = GetProcAddress(sec, b"LsaFreeReturnBuffer\0".as_ptr());
        let f_dereg = GetProcAddress(sec, b"LsaDeregisterLogonProcess\0".as_ptr());

        let (Some(f_look), Some(f_logon), Some(f_free), Some(f_dereg)) =
            (f_look, f_logon, f_free, f_dereg)
        else {
            FreeLibrary(sec);
            return None;
        };

        let lsa_lookup: LsaLookupFn = std::mem::transmute(f_look);
        let lsa_logon: LsaLogonFn = std::mem::transmute(f_logon);
        let lsa_free: LsaFreeFn = std::mem::transmute(f_free);
        let lsa_dereg: LsaDeregFn = std::mem::transmute(f_dereg);

        let mut lsa: HANDLE = std::ptr::null_mut();
        let mut mode: u32 = 0;
        let proc_bytes = b"DropbearWinWsl";
        let proc_name = LsaString {
            length: proc_bytes.len() as u16,
            maximum_length: proc_bytes.len() as u16,
            buffer: proc_bytes.as_ptr(),
        };
        let mut st = -1i32;
        if let Some(fr) = f_reg {
            let lsa_reg: LsaRegFn = std::mem::transmute(fr);
            st = lsa_reg(&proc_name, &mut lsa, &mut mode);
        }
        if st != 0 || lsa.is_null() {
            if let Some(fc) = f_conn {
                let lsa_conn: LsaConnFn = std::mem::transmute(fc);
                st = lsa_conn(&mut lsa);
            }
        }
        if st != 0 || lsa.is_null() {
            FreeLibrary(sec);
            return None;
        }

        let pkg_bytes = b"MICROSOFT_AUTHENTICATION_PACKAGE_V1_0";
        let pkg_name = LsaString {
            length: pkg_bytes.len() as u16,
            maximum_length: pkg_bytes.len() as u16,
            buffer: pkg_bytes.as_ptr(),
        };
        let mut pkg_id: u32 = 0;
        if lsa_lookup(lsa, &pkg_name, &mut pkg_id) != 0 {
            lsa_dereg(lsa);
            FreeLibrary(sec);
            return None;
        }

        let user_u16: Vec<u16> = OsStr::new(owner_user).encode_wide().collect();
        let dom_str = if owner_domain.is_empty() { "." } else { owner_domain };
        let dom_u16: Vec<u16> = OsStr::new(dom_str).encode_wide().collect();
        let ubytes = user_u16.len() * 2;
        let dbytes = dom_u16.len() * 2;
        let hdr_sz = std::mem::size_of::<Msv10S4uLogon>();
        let total_sz = hdr_sz + ubytes + dbytes;
        let mut buf = vec![0u8; total_sz];

        let uptr = buf.as_mut_ptr().add(hdr_sz) as *mut u16;
        let dptr = buf.as_mut_ptr().add(hdr_sz + ubytes) as *mut u16;
        std::ptr::copy_nonoverlapping(user_u16.as_ptr(), uptr, user_u16.len());
        std::ptr::copy_nonoverlapping(dom_u16.as_ptr(), dptr, dom_u16.len());

        let s4u = buf.as_mut_ptr() as *mut Msv10S4uLogon;
        (*s4u).message_type = 12; // MsV1_0S4ULogon
        (*s4u).flags = 0;
        (*s4u).user_principal_name = UnicodeString {
            length: ubytes as u16,
            maximum_length: ubytes as u16,
            buffer: uptr,
        };
        (*s4u).domain_name = UnicodeString {
            length: dbytes as u16,
            maximum_length: dbytes as u16,
            buffer: dptr,
        };

        let orig_bytes = b"Dropbear";
        let origin_name = LsaString {
            length: orig_bytes.len() as u16,
            maximum_length: orig_bytes.len() as u16,
            buffer: orig_bytes.as_ptr(),
        };
        let src = TokenSource {
            source_name: *b"DrpbrWsl",
            source_identifier: LUID {
                LowPart: 1,
                HighPart: 0,
            },
        };
        let mut prof_buf: *mut c_void = std::ptr::null_mut();
        let mut prof_len: u32 = 0;
        let mut logon_id = LUID {
            LowPart: 0,
            HighPart: 0,
        };
        let mut tok: HANDLE = std::ptr::null_mut();
        let mut quota = [0u8; 128];
        let mut sub_status: i32 = 0;

        let logon_st = lsa_logon(
            lsa,
            &origin_name,
            3, // Network (or 4 Batch) — S4U supports 3/4
            pkg_id,
            buf.as_ptr() as *const c_void,
            total_sz as u32,
            std::ptr::null(),
            &src,
            &mut prof_buf,
            &mut prof_len,
            &mut logon_id,
            &mut tok,
            quota.as_mut_ptr() as *mut c_void,
            &mut sub_status,
        );
        if !prof_buf.is_null() {
            lsa_free(prof_buf);
        }
        lsa_dereg(lsa);
        FreeLibrary(sec);

        if logon_st == 0 && !tok.is_null() {
            Some(tok)
        } else {
            None
        }
    }

    struct SpawnedDaemon {
        process: HANDLE,
        profile_token: Option<HANDLE>,
        profile_handle: Option<HANDLE>,
        mode: &'static str,
    }

    impl SpawnedDaemon {
        unsafe fn cleanup(self, terminate: bool) {
            if terminate && !self.process.is_null() {
                TerminateProcess(self.process, 0);
                WaitForSingleObject(self.process, 3000);
            }
            if !self.process.is_null() {
                CloseHandle(self.process);
            }
            if let (Some(tok), Some(prof)) = (self.profile_token, self.profile_handle) {
                type UnloadProfFn = unsafe extern "system" fn(HANDLE, HANDLE) -> i32;
                let ue_w = to_wide("userenv.dll");
                let ue = LoadLibraryExW(
                    ue_w.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if !ue.is_null() {
                    if let Some(sym) = GetProcAddress(ue, b"UnloadUserProfile\0".as_ptr()) {
                        let unload: UnloadProfFn = std::mem::transmute(sym);
                        unload(tok, prof);
                    }
                    FreeLibrary(ue);
                }
                CloseHandle(tok);
            } else if let Some(tok) = self.profile_token {
                CloseHandle(tok);
            }
        }
    }

    unsafe fn spawn_supervised_daemon(
        wsl_exe: &Path,
        info: &WslHostInfo,
    ) -> Option<SpawnedDaemon> {
        let cmdline = format!(
            "\"{}\" daemon --distro \"{}\" --user auto",
            wsl_exe.display(),
            info.distro
        );
        let exe_w = to_wide(&wsl_exe.to_string_lossy());
        let mut cmd_w = to_wide(&cmdline);

        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let nul_w = to_wide("NUL");
        let nul_h = CreateFileW(
            nul_w.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &mut sa,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );

        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW;
        si.wShowWindow = 0; // SW_HIDE
        si.hStdInput = nul_h;
        si.hStdOutput = nul_h;
        si.hStdError = nul_h;

        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();

        if !info.running_as_system {
            let ok = CreateProcessW(
                exe_w.as_ptr(),
                cmd_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                CREATE_NO_WINDOW | HIGH_PRIORITY_CLASS | CREATE_NEW_PROCESS_GROUP,
                std::ptr::null(),
                std::ptr::null(),
                &si,
                &mut pi,
            );
            if nul_h != INVALID_HANDLE_VALUE {
                CloseHandle(nul_h);
            }
            if ok == 0 {
                return None;
            }
            CloseHandle(pi.hThread);
            return Some(SpawnedDaemon {
                process: pi.hProcess,
                profile_token: None,
                profile_handle: None,
                mode: "UserDirect",
            });
        }

        // Running as NT AUTHORITY\SYSTEM: acquire owner token (WTS or S4U) and spawn in Session 0
        enable_privilege("SeAssignPrimaryTokenPrivilege");
        enable_privilege("SeIncreaseQuotaPrivilege");
        enable_privilege("SeImpersonatePrivilege");

        let mut profile_token: Option<HANDLE> = None;
        let mut profile_handle: Option<HANDLE> = None;
        let mode: &'static str;

        let tok = if let Some(t) = acquire_wts_token(&info.owner_user) {
            mode = "WTS-Session0";
            t
        } else if let Some(t) = acquire_s4u_token(&info.owner_user, &info.owner_domain) {
            mode = "S4U-NoLogon";
            // Load user profile so HKCU\Software\Microsoft\Windows\CurrentVersion\Lxss is accessible
            type LoadProfFn = unsafe extern "system" fn(HANDLE, *mut ProfileInfoW) -> i32;
            let ue_w = to_wide("userenv.dll");
            let ue = LoadLibraryExW(
                ue_w.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if !ue.is_null() {
                if let Some(sym) = GetProcAddress(ue, b"LoadUserProfileW\0".as_ptr()) {
                    let load_prof: LoadProfFn = std::mem::transmute(sym);
                    let mut user_w = to_wide(&info.owner_user);
                    let mut prof: ProfileInfoW = std::mem::zeroed();
                    prof.dw_size = std::mem::size_of::<ProfileInfoW>() as u32;
                    prof.dw_flags = 1; // PI_NOUI
                    prof.lp_user_name = user_w.as_mut_ptr();
                    if load_prof(t, &mut prof) != 0 && !prof.h_profile.is_null() {
                        profile_handle = Some(prof.h_profile);
                    }
                }
                FreeLibrary(ue);
            }
            t
        } else {
            if nul_h != INVALID_HANDLE_VALUE {
                CloseHandle(nul_h);
            }
            return None;
        };

        let mut prim: HANDLE = std::ptr::null_mut();
        let mut ok = 0i32;
        if DuplicateTokenEx(
            tok,
            TOKEN_ALL_ACCESS,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut prim,
        ) != 0
        {
            let zero_sess: u32 = 0;
            SetTokenInformation(
                prim,
                TokenSessionId,
                &zero_sess as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let mut env_block: *mut c_void = std::ptr::null_mut();
            let _ = CreateEnvironmentBlock(&mut env_block, prim, 0);
            let mut flags = CREATE_NO_WINDOW | HIGH_PRIORITY_CLASS | CREATE_NEW_PROCESS_GROUP;
            if !env_block.is_null() {
                flags |= CREATE_UNICODE_ENVIRONMENT;
            }
            ok = CreateProcessAsUserW(
                prim,
                exe_w.as_ptr(),
                cmd_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                env_block,
                std::ptr::null(),
                &si,
                &mut pi,
            );
            if !env_block.is_null() {
                DestroyEnvironmentBlock(env_block);
            }
            CloseHandle(prim);
        }

        if nul_h != INVALID_HANDLE_VALUE {
            CloseHandle(nul_h);
        }

        if ok == 0 {
            let err = GetLastError();
            eprintln!("[wsl-bridge] supervisor spawn ({}) failed: error {}", mode, err);
            CloseHandle(tok);
            return None;
        }

        if profile_handle.is_some() {
            profile_token = Some(tok);
        } else {
            CloseHandle(tok);
        }
        CloseHandle(pi.hThread);
        Some(SpawnedDaemon {
            process: pi.hProcess,
            profile_token,
            profile_handle,
            mode,
        })
    }

    pub fn supervisor_loop(stop_flag: Arc<AtomicBool>) {
        let info = probe_host();
        if !info.available {
            eprintln!("[wsl-bridge] auto-probe: no WSL distro found on this host; bridge inactive");
            return;
        }
        eprintln!(
            "[wsl-bridge] auto-probe: detected WSL distro='{}' owner='{}' (system={})",
            info.distro, info.owner_user, info.running_as_system
        );

        unsafe {
            ensure_shared_dir_acl(&info.owner_sid);
            ensure_lxss_service();
        }

        let wsl_exe = match resolve_executable() {
            Some(p) => p,
            None => {
                eprintln!("[wsl-bridge] supervisor: wsl-bridge.exe unavailable; skipping daemon");
                return;
            }
        };

        let mut backoff_sec: u64 = 1;
        while !stop_flag.load(Ordering::Acquire) {
            if broker_is_reachable() {
                sleep_interruptible(&stop_flag, Duration::from_secs(5));
                backoff_sec = 1;
                continue;
            }

            let started = Instant::now();
            let spawned = unsafe { spawn_supervised_daemon(&wsl_exe, &info) };
            match spawned {
                Some(daemon) => {
                    eprintln!(
                        "[wsl-bridge] supervisor: launched daemon mode={} distro='{}' exe='{}'",
                        daemon.mode,
                        info.distro,
                        wsl_exe.display()
                    );
                    let mut exited = false;
                    while !stop_flag.load(Ordering::Acquire) {
                        let w = unsafe { WaitForSingleObject(daemon.process, 250) };
                        if w == WAIT_OBJECT_0 {
                            exited = true;
                            break;
                        }
                    }
                    unsafe {
                        daemon.cleanup(!exited);
                    }
                    if stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    if started.elapsed() >= Duration::from_secs(30) {
                        backoff_sec = 1;
                    }
                    eprintln!(
                        "[wsl-bridge] supervisor: daemon exited after {}s; restarting in {}s",
                        started.elapsed().as_secs(),
                        backoff_sec
                    );
                }
                None => {
                    eprintln!(
                        "[wsl-bridge] supervisor: failed to launch daemon; retrying in {}s",
                        backoff_sec
                    );
                }
            }

            sleep_interruptible(&stop_flag, Duration::from_secs(backoff_sec));
            backoff_sec = (backoff_sec * 2).min(15);
        }
        eprintln!("[wsl-bridge] supervisor stopped cleanly");
    }
}

#[cfg(windows)]
pub use win_impl::{probe_host, supervisor_loop};
