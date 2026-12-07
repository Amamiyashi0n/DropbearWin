//! Headless loopback RDP session bootstrap & keepalive subsystem.
//!
//! Creates or re-activates a local Windows interactive WTS desktop session (dwm.exe +
//! explorer.exe + WinSta0\Default) over 127.0.0.1 when no user is logged in, using
//! IronRDP's pure-Rust protocol state machine without bitmap decoding or virtual channels.

use serde_json::{json, Value};
use std::path::PathBuf;

#[cfg(windows)]
pub const DEFAULT_RDP_WIDTH: u16 = 1920;
#[cfg(windows)]
pub const DEFAULT_RDP_HEIGHT: u16 = 1080;

#[inline]
pub fn zeroize_string(s: &mut String) {
    unsafe {
        for b in s.as_bytes_mut().iter_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    s.clear();
}

pub fn usage_text() -> &'static str {
    "Usage:\n\
  rdp ensure [--user <u>] [--password <p> | --password-stdin] [--domain <d>] [--port <p>] [--size <WxH>] [--once] [--force]\n\
  rdp save-profile --user <u> [--password <p> | --password-stdin] [--domain <d>] [--size <WxH>]\n\
  rdp get-profile | clear-profile\n\
  rdp status [--user <u>]\n\
  rdp suppress [--user <u>]     Pause display updates on managed session (0% idle encode CPU)\n\
  rdp resume [--user <u>]       Resume display updates on managed session\n\
  rdp disconnect [--user <u>]   Disconnect loopback keepalive (leaves WTS session logged in)\n"
}

pub fn is_rdp_command(cmd: &str) -> bool {
    let t = cmd.trim();
    t == "rdp" || t.starts_with("rdp ")
}

fn split_cli_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(&nc) = chars.peek() {
                    if nc == '"' || nc == '\\' {
                        cur.push(chars.next().unwrap());
                        continue;
                    }
                }
                cur.push(c);
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '"' | '\'' => { quote = Some(c); has = true; }
                ' ' | '\t' | '\r' | '\n' => {
                    if has { out.push(std::mem::take(&mut cur)); has = false; }
                }
                _ => { cur.push(c); has = true; }
            }
        }
    }
    if has { out.push(cur); }
    out
}

pub fn sanitize_user_key(user: &str) -> String {
    let base = user.rsplit('\\').next().unwrap_or(user);
    let s: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '_' })
        .collect();
    if s.is_empty() { "default".to_string() } else { s }
}

pub fn rdp_state_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("DROPBEAR_RDP_STATE_DIR") {
        let p = PathBuf::from(custom);
        if !p.as_os_str().is_empty() && std::fs::create_dir_all(&p).is_ok() {
            return p;
        }
    }
    #[cfg(windows)]
    {
        let pd = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
        let p = PathBuf::from(pd).join("DropbearWin").join("rdp");
        if std::fs::create_dir_all(&p).is_ok() {
            return p;
        }
    }
    let fallback = std::env::temp_dir().join("DropbearWin").join("rdp");
    let _ = std::fs::create_dir_all(&fallback);
    fallback
}

pub fn cli_tokens_to_request(tokens: &[String], stdin_pass: Option<String>) -> Result<Value, String> {
    let mut idx = 0usize;
    if tokens.first().map(|s| s.eq_ignore_ascii_case("rdp")).unwrap_or(false) {
        idx = 1;
    }
    let Some(act_raw) = tokens.get(idx) else {
        return Err(usage_text().to_string());
    };
    if act_raw == "-h" || act_raw == "--help" || act_raw == "help" {
        return Err(usage_text().to_string());
    }
    let action = act_raw.to_ascii_lowercase();
    idx += 1;
    let mut map = serde_json::Map::new();
    map.insert("action".to_string(), Value::String(action));
    let mut want_stdin_pw = false;

    while idx < tokens.len() {
        match tokens[idx].as_str() {
            "-u" | "--user" => {
                idx += 1;
                let v = tokens.get(idx).ok_or("rdp: missing value for --user")?;
                map.insert("user".to_string(), Value::String(v.clone()));
            }
            "-p" | "--password" => {
                idx += 1;
                let v = tokens.get(idx).ok_or("rdp: missing value for --password")?;
                map.insert("password".to_string(), Value::String(v.clone()));
            }
            "--password-stdin" => {
                want_stdin_pw = true;
            }
            "-d" | "--domain" => {
                idx += 1;
                let v = tokens.get(idx).ok_or("rdp: missing value for --domain")?;
                map.insert("domain".to_string(), Value::String(v.clone()));
            }
            "--port" => {
                idx += 1;
                let v: u16 = tokens.get(idx).ok_or("rdp: missing value for --port")?.parse().map_err(|_| "rdp: invalid --port")?;
                map.insert("port".to_string(), json!(v));
            }
            "--size" => {
                idx += 1;
                let s = tokens.get(idx).ok_or("rdp: missing value for --size")?;
                let (w_s, h_s) = s.split_once('x').or_else(|| s.split_once('X')).ok_or("rdp: --size expects WxH (e.g. 1920x1080)")?;
                let w: u16 = w_s.parse().map_err(|_| "rdp: invalid width")?;
                let h: u16 = h_s.parse().map_err(|_| "rdp: invalid height")?;
                map.insert("width".to_string(), json!(w));
                map.insert("height".to_string(), json!(h));
            }
            "--timeout-ms" => {
                idx += 1;
                let ms: u64 = tokens.get(idx).ok_or("rdp: missing value for --timeout-ms")?.parse().map_err(|_| "rdp: invalid --timeout-ms")?;
                map.insert("timeoutMs".to_string(), json!(ms));
            }
            "--once" | "--login-once" => { map.insert("once".to_string(), Value::Bool(true)); }
            "--force" => { map.insert("force".to_string(), Value::Bool(true)); }
            other => return Err(format!("rdp: unknown option '{}'\n{}", other, usage_text())),
        }
        idx += 1;
    }

    if !map.contains_key("password") {
        if want_stdin_pw {
            if let Some(mut pw) = stdin_pass {
                let trimmed = pw.trim_end_matches(&['\r', '\n'][..]).to_string();
                zeroize_string(&mut pw);
                map.insert("password".to_string(), Value::String(trimmed));
            } else {
                use std::io::Read;
                let mut buf = String::new();
                let _ = std::io::stdin().read_to_string(&mut buf);
                let trimmed = buf.trim_end_matches(&['\r', '\n'][..]).to_string();
                zeroize_string(&mut buf);
                map.insert("password".to_string(), Value::String(trimmed));
            }
        } else if let Ok(env_pw) = std::env::var("RDP_PASS") {
            if !env_pw.is_empty() {
                map.insert("password".to_string(), Value::String(env_pw));
            }
        }
    }
    Ok(Value::Object(map))
}

