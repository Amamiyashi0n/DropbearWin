use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct RuntimeSecurity {
    pub windows_user: String,
    pub access_token: String,
    pub session_id: u32,
}

#[cfg(windows)]
pub fn runtime_security() -> RuntimeSecurity {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    let user = env::var("USERNAME").unwrap_or_else(|_| "unknown".to_string());
    let domain = env::var("USERDOMAIN").unwrap_or_default();
    let windows_user = if !domain.is_empty() {
        format!("{}\\{}", domain, user)
    } else {
        user.clone()
    };
    let mut session_id: u32 = 0;
    unsafe {
        let pid = GetCurrentProcessId();
        let _ = ProcessIdToSessionId(pid, &mut session_id);
    }
    let access_token = if user.eq_ignore_ascii_case("SYSTEM") || windows_user.ends_with('$') {
        "LocalSystem (elevated)".to_string()
    } else if session_id == 0 {
        "Service token (Session 0)".to_string()
    } else {
        "Interactive user token".to_string()
    };
    RuntimeSecurity {
        windows_user,
        access_token,
        session_id,
    }
}

#[cfg(not(windows))]
pub fn runtime_security() -> RuntimeSecurity {
    RuntimeSecurity {
        windows_user: env::var("USER").unwrap_or_else(|_| "unknown".to_string()),
        access_token: "posix".to_string(),
        session_id: 0,
    }
}

#[cfg(windows)]
fn read_reg_string(root: windows_sys::Win32::System::Registry::HKEY, subkey: &str, name: &str) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ,
    };

    let sub_w: Vec<u16> = std::ffi::OsStr::new(subkey).encode_wide().chain(Some(0)).collect();
    let name_w: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().chain(Some(0)).collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    unsafe {
        if RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut rtype: u32 = 0;
        let mut cb: u32 = 0;
        let rc = RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            std::ptr::null_mut(),
            &mut cb,
        );
        if rc != 0 || cb == 0 || (rtype != REG_SZ && rtype != REG_EXPAND_SZ) {
            RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (cb as usize + 1) / 2];
        let rc2 = RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut rtype,
            buf.as_mut_ptr() as *mut u8,
            &mut cb,
        );
        RegCloseKey(hkey);
        if rc2 != 0 {
            return None;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        let raw = OsString::from_wide(&buf).to_string_lossy().into_owned();
        Some(expand_env_vars(&raw))
    }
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

/// Refreshes Machine + User PATH from Windows Registry on every call.
pub fn live_path() -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        let sys_p = read_reg_string(
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            "Path",
        )
        .unwrap_or_default();
        let usr_p = read_reg_string(HKEY_CURRENT_USER, "Environment", "Path").unwrap_or_default();
        let mut parts: Vec<String> = Vec::new();
        for src in [sys_p, usr_p, env::var("PATH").unwrap_or_default()] {
            for seg in src.split(';') {
                let s = seg.trim();
                if s.is_empty() {
                    continue;
                }
                if !parts.iter().any(|p| p.eq_ignore_ascii_case(s)) {
                    parts.push(s.to_string());
                }
            }
        }
        parts.join(";")
    }
    #[cfg(not(windows))]
    {
        env::var("PATH").unwrap_or_default()
    }
}

pub fn find_wsl_bridge_exe() -> Option<PathBuf> {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("wsl-bridge.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    for fixed in [
        r"C:\Program Files\DropbearWin\wsl-bridge.exe",
        r"C:\Program Files\wsl-bridge\wsl-bridge.exe",
    ] {
        let p = PathBuf::from(fixed);
        if p.is_file() {
            return Some(p);
        }
    }
    find_in_path("wsl-bridge.exe", &live_path())
}

pub fn wsl_bridge_available() -> bool {
    find_wsl_bridge_exe().is_some() && Path::new(r"C:\Windows\System32\wsl.exe").is_file()
}

pub fn wsl_distro_name() -> String {
    if let Ok(text) = std::fs::read_to_string(r"C:\ProgramData\wsl-bridge\broker.json") {
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            if let Some(d) = v.get("distro").and_then(|x| x.as_str()) {
                if !d.is_empty() {
                    return d.to_string();
                }
            }
        }
    }
    env::var("WSL_BRIDGE_DISTRO").unwrap_or_else(|_| "Debian".to_string())
}