#[cfg(windows)]
pub fn win_clear_std_inherit() {
    win_rdp::clear_std_handle_inheritance();
}

pub fn notify_cua_activity(session_id: u32, active: bool) {
    #[cfg(windows)]
    win_rdp::notify_session_display_activity(Some(session_id), active);
    #[cfg(not(windows))]
    let _ = (session_id, active);
}

pub fn has_saved_profile() -> bool {
    rdp_state_dir().join("profile.dpapi").is_file()
}

#[cfg(all(not(windows), test))]
pub fn maybe_auto_bootstrap_session(_req_user: Option<&str>) -> Result<Option<u32>, String> {
    Ok(None)
}

#[cfg(windows)]
pub fn maybe_auto_bootstrap_session(req_user: Option<&str>) -> Result<Option<u32>, String> {
    win_rdp::maybe_auto_bootstrap_session_win(req_user)
}

pub fn notify_all_sessions_idle() {
    #[cfg(windows)]
    win_rdp::notify_session_display_activity(None, false);
}

#[cfg(not(windows))]
pub fn dispatch_rdp_value(_req: &Value) -> Result<Value, String> {
    Err("built-in RDP session bootstrap is only supported on Windows".to_string())
}

#[cfg(not(windows))]
pub fn run_rdp_daemon_cli() -> i32 {
    eprintln!("rdp-session-daemon is only supported on Windows");
    1
}

#[cfg(windows)]
pub fn dispatch_rdp_value(req: &Value) -> Result<Value, String> {
    win_rdp::dispatch_rdp_win(req)
}

#[cfg(windows)]
pub fn run_rdp_daemon_cli() -> i32 {
    win_rdp::run_daemon_entry()
}

fn zeroize_req_password(req: &mut Value) {
    if let Some(Value::String(pw)) = req.as_object_mut().and_then(|m| m.get_mut("password")) {
        zeroize_string(pw);
    }
}

pub fn run_rdp_cli(args: &[String]) -> i32 {
    let res = cli_tokens_to_request(args, None).and_then(|mut r| {
        let out = dispatch_rdp_value(&r);
        zeroize_req_password(&mut r);
        out
    });
    match res {
        Ok(val) => { println!("{}", val); 0 }
        Err(e) => { eprintln!("{}", e); 1 }
    }
}

pub fn run_rdp_command_line_with_stdin(line: &str, stdin_pass: Option<String>) -> crate::win_runas::RunasOutput {
    let toks = split_cli_tokens(line);
    let res = cli_tokens_to_request(&toks, stdin_pass).and_then(|mut r| {
        let out = dispatch_rdp_value(&r);
        zeroize_req_password(&mut r);
        out
    });
    match res {
        Ok(val) => crate::win_runas::RunasOutput {
            stdout: format!("{}\n", val).into_bytes(),
            stderr: Vec::new(),
            exit_code: 0,
        },
        Err(e) => crate::win_runas::RunasOutput {
            stdout: Vec::new(),
            stderr: format!("{}\n", e).into_bytes(),
            exit_code: 1,
        },
    }
}

#[cfg(windows)]
mod win_rdp {
    use super::*;
    use ironrdp_connector::{
        BitmapConfig, ClientConnector, Config, ConnectionOutcome, ConnectorResult, Credentials, DesktopSize,
        Sequence as _, ServerName,
    };
    use ironrdp_core::{WriteBuf, decode};
    use ironrdp_pdu::geometry::InclusiveRectangle;
    use ironrdp_pdu::rdp::capability_sets::{self, BitmapCodecs};
    use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
    use ironrdp_pdu::rdp::headers::{ShareControlPdu, ShareDataPdu, decode_share_control, encode_share_data};
    use ironrdp_pdu::rdp::suppress_output::SuppressOutputPdu;
    use ironrdp_pdu::x224::X224;
    use ironrdp_pdu::{Action, gcc, mcs};
    use ironrdp_tokio::{FramedWrite as _, TokioFramed};
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS};

    struct LoopbackNoKdc;
    impl ironrdp_tokio::NetworkClient for LoopbackNoKdc {
        async fn send(
            &mut self,
            _network_request: &ironrdp_connector::sspi::generator::NetworkRequest,
        ) -> ConnectorResult<Vec<u8>> {
            Err(ironrdp_connector::general_err!("external KDC disabled for 127.0.0.1 loopback logon"))
        }
    }

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            data_descr: *const u16,
            optional_entropy: *const DataBlob,
            reserved: *mut std::ffi::c_void,
            prompt_struct: *const std::ffi::c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            data_descr: *mut *mut u16,
            optional_entropy: *const DataBlob,
            reserved: *mut std::ffi::c_void,
            prompt_struct: *const std::ffi::c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GetStdHandle(nstdhandle: u32) -> *mut std::ffi::c_void;
        fn SetHandleInformation(hobject: *mut std::ffi::c_void, dwmask: u32, dwflags: u32) -> i32;
    }

    pub fn clear_std_handle_inheritance() {
        unsafe {
            // STD_INPUT_HANDLE (-10), STD_OUTPUT_HANDLE (-11), STD_ERROR_HANDLE (-12); HANDLE_FLAG_INHERIT = 1
            for id in [0xFFFF_FFF6u32, 0xFFFF_FFF5u32, 0xFFFF_FFF4u32] {
                let h = GetStdHandle(id);
                if !h.is_null() && (h as isize) != -1 {
                    let _ = SetHandleInformation(h, 1, 0);
                }
            }
        }
    }

    const DPAPI_ENTROPY: &[u8] = b"DropbearWin-RDP-AutoBootstrap-v1";

    fn profile_dpapi_path() -> PathBuf {
        rdp_state_dir().join("profile.dpapi")
    }

    fn dpapi_seal_local_machine(plain: &[u8]) -> Result<Vec<u8>, String> {
        unsafe {
            let mut in_copy = plain.to_vec();
            let mut ent_copy = DPAPI_ENTROPY.to_vec();
            let in_blob = DataBlob { cb_data: in_copy.len() as u32, pb_data: in_copy.as_mut_ptr() };
            let ent_blob = DataBlob { cb_data: ent_copy.len() as u32, pb_data: ent_copy.as_mut_ptr() };
            let mut out_blob = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
            // CRYPTPROTECT_UI_FORBIDDEN (0x1) | CRYPTPROTECT_LOCAL_MACHINE (0x4)
            let ok = CryptProtectData(
                &in_blob, std::ptr::null(), &ent_blob, std::ptr::null_mut(),
                std::ptr::null(), 0x1 | 0x4, &mut out_blob,
            );
            for b in in_copy.iter_mut() { std::ptr::write_volatile(b, 0); }
            if ok == 0 || out_blob.pb_data.is_null() {
                return Err("DPAPI CryptProtectData failed".to_string());
            }
            let cipher = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec();
            let _ = LocalFree(out_blob.pb_data as *mut std::ffi::c_void);
            Ok(cipher)
        }
    }

    fn dpapi_unseal_local_machine(cipher: &[u8]) -> Result<Vec<u8>, String> {
        unsafe {
            let mut in_copy = cipher.to_vec();
            let mut ent_copy = DPAPI_ENTROPY.to_vec();
            let in_blob = DataBlob { cb_data: in_copy.len() as u32, pb_data: in_copy.as_mut_ptr() };
            let ent_blob = DataBlob { cb_data: ent_copy.len() as u32, pb_data: ent_copy.as_mut_ptr() };
            let mut out_blob = DataBlob { cb_data: 0, pb_data: std::ptr::null_mut() };
            let ok = CryptUnprotectData(
                &in_blob, std::ptr::null_mut(), &ent_blob, std::ptr::null_mut(),
                std::ptr::null(), 0x1, &mut out_blob,
            );
            if ok == 0 || out_blob.pb_data.is_null() {
                return Err("DPAPI CryptUnprotectData failed".to_string());
            }
            let slice = std::slice::from_raw_parts_mut(out_blob.pb_data, out_blob.cb_data as usize);
            let plain = slice.to_vec();
            for b in slice.iter_mut() { std::ptr::write_volatile(b, 0); }
            let _ = LocalFree(out_blob.pb_data as *mut std::ffi::c_void);
            Ok(plain)
        }
    }

    struct SavedRdpProfile {
        user: String,
        domain: String,
        password: String,
        width: u16,
        height: u16,
    }

    impl Drop for SavedRdpProfile {
        fn drop(&mut self) {
            zeroize_string(&mut self.password);
        }
    }

    fn load_saved_profile() -> Result<Option<SavedRdpProfile>, String> {
        let p = profile_dpapi_path();
        if !p.is_file() {
            return Ok(None);
        }
        let cipher = std::fs::read(&p).map_err(|e| format!("read profile.dpapi: {}", e))?;
        let mut plain = dpapi_unseal_local_machine(&cipher)?;
        let mut raw_str = String::from_utf8_lossy(&plain).into_owned();
        for b in plain.iter_mut() { unsafe { std::ptr::write_volatile(b, 0); } }
        let val: Value = serde_json::from_str(&raw_str).map_err(|e| { zeroize_string(&mut raw_str); format!("corrupt profile JSON: {}", e) })?;
        zeroize_string(&mut raw_str);
        Ok(Some(SavedRdpProfile {
            user: val.get("user").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            domain: val.get("domain").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            password: val.get("password").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            width: val.get("width").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_RDP_WIDTH as u64) as u16,
            height: val.get("height").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_RDP_HEIGHT as u64) as u16,
        }))
    }

    fn public_profile_summary() -> Value {
        match load_saved_profile() {
            Ok(Some(prof)) => json!({
                "configured": true,
                "user": prof.user,
                "domain": prof.domain,
                "width": prof.width,
                "height": prof.height,
            }),
            _ => json!({ "configured": false }),
        }
    }

    fn check_local_termservice_enabled() -> Result<(), String> {
        unsafe {
            let subkey: Vec<u16> = std::ffi::OsStr::new(r"SYSTEM\CurrentControlSet\Control\Terminal Server")
                .encode_wide().chain(Some(0)).collect();
            let val_name: Vec<u16> = std::ffi::OsStr::new("fDenyTSConnections").encode_wide().chain(Some(0)).collect();
            let mut hkey = std::ptr::null_mut();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) == 0 {
                let mut deny: u32 = 0;
                let mut cb: u32 = 4;
                let mut rtype: u32 = 0;
                let st = RegQueryValueExW(hkey, val_name.as_ptr(), std::ptr::null(), &mut rtype, &mut deny as *mut u32 as *mut u8, &mut cb);
                let _ = RegCloseKey(hkey);
                if st == 0 && deny == 1 {
                    return Err("local Remote Desktop is disabled (fDenyTSConnections=1); enable Remote Desktop first".to_string());
                }
            }
        }
        Ok(())
    }

    pub fn maybe_auto_bootstrap_session_win(req_user: Option<&str>) -> Result<Option<u32>, String> {
        let sessions = crate::win_runas::list_sessions().unwrap_or_default();
        if let Some(raw_u) = req_user.map(str::trim).filter(|s| !s.is_empty()) {
            let (_, bare_u) = split_domain_user(raw_u, None);
            if sessions.iter().any(|s| s.username.eq_ignore_ascii_case(&bare_u) && s.state.eq_ignore_ascii_case("Active")) {
                return Ok(None);
            }
            let Some(mut prof) = load_saved_profile()? else { return Ok(None); };
            if !prof.user.eq_ignore_ascii_case(&bare_u) {
                zeroize_string(&mut prof.password);
                return Ok(None);
            }
            let mut req_val = json!({
                "action": "ensure",
                "user": prof.user,
                "domain": prof.domain,
                "password": prof.password,
                "width": prof.width,
                "height": prof.height,
            });
            zeroize_string(&mut prof.password);
            let res = dispatch_rdp_win(&req_val);
            if let Some(Some(Value::String(pw))) = req_val.as_object_mut().map(|o| o.get_mut("password")) {
                zeroize_string(pw);
            }
            let res = res?;
            return Ok(res.get("session_id").and_then(|v| v.as_u64()).map(|n| n as u32));
        }
        if sessions.iter().any(|s| s.state.eq_ignore_ascii_case("Active")) {
            return Ok(None);
        }
        let Some(mut prof) = load_saved_profile()? else { return Ok(None); };
        let mut req_val = json!({
            "action": "ensure",
            "user": prof.user,
            "domain": prof.domain,
            "password": prof.password,
            "width": prof.width,
            "height": prof.height,
        });
        zeroize_string(&mut prof.password);
        let res = dispatch_rdp_win(&req_val);
        if let Some(Some(Value::String(pw))) = req_val.as_object_mut().map(|o| o.get_mut("password")) {
            zeroize_string(pw);
        }
        let res = res?;
        Ok(res.get("session_id").and_then(|v| v.as_u64()).map(|n| n as u32))
    }

    fn detect_local_rdp_port() -> u16 {
        unsafe {
            let subkey: Vec<u16> = std::ffi::OsStr::new(r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp")
                .encode_wide()
                .chain(Some(0))
                .collect();
            let val_name: Vec<u16> = std::ffi::OsStr::new("PortNumber").encode_wide().chain(Some(0)).collect();
            let mut hkey = std::ptr::null_mut();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
                return 3389;
            }
            let mut data: u32 = 3389;
            let mut cb: u32 = 4;
            let mut reg_type: u32 = 0;
            let st = RegQueryValueExW(
                hkey, val_name.as_ptr(), std::ptr::null(), &mut reg_type,
                &mut data as *mut u32 as *mut u8, &mut cb,
            );
            let _ = RegCloseKey(hkey);
            if st == 0 && (1..=65535).contains(&data) { data as u16 } else { 3389 }
        }
    }

    fn split_domain_user(raw_user: &str, raw_domain: Option<&str>) -> (String, String) {
        let dom_opt = raw_domain.map(str::trim).filter(|s| !s.is_empty() && *s != ".");
        if let Some((d, u)) = raw_user.split_once('\\') {
            let clean_d = if d == "." { String::new() } else { d.to_string() };
            return (dom_opt.map(String::from).unwrap_or(clean_d), u.to_string());
        }
        (dom_opt.map(String::from).unwrap_or_default(), raw_user.trim().to_string())
    }

    fn is_pid_alive(pid: u32) -> bool {
        if pid == 0 { return false; }
        unsafe {
            use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
            use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() { return false; }
            let mut code: u32 = 0;
            let mut ok = GetExitCodeProcess(h, &mut code) != 0 && code == (STILL_ACTIVE as u32);
            if ok {
                let mut buf = [0u16; 512];
                let mut len = buf.len() as u32;
                if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 && len > 0 {
                    let full = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
                    let base = full.rsplit(['\\', '/']).next().unwrap_or(full.as_str());
                    ok = base.contains("dropbear") || base.contains("rdp");
                }
            }
            let _ = CloseHandle(h);
            ok
        }
    }

    fn terminate_daemon_pid(pid: u32) -> bool {
        if !is_pid_alive(pid) { return false; }
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if h.is_null() { return false; }
            let ok = TerminateProcess(h, 0) != 0;
            let _ = CloseHandle(h);
            ok
        }
    }

    fn read_managed_states() -> Vec<(PathBuf, Value)> {
        let dir = rdp_state_dir();
        let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new(); };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") { continue; }
            let Ok(txt) = std::fs::read_to_string(&p) else { continue; };
            let Ok(val) = serde_json::from_str::<Value>(&txt) else { continue; };
            let pid = val.get("pid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let st = val.get("state").and_then(|v| v.as_str()).unwrap_or("");
            let alive = is_pid_alive(pid);
            if !alive {
                let stale_err = st == "error" && p.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).map(|d| d.as_secs() > 60).unwrap_or(true);
                if st != "error" || stale_err {
                    let _ = std::fs::remove_file(&p);
                    continue;
                }
            }
            out.push((p, val));
        }
        out
    }

    fn send_daemon_udp(udp_port: u16, cmd: &str) -> Option<Value> {
        let sock = UdpSocket::bind("127.0.0.1:0").ok()?;
        let _ = sock.set_read_timeout(Some(Duration::from_millis(600)));
        let _ = sock.send_to(cmd.as_bytes(), SocketAddr::from(([127, 0, 0, 1], udp_port))).ok()?;
        let mut buf = [0u8; 2048];
        let (n, _) = sock.recv_from(&mut buf).ok()?;
        serde_json::from_slice(&buf[..n]).ok()
    }

    pub fn notify_session_display_activity(session_id: Option<u32>, active: bool) {
        for (_, v) in read_managed_states() {
            if session_id.map(|sid| v.get("session_id").and_then(|x| x.as_u64()) == Some(sid as u64)).unwrap_or(true) {
                let cur_sup = v.get("suppress_output").and_then(|b| b.as_bool()).unwrap_or(false);
                if (active && cur_sup) || (!active && !cur_sup) {
                    if let Some(p) = v.get("udp_port").and_then(|x| x.as_u64()) {
                        let _ = send_daemon_udp(p as u16, if active { "resume" } else { "suppress" });
                    }
                }
            }
        }
    }

    fn has_shell_in_session(session_id: u32) -> bool {
        let q = json!({ "action": "listWindows", "sessionId": session_id });
        if let Ok(res) = crate::cua::dispatch_cua_value(&q) {
            if res.get("windows").and_then(|w| w.as_array()).map(|a| !a.is_empty()).unwrap_or(false) {
                return true;
            }
        }
        let cmd = format!(
            "runas-user --elevated --in-session --session {} cmd.exe /c tasklist /FI \"IMAGENAME eq explorer.exe\" /NH",
            session_id
        );
        let out = crate::win_runas::run_runas_command(&cmd);
        String::from_utf8_lossy(&out.stdout).to_ascii_lowercase().contains("explorer.exe")
    }

    pub fn dispatch_rdp_win(req: &Value) -> Result<Value, String> {
        let action = req.get("action").and_then(|v| v.as_str()).unwrap_or("ensure").to_ascii_lowercase();
        let filter_user = req.get("user").and_then(|v| v.as_str()).map(|u| split_domain_user(u, None).1);

        match action.as_str() {
            "status" | "list" => {
                let mut managed = Vec::new();
                for (_, v) in read_managed_states() {
                    if let Some(ref fu) = filter_user {
                        if !v.get("user").and_then(|x| x.as_str()).map(|u| u.eq_ignore_ascii_case(fu)).unwrap_or(false) {
                            continue;
                        }
                    }
                    managed.push(v);
                }
                let wts = crate::win_runas::list_sessions().unwrap_or_default();
                let wts_json: Vec<Value> = wts.into_iter().map(|s| json!({
                    "session_id": s.session_id, "domain": s.domain, "username": s.username, "state": s.state
                })).collect();
                Ok(json!({ "ok": true, "saved_profile": public_profile_summary(), "managed_daemons": managed, "wts_sessions": wts_json }))
            }
            "suppress" | "resume" | "disconnect" => {
                let mut affected = Vec::new();
                for (path, v) in read_managed_states() {
                    if let Some(ref fu) = filter_user {
                        if !v.get("user").and_then(|x| x.as_str()).map(|u| u.eq_ignore_ascii_case(fu)).unwrap_or(false) {
                            continue;
                        }
                    }
                    let pid = v.get("pid").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                    let mut got_reply = false;
                    if let Some(port) = v.get("udp_port").and_then(|x| x.as_u64()) {
                        let reply = send_daemon_udp(port as u16, &action);
                        got_reply = reply.is_some();
                        affected.push(json!({
                            "user": v.get("user"),
                            "session_id": v.get("session_id"),
                            "reply": reply,
                        }));
                    }
                    if action == "disconnect" {
                        if !got_reply && pid != 0 {
                            let killed = terminate_daemon_pid(pid);
                            if affected.is_empty() {
                                affected.push(json!({ "user": v.get("user"), "session_id": v.get("session_id"), "terminated": killed }));
                            }
                        }
                        let _ = std::fs::remove_file(&path);
                    }
                }
                Ok(json!({ "ok": true, "action": action, "affected": affected }))
            }
            "save-profile" | "save_profile" | "set-profile" | "set_profile" => {
                let raw_user = req.get("user").and_then(|v| v.as_str()).ok_or("rdp save-profile requires 'user'")?;
                let (domain, user) = split_domain_user(raw_user, req.get("domain").and_then(|v| v.as_str()));
                if user.is_empty() { return Err("rdp save-profile requires non-empty 'user'".to_string()); }
                let mut password = req.get("password").and_then(|v| v.as_str()).ok_or("rdp save-profile requires 'password' (--password-stdin or RDP_PASS)")?.to_string();
                let width = req.get("width").and_then(|v| v.as_u64()).map(|n| n.clamp(640, 4096) as u16).unwrap_or(DEFAULT_RDP_WIDTH);
                let height = req.get("height").and_then(|v| v.as_u64()).map(|n| n.clamp(480, 2160) as u16).unwrap_or(DEFAULT_RDP_HEIGHT);
                let mut blob_str = json!({
                    "user": user,
                    "domain": domain,
                    "password": password,
                    "width": width,
                    "height": height,
                }).to_string();
                zeroize_string(&mut password);
                let cipher = dpapi_seal_local_machine(blob_str.as_bytes());
                zeroize_string(&mut blob_str);
                let cipher = cipher?;
                std::fs::write(profile_dpapi_path(), &cipher).map_err(|e| format!("write profile.dpapi: {}", e))?;
                Ok(json!({ "ok": true, "saved_profile": { "configured": true, "user": user, "domain": domain, "width": width, "height": height, "cipher_bytes": cipher.len() } }))
            }
            "get-profile" | "get_profile" => Ok(json!({ "ok": true, "saved_profile": public_profile_summary() })),
            "clear-profile" | "clear_profile" => {
                let p = profile_dpapi_path();
                let existed = p.is_file();
                if existed { let _ = std::fs::remove_file(&p); }
                Ok(json!({ "ok": true, "cleared": existed }))
            }
            "ensure" | "ensure_session" | "ensuresession" | "login" | "rdp" => {
                check_local_termservice_enabled()?;
                let saved_opt = load_saved_profile().ok().flatten();
                let raw_user_owned = req.get("user").and_then(|v| v.as_str()).map(String::from)
                    .or_else(|| saved_opt.as_ref().map(|p| p.user.clone()))
                    .ok_or("rdp ensure requires 'user' (or configure a default with 'rdp save-profile')")?;
                let raw_dom = req.get("domain").and_then(|v| v.as_str())
                    .or_else(|| saved_opt.as_ref().map(|p| p.domain.as_str()).filter(|s| !s.is_empty()));
                let (domain, user) = split_domain_user(&raw_user_owned, raw_dom);
                if user.is_empty() { return Err("rdp ensure requires non-empty 'user'".to_string()); }

                let once = req.get("once").or_else(|| req.get("loginOnce")).and_then(|v| v.as_bool()).unwrap_or(false)
                    || req.get("keepAlive").and_then(|v| v.as_bool()) == Some(false);
                let force = req.get("force").and_then(|v| v.as_bool()).unwrap_or(false);

                let sessions = crate::win_runas::list_sessions()?;
                if let Some(existing) = sessions.iter().find(|s| s.username.eq_ignore_ascii_case(&user) && s.state == "Active") {
                    return Ok(json!({
                        "ok": true,
                        "reused": true,
                        "created": false,
                        "session_id": existing.session_id,
                        "user": existing.username,
                        "domain": existing.domain,
                        "state": existing.state,
                    }));
                }

                // Safety guard: never kick an active physical console user unless --force / force: true
                let console_sid = unsafe { WTSGetActiveConsoleSessionId() };
                let active_others: Vec<_> = sessions
                    .iter()
                    .filter(|s| s.state == "Active" && !s.username.eq_ignore_ascii_case(&user))
                    .collect();
                if !force {
                    if let Some(con_u) = active_others.iter().find(|s| s.session_id == console_sid) {
                        return Err(format!(
                            "refusing to interrupt active physical console user '{}' (session {}); pass force: true / --force to override",
                            con_u.username, con_u.session_id
                        ));
                    }
                }

                let matched_saved = saved_opt.as_ref().filter(|p| p.user.eq_ignore_ascii_case(&user));
                let mut password = req
                    .get("password")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or_else(|| matched_saved.map(|p| p.password.clone()))
                    .ok_or("no Active session for user and 'password' was not provided (pass password or configure 'rdp save-profile')")?;

                let port = req.get("port").and_then(|v| v.as_u64()).map(|n| n as u16).unwrap_or_else(detect_local_rdp_port);
                let def_w = matched_saved.map(|p| p.width).unwrap_or(DEFAULT_RDP_WIDTH);
                let def_h = matched_saved.map(|p| p.height).unwrap_or(DEFAULT_RDP_HEIGHT);
                let width = req.get("width").and_then(|v| v.as_u64()).map(|n| n.clamp(640, 4096) as u16).unwrap_or(def_w);
                let height = req.get("height").and_then(|v| v.as_u64()).map(|n| n.clamp(480, 2160) as u16).unwrap_or(def_h);
                let timeout_ms = req.get("timeoutMs").or_else(|| req.get("timeout_ms")).and_then(|v| v.as_u64()).unwrap_or(22_000).clamp(3_000, 90_000);

                let had_disconnected = sessions.iter().any(|s| s.username.eq_ignore_ascii_case(&user));

                // Stop any stale daemon for this user first
                let state_path = rdp_state_dir().join(format!("session-{}.json", sanitize_user_key(&user)));
                if let Ok(old_txt) = std::fs::read_to_string(&state_path) {
                    if let Ok(old_v) = serde_json::from_str::<Value>(&old_txt) {
                        let old_pid = old_v.get("pid").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                        let ack = old_v.get("udp_port").and_then(|x| x.as_u64()).and_then(|up| send_daemon_udp(up as u16, "disconnect")).is_some();
                        if !ack && old_pid != 0 {
                            let _ = terminate_daemon_pid(old_pid);
                        }
                    }
                    let _ = std::fs::remove_file(&state_path);
                }

                clear_std_handle_inheritance();
                let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {}", e))?;
                let mut child = Command::new(&exe)
                    .arg("--rdp-session-daemon")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
                    .spawn()
                    .map_err(|e| format!("failed to spawn --rdp-session-daemon: {}", e))?;

                let mut payload_str = json!({
                    "port": port,
                    "user": user,
                    "domain": domain,
                    "password": password,
                    "width": width,
                    "height": height,
                    "state_path": state_path.to_string_lossy(),
                }).to_string();
                zeroize_string(&mut password);

                if let Some(mut child_in) = child.stdin.take() {
                    let _ = child_in.write_all(payload_str.as_bytes());
                    let _ = child_in.flush();
                }
                zeroize_string(&mut payload_str);

                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let mut matched_sid: Option<u32> = None;
                let mut daemon_udp: Option<u16> = None;

                while Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(220));
                    if let Ok(st_txt) = std::fs::read_to_string(&state_path) {
                        if let Ok(sv) = serde_json::from_str::<Value>(&st_txt) {
                            if sv.get("state").and_then(|s| s.as_str()) == Some("error") {
                                let emsg = sv.get("error").and_then(|s| s.as_str()).unwrap_or("unknown RDP error").to_string();
                                let _ = std::fs::remove_file(&state_path);
                                return Err(format!("loopback RDP login failed: {}", emsg));
                            }
                            daemon_udp = sv.get("udp_port").and_then(|x| x.as_u64()).map(|n| n as u16);
                        }
                    }
                    if let Ok(cur_list) = crate::win_runas::list_sessions() {
                        if let Some(found) = cur_list.iter().find(|s| s.username.eq_ignore_ascii_case(&user) && s.state == "Active") {
                            matched_sid = Some(found.session_id);
                            break;
                        }
                    }
                }

                let Some(sid) = matched_sid else {
                    if let Some(up) = daemon_udp { let _ = send_daemon_udp(up, "disconnect"); }
                    return Err(format!("timed out ({} ms) waiting for WTS Active session for '{}'", timeout_ms, user));
                };

                // Update state file with resolved session_id & wait briefly for explorer.exe desktop shell
                if let Some(up) = daemon_udp {
                    let _ = send_daemon_udp(up, &format!("set_sid:{}", sid));
                }
                let shell_deadline = Instant::now() + Duration::from_millis(6_500);
                while Instant::now() < shell_deadline {
                    if has_shell_in_session(sid) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }

                if once {
                    if let Some(up) = daemon_udp {
                        let _ = send_daemon_udp(up, "disconnect");
                    }
                    let _ = std::fs::remove_file(&state_path);
                }

                Ok(json!({
                    "ok": true,
                    "reused": false,
                    "created": !had_disconnected,
                    "reactivated": had_disconnected,
                    "keep_alive": !once,
                    "session_id": sid,
                    "user": user,
                    "domain": domain,
                    "width": width,
                    "height": height,
                    "state": if once { "Disconnected" } else { "Active" },
                }))
            }
            other => Err(format!("unknown rdp action '{}' (expected ensure, status, suppress, resume, or disconnect)", other)),
        }
    }

    fn write_daemon_state(path: &PathBuf, val: &Value) {
        if let Ok(s) = serde_json::to_string_pretty(val) {
            let _ = std::fs::write(path, s);
        }
    }

    pub fn run_daemon_entry() -> i32 {
        let mut raw = String::new();
        if std::io::stdin().read_to_string(&mut raw).is_err() || raw.trim().is_empty() {
            return 2;
        }
        let parsed: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(_) => { zeroize_string(&mut raw); return 2; }
        };
        zeroize_string(&mut raw);

        let port = parsed.get("port").and_then(|v| v.as_u64()).unwrap_or(3389) as u16;
        let user = parsed.get("user").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let domain = parsed.get("domain").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut password = parsed.get("password").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let width = parsed.get("width").and_then(|v| v.as_u64()).unwrap_or(1920) as u16;
        let height = parsed.get("height").and_then(|v| v.as_u64()).unwrap_or(1080) as u16;
        let state_path = PathBuf::from(parsed.get("state_path").and_then(|v| v.as_str()).unwrap_or("rdp-state.json"));
        drop(parsed);

        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(r) => r,
            Err(e) => {
                zeroize_string(&mut password);
                write_daemon_state(&state_path, &json!({ "pid": std::process::id(), "user": user, "state": "error", "error": e.to_string() }));
                return 1;
            }
        };

        let res = rt.block_on(run_loopback_session_async(port, user.clone(), domain.clone(), &mut password, width, height, &state_path));
        zeroize_string(&mut password);
        if let Err(e) = res {
            write_daemon_state(&state_path, &json!({
                "pid": std::process::id(),
                "user": user,
                "domain": domain,
                "state": "error",
                "error": e,
            }));
            return 1;
        }
        let _ = std::fs::remove_file(&state_path);
        0
    }

    async fn run_loopback_session_async(
        port: u16,
        user: String,
        domain: String,
        password: &mut String,
        width: u16,
        height: u16,
        state_path: &PathBuf,
    ) -> Result<(), String> {
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.map_err(|e| format!("UDP bind: {}", e))?;
        let udp_port = udp.local_addr().map_err(|e| e.to_string())?.port();
        let started_unix = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);

        write_daemon_state(state_path, &json!({
            "pid": std::process::id(),
            "user": user,
            "domain": domain,
            "port": port,
            "width": width,
            "height": height,
            "udp_port": udp_port,
            "session_id": Value::Null,
            "suppress_output": false,
            "state": "connecting",
            "started_unix": started_unix,
        }));

        let target_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let tcp = tokio::net::TcpStream::connect(target_addr)
            .await
            .map_err(|e| format!("connect 127.0.0.1:{}: {}", port, e))?;
        let _ = tcp.set_nodelay(true);
        let client_addr = tcp.local_addr().unwrap_or(target_addr);

        let config = Config {
            desktop_size: DesktopSize { width, height },
            monitor_layout: None,
            desktop_scale_factor: 0,
            desktop_physical_size: None,
            desktop_orientation: None,
            device_scale_factor: None,
            monitor_extended_layout: None,
            relative_mouse_input: false,
            enable_tls: true,
            enable_credssp: true,
            enable_standard_rdp_security: false,
            credentials: Credentials::UsernamePassword {
                username: user.clone(),
                password: password.clone(),
            },
            domain: if domain.is_empty() { None } else { Some(domain.clone()) },
            client_build: 2600,
            client_name: "DROPBEAR".to_string(),
            keyboard_type: gcc::KeyboardType::IBM_ENHANCED,
            keyboard_subtype: 0,
            keyboard_functional_keys_count: 12,
            keyboard_layout: 0x0409,
            connection_type: gcc::ConnectionType::Lan,
            ime_file_name: String::new(),
            bitmap: Some(BitmapConfig {
                lossy_compression: true,
                color_depth: 32,
                codecs: BitmapCodecs(Vec::new()),
            }),
            dig_product_id: String::new(),
            client_dir: String::new(),
            alternate_shell: String::new(),
            work_dir: String::new(),
            remote_application_mode: false,
            rail_support_level: capability_sets::RailSupportLevel::empty(),
            platform: capability_sets::MajorPlatformType::WINDOWS,
            hardware_id: None,
            request_data: None,
            autologon: true,
            enable_audio_playback: false,
            enable_audio_capture: false,
            performance_flags: PerformanceFlags::DISABLE_WALLPAPER
                | PerformanceFlags::DISABLE_FULLWINDOWDRAG
                | PerformanceFlags::DISABLE_MENUANIMATIONS
                | PerformanceFlags::DISABLE_THEMING,
            license_cache: None,
            timezone_info: TimezoneInfo::default(),
            compression_type: None,
            enable_server_pointer: false,
            pointer_software_rendering: true,
            multitransport_flags: None,
            support_dyn_vc_gfx_protocol: false,
        };
        zeroize_string(password);

        let mut framed = TokioFramed::new(tcp);
        let mut connector = ClientConnector::new(config, client_addr);
        let should_upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector)
            .await
            .map_err(|e| format!("connect_begin: {}", e))?;

        let raw_tcp = framed.into_inner_no_leftover();
        let (tls_stream, server_cert) = ironrdp_tls::upgrade(raw_tcp, "127.0.0.1")
            .await
            .map_err(|e| format!("TLS upgrade: {}", e))?;
        let server_pubkey = ironrdp_tls::extract_tls_server_public_key(&server_cert)
            .ok_or_else(|| "missing server TLS public key".to_string())?
            .to_vec();

        let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
        let mut tls_framed = TokioFramed::new(tls_stream);
        let mut net_client = LoopbackNoKdc;

        let outcome = ironrdp_tokio::connect_finalize(
            upgraded,
            connector,
            &mut tls_framed,
            &mut net_client,
            ServerName::new("127.0.0.1"),
            server_pubkey,
            None,
        )
        .await
        .map_err(|e| format!("connect_finalize: {}", e))?;

        let conn_res = match outcome {
            ConnectionOutcome::Connected(r) => r,
            ConnectionOutcome::Redirected(_) => return Err("unexpected RDP server redirection on 127.0.0.1".to_string()),
        };

        let user_chan = conn_res.user_channel_id;
        let io_chan = conn_res.io_channel_id;
        let mut share_id = conn_res.share_id;
        let act_factory = conn_res.activation_factory;
        // Drop conn_res so any cloned Config inside ClientConnector is already gone; note act_factory holds desktop caps.
        let mut current_sid: Option<u32> = crate::win_runas::list_sessions()
            .ok()
            .and_then(|l| l.into_iter().find(|s| s.username.eq_ignore_ascii_case(&user) && s.state == "Active").map(|s| s.session_id));
        let mut suppressed = false;

        let refresh_state = |sid_opt: Option<u32>, sup: bool| {
            write_daemon_state(state_path, &json!({
                "pid": std::process::id(),
                "user": user,
                "domain": domain,
                "port": port,
                "width": width,
                "height": height,
                "udp_port": udp_port,
                "session_id": sid_opt,
                "suppress_output": sup,
                "state": "active",
                "started_unix": started_unix,
            }));
        };
        refresh_state(current_sid, suppressed);

        let mut udp_buf = [0u8; 512];
        let mut wbuf = WriteBuf::new();

        loop {
            tokio::select! {
                pdu_res = tls_framed.read_pdu() => {
                    let (action, frame) = match pdu_res {
                        Ok(pair) => pair,
                        Err(_) => break,
                    };
                    if action == Action::FastPath {
                        // Zero-cost headless drain: discard graphics updates without decoding.
                        continue;
                    }
                    if let Ok(mcs_msg) = decode::<X224<mcs::McsMessage<'_>>>(&frame) {
                        match mcs_msg.0 {
                            mcs::McsMessage::DisconnectProviderUltimatum(_) => break,
                            mcs::McsMessage::SendDataIndication(ind) if ind.channel_id == io_chan => {
                                let ctx = mcs::SendDataIndicationCtx {
                                    initiator_id: ind.initiator_id,
                                    channel_id: ind.channel_id,
                                    user_data: ind.user_data.as_ref(),
                                };
                                if let Ok(sc) = decode_share_control(ctx) {
                                    share_id = sc.share_id;
                                    if matches!(sc.pdu, ShareControlPdu::ServerDeactivateAll(_)) {
                                        // Cold-logon desktop switch: run Deactivation-Reactivation sequence!
                                        let mut react = act_factory.create();
                                        while !react.state().is_terminal() {
                                            if ironrdp_tokio::single_sequence_step(&mut tls_framed, &mut react, &mut wbuf).await.is_err() {
                                                return Ok(());
                                            }
                                        }
                                        if current_sid.is_none() {
                                            current_sid = crate::win_runas::list_sessions()
                                                .ok()
                                                .and_then(|l| l.into_iter().find(|s| s.username.eq_ignore_ascii_case(&user) && s.state == "Active").map(|s| s.session_id));
                                            refresh_state(current_sid, suppressed);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                udp_res = udp.recv_from(&mut udp_buf) => {
                    let Ok((n, peer)) = udp_res else { continue; };
                    let cmd = String::from_utf8_lossy(&udp_buf[..n]).trim().to_string();
                    if let Some(sid_str) = cmd.strip_prefix("set_sid:") {
                        if let Ok(sid_v) = sid_str.parse::<u32>() {
                            current_sid = Some(sid_v);
                            refresh_state(current_sid, suppressed);
                        }
                        let _ = udp.send_to(b"{\"ok\":true}", peer).await;
                    } else if cmd == "suppress" || cmd == "resume" {
                        let want_allow = cmd == "resume";
                        let rect = if want_allow {
                            Some(InclusiveRectangle {
                                left: 0,
                                top: 0,
                                right: width.saturating_sub(1),
                                bottom: height.saturating_sub(1),
                            })
                        } else {
                            None
                        };
                        wbuf.clear();
                        if encode_share_data(
                            user_chan,
                            io_chan,
                            share_id,
                            ShareDataPdu::SuppressOutput(SuppressOutputPdu { desktop_rect: rect }),
                            &mut wbuf,
                        ).is_ok() {
                            let _ = tls_framed.write_all(wbuf.filled()).await;
                            suppressed = !want_allow;
                            refresh_state(current_sid, suppressed);
                        }
                        let reply = json!({ "ok": true, "suppress_output": suppressed }).to_string();
                        let _ = udp.send_to(reply.as_bytes(), peer).await;
                    } else if cmd == "disconnect" {
                        let _ = udp.send_to(b"{\"ok\":true,\"disconnected\":true}", peer).await;
                        break;
                    } else {
                        let reply = json!({
                            "ok": true,
                            "user": user,
                            "session_id": current_sid,
                            "suppress_output": suppressed,
                        }).to_string();
                        let _ = udp.send_to(reply.as_bytes(), peer).await;
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rdp_cli_parsing_and_zeroize() {
        assert!(is_rdp_command("rdp"));
        assert!(is_rdp_command("rdp status"));
        assert!(is_rdp_command("  rdp ensure --user zcode"));
        assert!(!is_rdp_command("rdp2"));

        let toks: Vec<String> = vec![
            "rdp", "ensure", "--user", "WIN10\\yunchuan", "--size", "1600x900", "--once", "--force", "--password-stdin"
        ].into_iter().map(String::from).collect();
        let req = cli_tokens_to_request(&toks, Some("secret123\r\n".to_string())).unwrap();
        assert_eq!(req["action"], "ensure");
        assert_eq!(req["user"], "WIN10\\yunchuan");
        assert_eq!(req["width"], 1600);
        assert_eq!(req["height"], 900);
        assert_eq!(req["once"], true);
        assert_eq!(req["force"], true);
        assert_eq!(req["password"], "secret123");

        assert_eq!(sanitize_user_key("WIN10\\ZCode.User"), "zcode_user");

        let save_toks: Vec<String> = vec![
            "rdp", "save-profile", "--user", "yunchuan", "--size", "1600x900", "--password-stdin"
        ].into_iter().map(String::from).collect();
        let save_req = cli_tokens_to_request(&save_toks, Some("vaultpw
".to_string())).unwrap();
        assert_eq!(save_req["action"], "save-profile");
        assert_eq!(save_req["user"], "yunchuan");
        assert_eq!(save_req["width"], 1600);
        assert_eq!(save_req["height"], 900);
        assert_eq!(save_req["password"], "vaultpw");

        let zero_toks: Vec<String> = vec!["rdp", "ensure"].into_iter().map(String::from).collect();
        let zero_req = cli_tokens_to_request(&zero_toks, None).unwrap();
        assert_eq!(zero_req["action"], "ensure");
        assert!(zero_req.get("user").is_none());

        let clr_toks: Vec<String> = vec!["rdp", "clear-profile"].into_iter().map(String::from).collect();
        let clr_req = cli_tokens_to_request(&clr_toks, None).unwrap();
        assert_eq!(clr_req["action"], "clear-profile");

        let mut s = String::from("SensitivePass!");
        zeroize_string(&mut s);
        assert!(s.is_empty());

        let err_out = run_rdp_command_line_with_stdin("rdp unknown-sub --password-stdin", Some("TopSecret\n".to_string()));
        assert_eq!(err_out.exit_code, 1);
        assert!(!String::from_utf8_lossy(&err_out.stderr).contains("TopSecret"));
    }
}