fn find_in_path(exe_name: &str, path_str: &str) -> Option<PathBuf> {
    for dir in path_str.split(';') {
        let d = dir.trim();
        if d.is_empty() {
            continue;
        }
        let cand = Path::new(d).join(exe_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub fn discover_tools() -> BTreeMap<String, String> {
    let path_str = live_path();
    let mut map = BTreeMap::new();
    if let Some(wb) = find_wsl_bridge_exe() {
        map.insert("wsl-bridge".to_string(), wb.to_string_lossy().into_owned());
    }
    let candidates = [
        ("cmd", "cmd.exe"),
        ("powershell", "powershell.exe"),
        ("pwsh", "pwsh.exe"),
        ("node", "node.exe"),
        ("npm", "npm.cmd"),
        ("git", "git.exe"),
        ("python", "python.exe"),
        ("python3", "python3.exe"),
        ("bash", "bash.exe"),
        ("curl", "curl.exe"),
        ("tar", "tar.exe"),
        ("ssh", "ssh.exe"),
        ("scp", "scp.exe"),
        ("cargo", "cargo.exe"),
        ("rustc", "rustc.exe"),
    ];
    for (name, bin) in candidates {
        if let Some(p) = find_in_path(bin, &path_str) {
            map.insert(name.to_string(), p.to_string_lossy().into_owned());
        }
    }
    map
}

pub fn tools_summary_line() -> String {
    let tools = discover_tools();
    let mut names: Vec<String> = Vec::new();
    if tools.contains_key("wsl-bridge") {
        names.push("wsl-bridge".to_string());
    }
    for k in tools.keys() {
        if k != "wsl-bridge" {
            names.push(k.clone());
        }
    }
    if names.is_empty() {
        "cmd".to_string()
    } else {
        names.join(", ")
    }
}

pub fn toolsinfo_json() -> String {
    let mut obj = Map::new();
    for (k, v) in discover_tools() {
        obj.insert(k, Value::String(v));
    }
    Value::Object(obj).to_string() + "\n"
}

pub fn uname_output() -> String {
    let host = env::var("COMPUTERNAME").unwrap_or_else(|_| "windows".to_string());
    let arch = env::consts::ARCH;
    format!("Windows_NT {} {} (DropbearWin-next Rust)\n", host, arch)
}

#[cfg(windows)]
pub fn meminfo_output() -> String {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    unsafe {
        let mut st: MEMORYSTATUSEX = std::mem::zeroed();
        st.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut st) != 0 {
            let total_mb = st.ullTotalPhys / (1024 * 1024);
            let avail_mb = st.ullAvailPhys / (1024 * 1024);
            return format!(
                "TotalMemoryMB: {}\nAvailMemoryMB: {}\nMemoryLoadPct: {}%\n",
                total_mb, avail_mb, st.dwMemoryLoad
            );
        }
    }
    "Memory info unavailable\n".to_string()
}

#[cfg(not(windows))]
pub fn meminfo_output() -> String {
    "Memory info unavailable\n".to_string()
}

pub fn cpuinfo_output() -> String {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    format!(
        "Architecture: {}\nLogicalProcessors: {}\n",
        env::consts::ARCH,
        cores
    )
}

#[cfg(windows)]
pub fn diskinfo_output(dir: &Path) -> String {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let w: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    unsafe {
        if GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) != 0 {
            return format!(
                "Path: {}\nTotalGB: {:.2}\nFreeGB: {:.2}\nAvailGB: {:.2}\n",
                dir.display(),
                total as f64 / (1024.0 * 1024.0 * 1024.0),
                free as f64 / (1024.0 * 1024.0 * 1024.0),
                avail as f64 / (1024.0 * 1024.0 * 1024.0),
            );
        }
    }
    format!("Disk info unavailable for {}\n", dir.display())
}

#[cfg(not(windows))]
pub fn diskinfo_output(dir: &Path) -> String {
    format!("Disk info unavailable for {}\n", dir.display())
}

pub fn sysinfo_output() -> String {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"));
    let sec = runtime_security();
    format!(
        "{}User: {} (Session {})\n{}{}{}",
        uname_output(),
        sec.windows_user,
        sec.session_id,
        cpuinfo_output(),
        meminfo_output(),
        diskinfo_output(&cwd)
    )
}

pub fn tools_json_value() -> Value {
    let mut obj = Map::new();
    for (k, v) in discover_tools() {
        obj.insert(k, Value::String(v));
    }
    json!(obj)
}
