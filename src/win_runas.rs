use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct RunasOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: u32,
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub session_id: u32,
    pub domain: String,
    pub username: String,
    pub state: &'static str,
}

#[derive(Debug, Default)]
struct RunasArgs {
    list_only: bool,
    admin: bool,
    in_session: bool,
    detach: bool,
    log_path: Option<String>,
    active: bool,
    session_id: Option<u32>,
    password: Option<String>,
    user: Option<String>,
    command: String,
}

pub fn usage_text() -> &'static str {
    "Usage:\n\
  runas-user --list                                                      List logged-on Windows user sessions (JSON)\n\
  runas-user [--admin] [--in-session] [--detach] [--log <f>] <user> <c>  Run silently as logged-on user\n\
  runas-user [--admin] [--in-session] [--detach] [--log <f>] --active <c> Run silently as active logged-on user\n\
  runas-user [--admin] [--detach] [--log <f>] --session <id> <c>         Run silently inside specific WTS session ID\n\
  runas-user [--admin] [--detach] [--log <f>] -p <pwd> <user> <c>        Force-logon local user/Administrator\n\
  bg [--log <f>] [--active|--user <u|id>|--admin|--in-session] <cmd...>  Launch detached silent background process\n"
}

fn split_first_token(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let mut chars = s.char_indices().peekable();
    let mut tok = String::new();
    let mut in_quote: Option<char> = None;
    let mut end_idx = s.len();
    while let Some((idx, c)) = chars.next() {
        if let Some(q) = in_quote {
            if c == q {
                in_quote = None;
            } else if c == '\\' && q == '"' {
                if let Some((_, nc)) = chars.peek().copied() {
                    if nc == '"' || nc == '\\' {
                        tok.push(nc);
                        chars.next();
                    } else {
                        tok.push(c);
                    }
                } else {
                    tok.push(c);
                }
            } else {
                tok.push(c);
            }
        } else {
            match c {
                '"' | '\'' => in_quote = Some(c),
                ' ' | '\t' | '\r' | '\n' => {
                    end_idx = idx;
                    break;
                }
                _ => tok.push(c),
            }
        }
    }
    let rest = s[end_idx..].trim_start();
    Some((tok, rest))
}

fn parse_runas_command(line: &str) -> Result<RunasArgs, String> {
    let mut rest = line.trim();
    // Skip leading `runas-user`
    if let Some((head, tail)) = split_first_token(rest) {
        if head.eq_ignore_ascii_case("runas-user") {
            rest = tail;
        }
    }
    let mut out = RunasArgs::default();
    while let Some((tok, next)) = split_first_token(rest) {
        match tok.as_str() {
            "-h" | "--help" => return Err(usage_text().to_string()),
            "--list" => {
                out.list_only = true;
                return Ok(out);
            }
            "--admin" | "--elevated" => {
                out.admin = true;
                rest = next;
            }
            "--in-session" => {
                out.in_session = true;
                rest = next;
            }
            "--detach" => {
                out.detach = true;
                rest = next;
            }
            "--active" => {
                out.active = true;
                rest = next;
                break;
            }
            "--log" => {
                let (val, n2) =
                    split_first_token(next).ok_or_else(|| "runas-user: missing value for --log".to_string())?;
                out.log_path = Some(val);
                rest = n2;
            }
            "--session" => {
                let (val, n2) = split_first_token(next)
                    .ok_or_else(|| "runas-user: missing value for --session".to_string())?;
                let id: u32 = val
                    .parse()
                    .map_err(|_| format!("runas-user: invalid session id '{}'", val))?;
                out.session_id = Some(id);
                out.in_session = true;
                rest = n2;
                break;
            }
            "-p" | "--password" => {
                let (val, n2) = split_first_token(next)
                    .ok_or_else(|| "runas-user: missing value for -p/--password".to_string())?;
                out.password = Some(val);
                rest = n2;
            }
            _ if tok.starts_with('-') => {
                return Err(format!("runas-user: unknown option '{}'\n{}", tok, usage_text()));
            }
            _ => {
                out.user = Some(tok);
                rest = next;
                break;
            }
        }
    }
    if out.list_only {
        return Ok(out);
    }
    out.command = rest.trim().to_string();
    if out.command.is_empty() {
        return Err(format!("runas-user: missing command\n{}", usage_text()));
    }
    if !out.active && out.session_id.is_none() && out.user.is_none() {
        return Err(format!("runas-user: missing target user or --active/--session\n{}", usage_text()));
    }
    Ok(out)
}

fn parse_bg_command(line: &str) -> Result<RunasArgs, String> {
    let mut rest = line.trim();
    if let Some((head, tail)) = split_first_token(rest) {
        if head.eq_ignore_ascii_case("bg") {
            rest = tail;
        }
    }
    let mut out = RunasArgs {
        detach: true,
        ..Default::default()
    };
    while let Some((tok, next)) = split_first_token(rest) {
        match tok.as_str() {
            "-h" | "--help" => return Err(usage_text().to_string()),
            "--log" => {
                let (val, n2) =
                    split_first_token(next).ok_or_else(|| "bg: missing value for --log".to_string())?;
                out.log_path = Some(val);
                rest = n2;
            }
            "--active" => {
                out.active = true;
                rest = next;
            }
            "--admin" | "--elevated" => {
                out.admin = true;
                rest = next;
            }
            "--in-session" => {
                out.in_session = true;
                rest = next;
            }
            "--user" => {
                let (val, n2) = split_first_token(next)
                    .ok_or_else(|| "bg: missing value for --user".to_string())?;
                if let Ok(id) = val.parse::<u32>() {
                    out.session_id = Some(id);
                } else {
                    out.user = Some(val);
                }
                rest = n2;
            }
            "--session" => {
                let (val, n2) = split_first_token(next)
                    .ok_or_else(|| "bg: missing value for --session".to_string())?;
                let id: u32 = val
                    .parse()
                    .map_err(|_| format!("bg: invalid session id '{}'", val))?;
                out.session_id = Some(id);
                rest = n2;
            }
            "--" => {
                rest = next;
                break;
            }
            _ => {
                break;
            }
        }
    }
    out.command = rest.trim().to_string();
    if out.command.is_empty() {
        return Err(format!("bg: missing command\n{}", usage_text()));
    }
    Ok(out)
}

pub fn run_runas_command(line: &str) -> RunasOutput {
    run_runas_command_in(line, None)
}

pub fn run_runas_command_in(line: &str, cwd: Option<&Path>) -> RunasOutput {
    let args = match parse_runas_command(line) {
        Ok(a) => a,
        Err(msg) => {
            return RunasOutput {
                stdout: Vec::new(),
                stderr: format!("{}\n", msg).into_bytes(),
                exit_code: 2,
            };
        }
    };
    if args.list_only {
        return match list_sessions() {
            Ok(list) => {
                let arr: Vec<Value> = list
                    .into_iter()
                    .map(|s| {
                        json!({
                            "session_id": s.session_id,
                            "domain": s.domain,
                            "username": s.username,
                            "state": s.state,
                        })
                    })
                    .collect();
                RunasOutput {
                    stdout: format!("{}\n", Value::Array(arr)).into_bytes(),
                    stderr: Vec::new(),
                    exit_code: 0,
                }
            }
            Err(e) => RunasOutput {
                stdout: Vec::new(),
                stderr: format!("runas-user: {}\n", e).into_bytes(),
                exit_code: 1,
            },
        };
    }
    execute_with_args(&args, cwd)
}

pub fn run_bg_command(line: &str, cwd: Option<&Path>) -> RunasOutput {
    let args = match parse_bg_command(line) {
        Ok(a) => a,
        Err(msg) => {
            return RunasOutput {
                stdout: Vec::new(),
                stderr: format!("{}\n", msg).into_bytes(),
                exit_code: 2,
            };
        }
    };
    execute_with_args(&args, cwd)
}

#[cfg(windows)]
pub fn run_desktop_launch_quiet(cli_args: &[String]) -> i32 { run_desktop_launch_inner(cli_args, false) }
pub fn run_desktop_launch(cli_args: &[String]) -> i32 { run_desktop_launch_inner(cli_args, true) }
fn run_desktop_launch_inner(cli_args: &[String], emit_json: bool) -> i32 {
    let mut session_id: Option<u32> = None;
    let mut expect_user: Option<String> = None;
    let mut i = 0;
    while i < cli_args.len() {
        match cli_args[i].as_str() {
            "--session" => {
                i += 1;
                if i >= cli_args.len() {
                    eprintln!("--desktop-launch: missing value for --session");
                    return 2;
                }
                match cli_args[i].parse::<u32>() {
                    Ok(id) => session_id = Some(id),
                    Err(_) => {
                        eprintln!("--desktop-launch: invalid session id '{}'", cli_args[i]);
                        return 2;
                    }
                }
            }
            "--expect-user" => {
                i += 1;
                if i >= cli_args.len() {
                    eprintln!("--desktop-launch: missing value for --expect-user");
                    return 2;
                }
                expect_user = Some(cli_args[i].clone());
            }
            "--" => {
                i += 1;
                break;
            }
            other if other.starts_with("--") => {
                eprintln!("--desktop-launch: unknown option '{}'", other);
                return 2;
            }
            _ => break,
        }
        i += 1;
    }
    if i >= cli_args.len() {
        eprintln!("Usage: --desktop-launch [--session <id>] [--expect-user <user>] <program> [args...]");
        return 2;
    }
    let program = &cli_args[i];
    let prog_args = &cli_args[i + 1..];

    #[cfg(windows)]
    {
        match desktop_launch_win(session_id, expect_user.as_deref(), program, prog_args) {
            Ok((pid, sid, user)) => { if !emit_json { return 0; }
                println!(
                    "{}",
                    json!({
                        "launched": true,
                        "pid": pid,
                        "session_id": sid,
                        "user": user,
                        "program": program,
                    })
                );
                0
            }
            Err(e) => {
                eprintln!("--desktop-launch: {}", e);
                1
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (session_id, expect_user, program, prog_args, emit_json);
        eprintln!("--desktop-launch is only supported on Windows");
        1
    }
}

#[cfg(not(windows))]
pub fn list_sessions() -> Result<Vec<SessionInfo>, String> {
    Err("WTS sessions are only available on Windows".to_string())
}

#[cfg(not(windows))]
fn execute_with_args(_args: &RunasArgs, _cwd: Option<&Path>) -> RunasOutput {
    RunasOutput {
        stdout: Vec::new(),
        stderr: b"runas-user/bg is only supported on Windows\n".to_vec(),
        exit_code: 1,
    }
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

#[cfg(windows)]
unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    use std::os::windows::ffi::OsStringExt;
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    std::ffi::OsString::from_wide(slice)
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
#[allow(non_upper_case_globals)]
fn wts_state_name(state: i32) -> &'static str {
    use windows_sys::Win32::System::RemoteDesktop::*;
    match state {
        WTSActive => "Active",
        WTSConnected => "Connected",
        WTSConnectQuery => "ConnectQuery",
        WTSShadow => "Shadow",
        WTSDisconnected => "Disconnected",
        WTSIdle => "Idle",
        WTSListen => "Listen",
        WTSReset => "Reset",
        WTSDown => "Down",
        WTSInit => "Init",
        _ => "Unknown",
    }
}

#[cfg(windows)]
pub fn list_sessions() -> Result<Vec<SessionInfo>, String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSDomainName, WTSEnumerateSessionsW, WTSFreeMemory, WTSQuerySessionInformationW,
        WTSUserName, WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW,
    };
    unsafe {
        let mut sessions_ptr: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut count: u32 = 0;
        if WTSEnumerateSessionsW(
            WTS_CURRENT_SERVER_HANDLE,
            0,
            1,
            &mut sessions_ptr,
            &mut count,
        ) == 0
        {
            return Err(format!("WTSEnumerateSessionsW failed: error {}", GetLastError()));
        }
        let mut out = Vec::new();
        let slice = std::slice::from_raw_parts(sessions_ptr, count as usize);
        for s in slice {
            if s.SessionId == 0 {
                continue;
            }
            let mut user_ptr: *mut u16 = std::ptr::null_mut();
            let mut user_bytes: u32 = 0;
            if WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                s.SessionId,
                WTSUserName,
                &mut user_ptr,
                &mut user_bytes,
            ) == 0
            {
                continue;
            }
            let username = wide_ptr_to_string(user_ptr);
            if !user_ptr.is_null() {
                WTSFreeMemory(user_ptr as *mut _);
            }
            if username.is_empty() {
                continue;
            }
            let mut dom_ptr: *mut u16 = std::ptr::null_mut();
            let mut dom_bytes: u32 = 0;
            let domain = if WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                s.SessionId,
                WTSDomainName,
                &mut dom_ptr,
                &mut dom_bytes,
            ) != 0
                && !dom_ptr.is_null()
            {
                let d = wide_ptr_to_string(dom_ptr);
                WTSFreeMemory(dom_ptr as *mut _);
                d
            } else {
                String::new()
            };
            out.push(SessionInfo {
                session_id: s.SessionId,
                domain,
                username,
                state: wts_state_name(s.State),
            });
        }
        WTSFreeMemory(sessions_ptr as *mut _);
        Ok(out)
    }
}

#[cfg(windows)]
fn resolve_target_token(args: &RunasArgs) -> Result<Option<windows_sys::Win32::Foundation::HANDLE>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, GetTokenInformation, LogonUserW, SecurityImpersonation, TokenLinkedToken,
        TokenPrimary, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT, TOKEN_ALL_ACCESS,
        TOKEN_LINKED_TOKEN,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };

    let needs_token = args.active || args.session_id.is_some() || args.user.is_some();
    if !needs_token {
        return Ok(None);
    }

    unsafe {
        let raw_token: HANDLE = if let Some(ref pwd) = args.password {
            let user_str = args
                .user
                .as_deref()
                .ok_or_else(|| "missing username for -p/--password".to_string())?;
            let (dom, usr) = match user_str.split_once('\\') {
                Some((d, u)) => (d, u),
                None => (".", user_str),
            };
            let usr_w = to_wide(usr);
            let dom_w = to_wide(dom);
            let pwd_w = to_wide(pwd);
            let mut tok: HANDLE = std::ptr::null_mut();
            if LogonUserW(
                usr_w.as_ptr(),
                dom_w.as_ptr(),
                pwd_w.as_ptr(),
                LOGON32_LOGON_INTERACTIVE,
                LOGON32_PROVIDER_DEFAULT,
                &mut tok,
            ) == 0
            {
                return Err(format!("LogonUserW failed for '{}': error {}", user_str, GetLastError()));
            }
            tok
        } else {
            let sessions = list_sessions()?;
            let target_sid = if let Some(sid) = args.session_id {
                if sid == 0 {
                    return Err("Session 0 is not a valid interactive user session".to_string());
                }
                sid
            } else if args.active {
                let console = WTSGetActiveConsoleSessionId();
                if console != 0xFFFF_FFFF && sessions.iter().any(|s| s.session_id == console) {
                    console
                } else {
                    sessions
                        .iter()
                        .find(|s| s.state == "Active")
                        .or_else(|| sessions.first())
                        .map(|s| s.session_id)
                        .ok_or_else(|| "no logged-on Windows user session found".to_string())?
                }
            } else {
                let want = args.user.as_deref().unwrap_or("");
                sessions
                    .iter()
                    .find(|s| {
                        s.username.eq_ignore_ascii_case(want)
                            || format!("{}\\{}", s.domain, s.username).eq_ignore_ascii_case(want)
                    })
                    .map(|s| s.session_id)
                    .ok_or_else(|| format!("no logged-on session found for user '{}'", want))?
            };

            let mut tok: HANDLE = std::ptr::null_mut();
            if WTSQueryUserToken(target_sid, &mut tok) == 0 {
                return Err(format!(
                    "WTSQueryUserToken(session={}) failed: error {} (requires LocalSystem/SeTcbPrivilege)",
                    target_sid,
                    GetLastError()
                ));
            }
            tok
        };

        // Optionally fetch elevated linked token if --admin
        let chosen = if args.admin {
            let mut linked = TOKEN_LINKED_TOKEN {
                LinkedToken: std::ptr::null_mut(),
            };
            let mut ret_len: u32 = 0;
            if GetTokenInformation(
                raw_token,
                TokenLinkedToken,
                &mut linked as *mut _ as *mut _,
                std::mem::size_of::<TOKEN_LINKED_TOKEN>() as u32,
                &mut ret_len,
            ) != 0
                && !linked.LinkedToken.is_null()
            {
                CloseHandle(raw_token);
                linked.LinkedToken
            } else {
                raw_token
            }
        } else {
            raw_token
        };

        let mut primary: HANDLE = std::ptr::null_mut();
        if DuplicateTokenEx(
            chosen,
            TOKEN_ALL_ACCESS,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        ) == 0
        {
            let err = GetLastError();
            CloseHandle(chosen);
            return Err(format!("DuplicateTokenEx failed: error {}", err));
        }
        CloseHandle(chosen);
        Ok(Some(primary))
    }
}

#[cfg(windows)]
fn prepare_token_session(token: windows_sys::Win32::Foundation::HANDLE, in_session: bool) -> Result<(), String> {
    use windows_sys::Win32::Security::{GetTokenInformation, SetTokenInformation, TokenSessionId};
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut current_sid: u32 = 0;
    let mut target_sid: u32 = 0;
    let mut len = 0;
    let size = std::mem::size_of::<u32>() as u32;
    unsafe {
        if ProcessIdToSessionId(std::process::id(), &mut current_sid) == 0
            || GetTokenInformation(token, TokenSessionId, (&mut target_sid as *mut u32).cast(), size, &mut len) == 0
        {
            return Err(format!("cannot determine process/token session: {}", std::io::Error::last_os_error()));
        }
        if current_sid != target_sid {
            // The account token and the desktop session are separate choices.
            // Windows cannot inherit redirected stdio across desktop sessions.
            if in_session {
                return Err("proc: redirected stdio cannot cross Windows desktop sessions; omit inSession to select only the user token".to_string());
            }
            if SetTokenInformation(token, TokenSessionId, (&current_sid as *const u32).cast(), size) == 0 {
                return Err(format!("cannot bind user token to exec session: {}", std::io::Error::last_os_error()));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn quote_cmd_arg(s: &str) -> String {
    if !s.is_empty() && !s.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return s.to_string();
    }
    let mut out = String::from("\"");
    let mut bs = 0usize;
    for c in s.chars() {
        if c == '\\' {
            bs += 1;
        } else if c == '"' {
            for _ in 0..(bs * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            bs = 0;
        } else {
            for _ in 0..bs {
                out.push('\\');
            }
            bs = 0;
            out.push(c);
        }
    }
    for _ in 0..(bs * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(windows)]
fn execute_with_args(args: &RunasArgs, cwd: Option<&Path>) -> RunasOutput {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, SetHandleInformation, GENERIC_READ, HANDLE, HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, CreateProcessW, GetExitCodeProcess, WaitForSingleObject,
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
        STARTF_USESTDHANDLES, STARTUPINFOW,
    };

    let token_opt = match resolve_target_token(args) {
        Ok(t) => t,
        Err(e) => {
            return RunasOutput {
                stdout: Vec::new(),
                stderr: format!("runas: {}\n", e).into_bytes(),
                exit_code: 1,
            };
        }
    };

    if let Some(tok) = token_opt {
        if !args.in_session {
            if let Err(e) = prepare_token_session(tok, false) {
                unsafe { CloseHandle(tok); }
                return RunasOutput { stdout: Vec::new(), stderr: format!("runas: {}\n", e).into_bytes(), exit_code: 1 };
            }
        }
    }
    use std::os::windows::ffi::OsStrExt;
    let cwd_w = cwd.map(|p| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>());
    let cwd_ptr = cwd_w.as_ref().map_or(std::ptr::null(), |p| p.as_ptr());
    let cmdline = build_runas_cmdline(&args.command);
    let mut cmd_w = to_wide(&cmdline);

    unsafe {
        let mut env_block: *mut core::ffi::c_void = std::ptr::null_mut();
        let base_env = if let Some(tok) = token_opt {
            if CreateEnvironmentBlock(&mut env_block, tok, 0) == 0 {
                let err = std::io::Error::last_os_error();
                CloseHandle(tok);
                return RunasOutput { stdout: Vec::new(), stderr: format!("runas: could not load target user environment: {}\n", err).into_bytes(), exit_code: 1 };
            }
            let entries = parse_env_block_wide(env_block);
            DestroyEnvironmentBlock(env_block);
            entries
        } else {
            std::env::vars().collect()
        };
        let mut unicode_env = build_merged_unicode_env_block(base_env, &Default::default(), &Default::default());

        let mut sa_inherit = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };

        let nul_w = to_wide("NUL");
        let nul_in = CreateFileW(
            nul_w.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &mut sa_inherit,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );

        let mut out_rd: HANDLE = std::ptr::null_mut();
        let mut out_wr: HANDLE = std::ptr::null_mut();
        let mut err_rd: HANDLE = std::ptr::null_mut();
        let mut err_wr: HANDLE = std::ptr::null_mut();
        let mut log_handle: HANDLE = INVALID_HANDLE_VALUE;

        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES;
        si.wShowWindow = 0; // SW_HIDE
        si.hStdInput = nul_in;

        let mut desktop_w = if args.in_session {
            to_wide(r"winsta0\default")
        } else {
            Vec::new()
        };
        if !desktop_w.is_empty() {
            si.lpDesktop = desktop_w.as_mut_ptr();
        }

        if args.detach {
            let log_target = args.log_path.as_deref().unwrap_or("NUL");
            let log_w = match (cwd, args.log_path.as_deref()) {
                (Some(cwd), Some(log)) if !log.eq_ignore_ascii_case("NUL") => {
                    cwd.join(log).as_os_str().encode_wide().chain(Some(0)).collect()
                }
                _ => to_wide(log_target),
            };
            log_handle = CreateFileW(
                log_w.as_ptr(),
                FILE_APPEND_DATA,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &mut sa_inherit,
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            );
            if log_handle == INVALID_HANDLE_VALUE {
                let err = GetLastError();
                if nul_in != INVALID_HANDLE_VALUE {
                    CloseHandle(nul_in);
                }
                if let Some(tok) = token_opt {
                    CloseHandle(tok);
                }
                return RunasOutput {
                    stdout: Vec::new(),
                    stderr: format!("bg: failed to open log '{}': error {}\n", log_target, err)
                        .into_bytes(),
                    exit_code: 1,
                };
            }
            si.hStdOutput = log_handle;
            si.hStdError = log_handle;
        } else {
            if CreatePipe(&mut out_rd, &mut out_wr, &mut sa_inherit, 0) == 0
                || CreatePipe(&mut err_rd, &mut err_wr, &mut sa_inherit, 0) == 0
            {
                let err = GetLastError();
                if !out_rd.is_null() { CloseHandle(out_rd); }
                if !out_wr.is_null() { CloseHandle(out_wr); }
                if !err_rd.is_null() { CloseHandle(err_rd); }
                if !err_wr.is_null() { CloseHandle(err_wr); }
                if nul_in != INVALID_HANDLE_VALUE { CloseHandle(nul_in); }
                if let Some(tok) = token_opt { CloseHandle(tok); }
                return RunasOutput {
                    stdout: Vec::new(),
                    stderr: format!("runas-user: CreatePipe failed: error {}\n", err).into_bytes(),
                    exit_code: 1,
                };
            }
            SetHandleInformation(out_rd, HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(err_rd, HANDLE_FLAG_INHERIT, 0);
            si.hStdOutput = out_wr;
            si.hStdError = err_wr;
        }

        let mut flags: u32 = CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
        if args.detach {
            flags |= CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB;
        }

        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let mut spawn = |fl: u32, pi_out: &mut PROCESS_INFORMATION| -> i32 {
            if let Some(tok) = token_opt {
                CreateProcessAsUserW(
                    tok,
                    std::ptr::null(),
                    cmd_w.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    fl,
                    unicode_env.as_mut_ptr().cast(),
                    cwd_ptr,
                    &si,
                    pi_out,
                )
            } else {
                CreateProcessW(
                    std::ptr::null(),
                    cmd_w.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    fl,
                    unicode_env.as_mut_ptr().cast(),
                    cwd_ptr,
                    &si,
                    pi_out,
                )
            }
        };

        let mut ok = spawn(flags, &mut pi);
        if ok == 0 && (flags & CREATE_BREAKAWAY_FROM_JOB) != 0 {
            // Fallback if current job disallows breakaway
            ok = spawn(flags & !CREATE_BREAKAWAY_FROM_JOB, &mut pi);
        }

        let spawn_error = (ok == 0).then(|| std::io::Error::last_os_error());
        if nul_in != INVALID_HANDLE_VALUE { CloseHandle(nul_in); }
        if log_handle != INVALID_HANDLE_VALUE { CloseHandle(log_handle); }
        if !out_wr.is_null() { CloseHandle(out_wr); }
        if !err_wr.is_null() { CloseHandle(err_wr); }
        if let Some(tok) = token_opt { CloseHandle(tok); }

        if let Some(err) = spawn_error {
            if !out_rd.is_null() { CloseHandle(out_rd); }
            if !err_rd.is_null() { CloseHandle(err_rd); }
            return RunasOutput {
                stdout: Vec::new(),
                stderr: format!("runas: CreateProcess failed: error {}\n", err).into_bytes(),
                exit_code: 1,
            };
        }

        if args.detach {
            let pid = pi.dwProcessId;
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            let mut obj = json!({
                "detached": true,
                "pid": pid,
            });
            if let Some(ref lp) = args.log_path {
                if let Some(m) = obj.as_object_mut() {
                    m.insert("log".to_string(), Value::String(lp.clone()));
                }
            }
            return RunasOutput {
                stdout: format!("{}\n", obj).into_bytes(),
                stderr: Vec::new(),
                exit_code: 0,
            };
        }

        let read_all = |h: HANDLE| -> Vec<u8> {
            let mut data = Vec::new();
            let mut buf = [0u8; 16384];
            let mut got: u32 = 0;
            while ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            ) != 0
                && got > 0
            {
                data.extend_from_slice(&buf[..got as usize]);
            }
            CloseHandle(h);
            data
        };

        let out_raw = out_rd as usize;
        let err_raw = err_rd as usize;
        let t_out = std::thread::spawn(move || read_all(out_raw as HANDLE));
        let t_err = std::thread::spawn(move || read_all(err_raw as HANDLE));

        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut exit_code: u32 = 1;
        GetExitCodeProcess(pi.hProcess, &mut exit_code);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);

        let stdout = t_out.join().unwrap_or_default();
        let stderr = t_err.join().unwrap_or_default();
        RunasOutput {
            stdout,
            stderr,
            exit_code,
        }
    }
}

#[cfg(windows)]
fn desktop_launch_win(
    explicit_sid: Option<u32>,
    expect_user: Option<&str>,
    program: &str,
    prog_args: &[String],
) -> Result<(u32, u32, String), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ALL_ACCESS,
    };
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT,
        PROCESS_INFORMATION, STARTUPINFOW,
    };

    let sessions = list_sessions()?;
    let target_sid = match explicit_sid {
        Some(0) => return Err("Session 0 is rejected for --desktop-launch".to_string()),
        Some(sid) => sid,
        None => {
            if let Some(exp) = expect_user {
                let matches_exp = |d: &str, u: &str| {
                    u.eq_ignore_ascii_case(exp) || format!("{}\\{}", d, u).eq_ignore_ascii_case(exp)
                };
                sessions
                    .iter()
                    .find(|s| matches_exp(&s.domain, &s.username) && s.state == "Active")
                    .or_else(|| sessions.iter().find(|s| matches_exp(&s.domain, &s.username)))
                    .map(|s| s.session_id)
                    .ok_or_else(|| format!("no logged-on session found for expected user '{}'", exp))?
            } else {
                let c = unsafe { WTSGetActiveConsoleSessionId() };
                if c != 0 && c != 0xFFFF_FFFF && sessions.iter().any(|s| s.session_id == c && s.state == "Active") {
                    c
                } else {
                    sessions
                        .iter()
                        .find(|s| s.state == "Active")
                        .or_else(|| if c != 0 && c != 0xFFFF_FFFF { sessions.iter().find(|s| s.session_id == c) } else { None })
                        .or_else(|| sessions.first())
                        .map(|s| s.session_id)
                        .ok_or_else(|| "no active desktop session available".to_string())?
                }
            }
        }
    };

    let sinfo = sessions
        .iter()
        .find(|s| s.session_id == target_sid)
        .ok_or_else(|| format!("session {} has no logged-on user", target_sid))?;

    if let Some(exp) = expect_user {
        let full = format!("{}\\{}", sinfo.domain, sinfo.username);
        if !sinfo.username.eq_ignore_ascii_case(exp) && !full.eq_ignore_ascii_case(exp) {
            return Err(format!(
                "session {} belongs to '{}', not expected user '{}'",
                target_sid, full, exp
            ));
        }
    }

    let mut cmdline = quote_cmd_arg(program);
    for a in prog_args {
        cmdline.push(' ');
        cmdline.push_str(&quote_cmd_arg(a));
    }
    let mut cmd_w = to_wide(&cmdline);
    let mut desktop_w = to_wide(r"winsta0\default");

    unsafe {
        let mut raw_tok: HANDLE = std::ptr::null_mut();
        if WTSQueryUserToken(target_sid, &mut raw_tok) == 0 {
            return Err(format!(
                "WTSQueryUserToken({}) failed: error {}",
                target_sid,
                GetLastError()
            ));
        }
        let mut primary: HANDLE = std::ptr::null_mut();
        if DuplicateTokenEx(
            raw_tok,
            TOKEN_ALL_ACCESS,
            std::ptr::null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        ) == 0
        {
            let err = GetLastError();
            CloseHandle(raw_tok);
            return Err(format!("DuplicateTokenEx failed: error {}", err));
        }
        CloseHandle(raw_tok);

        let mut env_block: *mut core::ffi::c_void = std::ptr::null_mut();
        let _ = CreateEnvironmentBlock(&mut env_block, primary, 0);

        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop_w.as_mut_ptr();

        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let mut flags = CREATE_NEW_PROCESS_GROUP;
        if !env_block.is_null() {
            flags |= CREATE_UNICODE_ENVIRONMENT;
        }
        let ok = CreateProcessAsUserW(
            primary,
            std::ptr::null(),
            cmd_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            flags,
            env_block,
            std::ptr::null(),
            &si,
            &mut pi,
        );
        if !env_block.is_null() {
            DestroyEnvironmentBlock(env_block);
        }
        CloseHandle(primary);

        if ok == 0 {
            return Err(format!(
                "CreateProcessAsUserW failed: error {}",
                GetLastError()
            ));
        }
        let pid = pi.dwProcessId;
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        let owner = if sinfo.domain.is_empty() {
            sinfo.username.clone()
        } else {
            format!("{}\\{}", sinfo.domain, sinfo.username)
        };
        Ok((pid, target_sid, owner))
    }
}


fn build_runas_cmdline(command: &str) -> String {
    let trimmed = command.trim();
    if crate::qjs_io::command_contains_qjs(trimmed) {
        if let Ok(exe) = std::env::current_exe() {
            // Avoid Windows CreateProcessW 32,767-char command-line limit when script > 16KB
            if trimmed.len() > 16_000 {
                let dir = crate::sftp::default_transfer_dir();
                let _ = std::fs::create_dir_all(&dir);
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let tmp = dir.join(format!("db-qjs-runas-{}-{}.cmd.txt", std::process::id(), ts));
                if std::fs::write(&tmp, trimmed.as_bytes()).is_ok() {
                    return format!("\"{}\" --qjs-exec-file \"{}\"", exe.display(), tmp.display());
                }
            }
            let b64 = crate::qjs::b64_encode(trimmed.as_bytes());
            return format!("\"{}\" --qjs-exec-b64 {}", exe.display(), b64);
        }
    }
    format!(r#"C:\Windows\System32\cmd.exe /d /c {}"#, command)
}


fn quote_arg_portable(s: &str) -> String {
    if !s.is_empty() && !s.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return s.to_string();
    }
    let mut out = String::from("\"");
    let mut bs = 0usize;
    for c in s.chars() {
        if c == '\\' {
            bs += 1;
        } else if c == '"' {
            for _ in 0..(bs * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            bs = 0;
        } else {
            for _ in 0..bs {
                out.push('\\');
            }
            bs = 0;
            out.push(c);
        }
    }
    for _ in 0..(bs * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(windows)]
fn extract_os_cmdline_tail(skip_tokens: usize) -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCommandLineW() -> *const u16;
    }
    let raw = unsafe { wide_ptr_to_string(GetCommandLineW()) };
    let mut rest = raw.trim_start();
    for _ in 0..skip_tokens {
        if rest.is_empty() {
            return Some(String::new());
        }
        let mut i = 0usize;
        let mut in_quotes = false;
        while i < rest.len() {
            let ch = rest[i..].chars().next().unwrap();
            if ch == '"' {
                in_quotes = !in_quotes;
                i += ch.len_utf8();
            } else if !in_quotes && matches!(ch, ' ' | '\t') {
                break;
            } else {
                i += ch.len_utf8();
            }
        }
        rest = rest[i..].trim_start();
    }
    Some(rest.to_string())
}

#[cfg(not(windows))]
fn extract_os_cmdline_tail(_skip_tokens: usize) -> Option<String> {
    None
}

pub fn run_runas_cli_entry(cli_args: &[String], skip: usize) -> i32 {
    use std::io::Write;
    let tail = extract_os_cmdline_tail(skip)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            cli_args
                .iter()
                .map(|a| quote_arg_portable(a))
                .collect::<Vec<_>>()
                .join(" ")
        });
    let full = if tail.is_empty() {
        "runas-user".to_string()
    } else {
        format!("runas-user {}", tail)
    };
    let out = run_runas_command(&full);
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.exit_code as i32
}

pub fn run_bg_cli_entry(cli_args: &[String], skip: usize) -> i32 {
    use std::io::Write;
    let tail = extract_os_cmdline_tail(skip)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            cli_args
                .iter()
                .map(|a| quote_arg_portable(a))
                .collect::<Vec<_>>()
                .join(" ")
        });
    let full = if tail.is_empty() {
        "bg".to_string()
    } else {
        format!("bg {}", tail)
    };
    let out = run_bg_command(&full, None);
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.exit_code as i32
}

pub fn resolve_policy_session_id(policy: &str, ssh_user: &str) -> Result<Option<u32>, String> {
    if policy.eq_ignore_ascii_case("system") {
        return Ok(None);
    }
    let sessions = list_sessions()?;
    let matching_user = |want: &str| {
        sessions.iter().find(|s| {
            s.username.eq_ignore_ascii_case(want)
                || format!("{}\\{}", s.domain, s.username).eq_ignore_ascii_case(want)
        })
    };
    let active = || sessions.iter().find(|s| s.state == "Active");
    let session = if policy.eq_ignore_ascii_case("match-ssh-user") {
        matching_user(ssh_user)
    } else if policy.eq_ignore_ascii_case("auto") {
        matching_user(ssh_user).or_else(active)
    } else if policy.eq_ignore_ascii_case("active") {
        active()
    } else {
        matching_user(policy)
    };
    session.map(|s| Some(s.session_id))
        .ok_or_else(|| format!("no logged-on session for token policy '{}'; use --system to select the service token", policy))
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct NativeProcSpec {
    pub file: String,
    pub args: Vec<String>,
    #[cfg(windows)]
    pub raw_tail: Option<String>,
    pub cwd: Option<std::path::PathBuf>,
    pub env: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub env_unset: std::collections::HashSet<String>,
    pub stdin_bytes: Vec<u8>,
    pub user: Option<String>,
    pub session: Option<u32>,
    pub active: bool,
    pub elevated: bool,
    pub in_session: bool,
    pub bg: bool,
    pub timeout_ms: Option<u64>,
    pub stdout_path: Option<std::path::PathBuf>,
    pub stderr_path: Option<std::path::PathBuf>,
}

fn proc_search_path(spec: &NativeProcSpec) -> Option<&str> {
    spec.env.iter().find(|(k, _)| crate::qjs::env_key_eq(k, if cfg!(windows) { "Path" } else { "PATH" }))
        .map(|(_, value)| value.as_str()).or_else(|| spec.env_unset.iter().any(|k| crate::qjs::env_key_eq(k, if cfg!(windows) { "Path" } else { "PATH" })).then_some(""))
}

fn resolve_executable_for_proc(file: &str, eff_cwd: &std::path::Path, path: Option<&str>) -> String {
    let trimmed = file;
    let p = std::path::Path::new(trimmed);
    if p.is_absolute() || trimmed.contains('\\') || trimmed.contains('/') {
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            eff_cwd.join(p)
        };
        if full.is_file() {
            return full.to_string_lossy().into_owned();
        }
        #[cfg(windows)]
        {
            if full.extension().is_none() {
                let with_exe = full.with_extension("exe");
                if with_exe.is_file() {
                    return with_exe.to_string_lossy().into_owned();
                }
            }
        }
        return full.to_string_lossy().into_owned();
    }

    let live_path;
    let path_str = match path {
        Some(p) => p,
        None => { live_path = crate::sysinfo::live_path(); &live_path }
    };
    #[cfg(windows)]
    let sep = ';';
    #[cfg(not(windows))]
    let sep = ':';

    #[cfg(windows)]
    let exts: &[&str] = if trimmed.contains('.') { &[""] } else { &[".exe", ".com", ""] };
    #[cfg(not(windows))]
    let exts: &[&str] = &[""];

    for dir in std::iter::once(eff_cwd.to_string_lossy().into_owned())
        .chain(path_str.split(sep).map(|s| s.trim().to_string()))
    {
        if dir.is_empty() {
            continue;
        }
        for ext in exts {
            let cand = std::path::Path::new(&dir).join(format!("{}{}", trimmed, ext));
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    trimmed.to_string()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProcRequest {
    file: String,
    args: Vec<String>,
    cwd: Option<String>,
    env: std::collections::HashMap<String, String>,
    stdin_b64: String,
    user: Option<String>,
    session: Option<u32>,
    active: bool,
    elevated: bool,
    in_session: bool,
    bg: bool,
    timeout_ms: Option<u64>,
    stdout_path: Option<String>,
    stderr_path: Option<String>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct NativeProcOutput {
    pub pid: u32,
    pub detached: bool,
    pub timed_out: bool,
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub fn run_native_proc_json(req_json: &str, default_cwd: &Path, changes: &crate::qjs::ProcEnvironment) -> Result<String, String> {
    let req: ProcRequest = serde_json::from_str(req_json)
        .map_err(|e| format!("proc: invalid options: {}", e))?;
    if req.file.is_empty() || req.file.contains('\0') || req.args.iter().any(|a| a.contains('\0')) {
        return Err("proc: file must be non-empty and argv cannot contain NUL".to_string());
    }
    if req.env.iter().any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0')) {
        return Err("proc: invalid environment entry".to_string());
    }
    let cwd = match req.cwd {
        Some(cwd) if cwd.is_empty() || cwd.contains('\0') => return Err("proc: invalid cwd".to_string()),
        Some(cwd) => default_cwd.join(cwd),
        None => default_cwd.to_path_buf(),
    };
    let output_path = |name, raw: Option<String>| -> Result<_, String> {
        raw.map(|path| {
            if path.is_empty() || path.contains('\0') {
                Err(format!("proc: invalid {}", name))
            } else {
                Ok(cwd.join(path))
            }
        }).transpose()
    };
    if req.bg && (!req.stdin_b64.is_empty() || req.timeout_ms.is_some()) {
        return Err("proc: stdin and timeoutMs require a synchronous process (bg: false)".to_string());
    }
    let stdout_path = output_path("stdoutPath", req.stdout_path)?;
    let stderr_path = output_path("stderrPath", req.stderr_path)?;
    let mut env = changes.set.clone();
    let mut env_unset = changes.unset.clone();
    for (k, v) in req.env {
        env.retain(|key, _| !crate::qjs::env_key_eq(key, &k));
        env_unset.retain(|key| !crate::qjs::env_key_eq(key, &k));
        env.insert(k, v);
    }
    let spec = NativeProcSpec {
        file: req.file,
        args: req.args,
        cwd: Some(cwd),
        env,
        env_unset,
        stdin_bytes: crate::qjs::b64_decode(&req.stdin_b64)?,
        user: req.user,
        session: req.session,
        active: req.active,
        elevated: req.elevated,
        in_session: req.in_session,
        bg: req.bg,
        timeout_ms: req.timeout_ms,
        stdout_path,
        stderr_path,
        ..Default::default()
    };
    let out = run_native_proc(&spec)?;
    Ok(json!({
        "ok": out.exit_code == 0,
        "detached": out.detached,
        "pid": out.pid,
        "exit_code": out.exit_code,
        "timedOut": out.timed_out,
        "stdout": String::from_utf8_lossy(&out.stdout),
        "stderr": String::from_utf8_lossy(&out.stderr),
        "stdoutB64": crate::qjs::b64_encode(&out.stdout),
        "stderrB64": crate::qjs::b64_encode(&out.stderr),
    }).to_string())
}

fn write_proc_output(spec: &NativeProcSpec, stdout: &[u8], stderr: &[u8]) -> Result<(), String> {
    fn write(path: &Path, key: &str, data: &[u8]) -> Result<(), String> {
        std::fs::write(path, data)
            .map_err(|e| format!("proc: cannot write {} '{}': {}", key, path.display(), e))
    }
    match (&spec.stdout_path, &spec.stderr_path) {
        (Some(a), Some(b)) if a == b => write(a, "stdoutPath/stderrPath", &[stdout, stderr].concat()),
        (a, b) => {
            if let Some(path) = a { write(path, "stdoutPath", stdout)?; }
            if let Some(path) = b { write(path, "stderrPath", stderr)?; }
            Ok(())
        }
    }
}

#[cfg(not(windows))]
pub fn run_native_proc(spec: &NativeProcSpec) -> Result<NativeProcOutput, String> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if spec.active || spec.session.is_some() || spec.user.is_some() {
        return Err("proc: user/session switching is only supported on Windows".to_string());
    }
    let cwd = spec
        .cwd
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")));
    let exe = resolve_executable_for_proc(&spec.file, &cwd, proc_search_path(spec));
    let mut cmd = Command::new(&exe);
    cmd.args(&spec.args).current_dir(&cwd);
    for k in &spec.env_unset { cmd.env_remove(k); }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }

    if spec.bg {
        cmd.stdin(Stdio::null());
        if let Some(ref sp) = spec.stdout_path {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(sp)
                .map_err(|e| format!("proc: cannot open stdoutPath '{}': {}", sp.display(), e))?;
            cmd.stdout(Stdio::from(f));
        } else {
            cmd.stdout(Stdio::null());
        }
        if let Some(ref ep) = spec.stderr_path {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(ep)
                .map_err(|e| format!("proc: cannot open stderrPath '{}': {}", ep.display(), e))?;
            cmd.stderr(Stdio::from(f));
        } else if let Some(ref sp) = spec.stdout_path {
            let f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(sp)
                .map_err(|e| format!("proc: cannot open stdoutPath '{}': {}", sp.display(), e))?;
            cmd.stderr(Stdio::from(f));
        } else {
            cmd.stderr(Stdio::null());
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("proc: failed to spawn '{}': {}", exe, e))?;
        let pid = child.id();
        std::thread::spawn(move || {
            let mut child = child;
            let _ = child.wait(); // reap a detached POSIX child
        });
        return Ok(NativeProcOutput { pid, detached: true, ..Default::default() });
    }

    cmd.stdin(if spec.stdin_bytes.is_empty() {
        Stdio::null()
    } else {
        Stdio::piped()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("proc: failed to spawn '{}': {}", exe, e))?;
    let pid = child.id();
    if !spec.stdin_bytes.is_empty() {
        if let Some(mut sin) = child.stdin.take() {
            let payload = spec.stdin_bytes.clone();
            std::thread::spawn(move || {
                let _ = sin.write_all(&payload);
            });
        }
    }
    let mut out_pipe = child.stdout.take().expect("piped stdout");
    let mut err_pipe = child.stderr.take().expect("piped stderr");
    let t_out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        out_pipe.read_to_end(&mut bytes).map(|_| bytes)
    });
    let t_err = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        err_pipe.read_to_end(&mut bytes).map(|_| bytes)
    });

    let mut timed_out = false;
    let status = if let Some(ms) = spec.timeout_ms {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        let _ = child.kill();
                        break child.wait().map_err(|e| e.to_string())?;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(format!("proc: wait failed: {}", e)),
            }
        }
    } else {
        child.wait().map_err(|e| format!("proc: wait failed: {}", e))?
    };

    let stdout = t_out.join().expect("stdout reader").map_err(|e| format!("proc: read stdout: {}", e))?;
    let stderr = t_err.join().expect("stderr reader").map_err(|e| format!("proc: read stderr: {}", e))?;
    write_proc_output(spec, &stdout, &stderr)?;
    let exit_code = if timed_out { 124 } else { status.code().unwrap_or(1) };
    Ok(NativeProcOutput { pid, detached: false, timed_out, exit_code, stdout, stderr })
}

#[cfg(windows)]
unsafe fn parse_env_block_wide(ptr: *const core::ffi::c_void) -> Vec<(String, String)> {
    use std::os::windows::ffi::OsStringExt;
    if ptr.is_null() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let mut p = ptr as *const u16;
    while *p != 0 {
        let mut len = 0usize;
        while *p.add(len) != 0 {
            len += 1;
        }
        let s = std::ffi::OsString::from_wide(std::slice::from_raw_parts(p, len))
            .to_string_lossy()
            .into_owned();
        if let Some(eq) = s.get(1..).and_then(|sub| sub.find('=').map(|idx| idx + 1)) {
            entries.push((s[..eq].to_string(), s[eq + 1..].to_string()));
        }
        p = p.add(len + 1);
    }
    entries
}

#[cfg(windows)]
fn build_merged_unicode_env_block(
    base_entries: Vec<(String, String)>,
    extra: &std::collections::HashMap<String, String>,
    unset: &std::collections::HashSet<String>,
) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut merged: Vec<(String, String)> = base_entries;
    let live_p = crate::sysinfo::live_path();
    let upsert = |list: &mut Vec<(String, String)>, key: &str, val: String| {
        if let Some(existing) = list.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
            existing.1 = val;
        } else {
            list.push((key.to_string(), val));
        }
    };
    if !live_p.is_empty() {
        if let Some((_, cur_p)) = merged.iter().find(|(k, _)| k.eq_ignore_ascii_case("Path")) {
            let mut combined = cur_p.clone();
            for seg in live_p.split(';') {
                let s = seg.trim();
                if !s.is_empty() && !combined.split(';').any(|x| x.trim().eq_ignore_ascii_case(s)) {
                    if !combined.ends_with(';') && !combined.is_empty() {
                        combined.push(';');
                    }
                    combined.push_str(s);
                }
            }
            upsert(&mut merged, "Path", combined);
        } else {
            upsert(&mut merged, "Path", live_p);
        }
    }
    merged.retain(|(k, _)| !unset.iter().any(|key| key.eq_ignore_ascii_case(k)));
    for (k, v) in extra {
        upsert(&mut merged, k, v.clone());
    }
    merged.sort_by(|a, b| a.0.to_ascii_uppercase().cmp(&b.0.to_ascii_uppercase()));
    let mut wide: Vec<u16> = Vec::new();
    for (k, v) in merged {
        let entry = format!("{}={}", k, v);
        wide.extend(std::ffi::OsStr::new(&entry).encode_wide());
        wide.push(0);
    }
    wide.push(0);
    wide
}

#[cfg(windows)]
pub fn run_native_proc(spec: &NativeProcSpec) -> Result<NativeProcOutput, String> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, SetHandleInformation, GENERIC_READ, HANDLE, HANDLE_FLAG_INHERIT,
        ERROR_BROKEN_PIPE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, WriteFile, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_ALWAYS, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, CreateProcessW, GetExitCodeProcess, TerminateProcess,
        WaitForSingleObject, CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        CREATE_UNICODE_ENVIRONMENT, INFINITE, PROCESS_INFORMATION, STARTF_USESHOWWINDOW,
        STARTF_USESTDHANDLES, STARTUPINFOW,
    };

    let cwd = spec
        .cwd
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(r"C:\")));
    let exe_resolved = resolve_executable_for_proc(&spec.file, &cwd, proc_search_path(spec));
    let mut cmdline = quote_cmd_arg(&exe_resolved);
    for a in &spec.args {
        cmdline.push(' ');
        cmdline.push_str(&quote_cmd_arg(a));
    }
    if let Some(raw) = &spec.raw_tail {
        cmdline.push(' ');
        cmdline.push_str(raw);
    }
    let mut cmd_w = to_wide(&cmdline);
    let cwd_w = to_wide(&cwd.to_string_lossy());

    let runas_args = RunasArgs {
        admin: spec.elevated,
        in_session: spec.in_session,
        detach: spec.bg,
        active: spec.active,
        session_id: spec.session,
        user: spec.user.clone(),
        ..Default::default()
    };
    let token_opt = resolve_target_token(&runas_args)?;
    if let Some(tok) = token_opt {
        if let Err(e) = prepare_token_session(tok, spec.in_session) {
            unsafe { CloseHandle(tok); }
            return Err(e);
        }
    }

    unsafe {
        let base_env_entries: Vec<(String, String)> = if let Some(tok) = token_opt {
            let mut raw_blk: *mut core::ffi::c_void = std::ptr::null_mut();
            if CreateEnvironmentBlock(&mut raw_blk, tok, 0) == 0 {
                let err = std::io::Error::last_os_error();
                CloseHandle(tok);
                return Err(format!("proc: could not load target user environment: {}", err));
            }
            let entries = parse_env_block_wide(raw_blk);
            DestroyEnvironmentBlock(raw_blk);
            entries
        } else {
            std::env::vars().collect()
        };
        let mut unicode_env = build_merged_unicode_env_block(base_env_entries, &spec.env, &spec.env_unset);

        let mut sa_inherit = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };

        let nul_w = to_wide("NUL");
        let mut in_rd: HANDLE = INVALID_HANDLE_VALUE;
        let mut in_wr: HANDLE = std::ptr::null_mut();
        if spec.bg || spec.stdin_bytes.is_empty() {
            in_rd = CreateFileW(
                nul_w.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &mut sa_inherit,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            );
        } else {
            if CreatePipe(&mut in_rd, &mut in_wr, &mut sa_inherit, 0) == 0 {
                if let Some(tok) = token_opt {
                    CloseHandle(tok);
                }
                return Err(format!("proc: CreatePipe(stdin) failed: error {}", GetLastError()));
            }
            SetHandleInformation(in_wr, HANDLE_FLAG_INHERIT, 0);
        }

        if in_rd == INVALID_HANDLE_VALUE {
            let err = std::io::Error::last_os_error();
            if let Some(tok) = token_opt { CloseHandle(tok); }
            return Err(format!("proc: cannot open NUL for stdin: {}", err));
        }
        let mut out_rd: HANDLE = std::ptr::null_mut();
        let mut out_wr: HANDLE = std::ptr::null_mut();
        let mut err_rd: HANDLE = std::ptr::null_mut();
        let mut err_wr: HANDLE = std::ptr::null_mut();
        let mut bg_out_h: HANDLE = INVALID_HANDLE_VALUE;
        let mut bg_err_h: HANDLE = INVALID_HANDLE_VALUE;

        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        si.dwFlags = STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES;
        si.wShowWindow = 0;
        si.hStdInput = in_rd;

        let mut desktop_w = if spec.in_session {
            to_wide(r"winsta0\default")
        } else {
            Vec::new()
        };
        if !desktop_w.is_empty() {
            si.lpDesktop = desktop_w.as_mut_ptr();
        }

        let open_append = |target: &str, option: &str, sa: &mut SECURITY_ATTRIBUTES| -> Result<HANDLE, String> {
            let tw = to_wide(target);
            let h = CreateFileW(
                tw.as_ptr(),
                FILE_APPEND_DATA,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                sa,
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                Err(format!("proc: cannot open {} '{}': error {}", option, target, GetLastError()))
            } else {
                Ok(h)
            }
        };

        if spec.bg {
            let out_target = spec
                .stdout_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| "NUL".to_string());
            bg_out_h = match open_append(&out_target, "stdoutPath", &mut sa_inherit) {
                Ok(h) => h,
                Err(e) => {
                    if in_rd != INVALID_HANDLE_VALUE && !in_rd.is_null() { CloseHandle(in_rd); }
                    if let Some(tok) = token_opt { CloseHandle(tok); }
                    return Err(e);
                }
            };
            if let Some(ref ep) = spec.stderr_path {
                let err_str = ep.to_string_lossy().into_owned();
                if err_str.eq_ignore_ascii_case(&out_target) {
                    si.hStdOutput = bg_out_h;
                    si.hStdError = bg_out_h;
                } else {
                    bg_err_h = match open_append(&err_str, "stderrPath", &mut sa_inherit) {
                        Ok(h) => h,
                        Err(e) => {
                            CloseHandle(bg_out_h);
                            if in_rd != INVALID_HANDLE_VALUE && !in_rd.is_null() { CloseHandle(in_rd); }
                            if let Some(tok) = token_opt { CloseHandle(tok); }
                            return Err(e);
                        }
                    };
                    si.hStdOutput = bg_out_h;
                    si.hStdError = bg_err_h;
                }
            } else {
                si.hStdOutput = bg_out_h;
                si.hStdError = bg_out_h;
            }
        } else {
            if CreatePipe(&mut out_rd, &mut out_wr, &mut sa_inherit, 0) == 0
                || CreatePipe(&mut err_rd, &mut err_wr, &mut sa_inherit, 0) == 0
            {
                let err = GetLastError();
                if !out_rd.is_null() { CloseHandle(out_rd); }
                if !out_wr.is_null() { CloseHandle(out_wr); }
                if !err_rd.is_null() { CloseHandle(err_rd); }
                if !err_wr.is_null() { CloseHandle(err_wr); }
                if in_rd != INVALID_HANDLE_VALUE && !in_rd.is_null() { CloseHandle(in_rd); }
                if !in_wr.is_null() { CloseHandle(in_wr); }
                if let Some(tok) = token_opt { CloseHandle(tok); }
                return Err(format!("proc: CreatePipe failed: error {}", err));
            }
            SetHandleInformation(out_rd, HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(err_rd, HANDLE_FLAG_INHERIT, 0);
            si.hStdOutput = out_wr;
            si.hStdError = err_wr;
        }

        let mut flags: u32 = CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;
        if spec.bg {
            flags |= CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB;
        }

        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        let env_ptr = unicode_env.as_mut_ptr() as *mut core::ffi::c_void;
        let mut spawn_once = |fl: u32, pi_out: &mut PROCESS_INFORMATION| -> i32 {
            if let Some(tok) = token_opt {
                CreateProcessAsUserW(
                    tok,
                    std::ptr::null(),
                    cmd_w.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    fl,
                    env_ptr,
                    cwd_w.as_ptr(),
                    &si,
                    pi_out,
                )
            } else {
                CreateProcessW(
                    std::ptr::null(),
                    cmd_w.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    1,
                    fl,
                    env_ptr,
                    cwd_w.as_ptr(),
                    &si,
                    pi_out,
                )
            }
        };

        let mut ok = spawn_once(flags, &mut pi);
        if ok == 0 && (flags & CREATE_BREAKAWAY_FROM_JOB) != 0 {
            ok = spawn_once(flags & !CREATE_BREAKAWAY_FROM_JOB, &mut pi);
        }

        let spawn_error = (ok == 0).then(|| std::io::Error::last_os_error());
        if in_rd != INVALID_HANDLE_VALUE && !in_rd.is_null() { CloseHandle(in_rd); }
        if bg_out_h != INVALID_HANDLE_VALUE { CloseHandle(bg_out_h); }
        if bg_err_h != INVALID_HANDLE_VALUE { CloseHandle(bg_err_h); }
        if !out_wr.is_null() { CloseHandle(out_wr); }
        if !err_wr.is_null() { CloseHandle(err_wr); }
        if let Some(tok) = token_opt { CloseHandle(tok); }

        if let Some(err) = spawn_error {
            if !in_wr.is_null() { CloseHandle(in_wr); }
            if !out_rd.is_null() { CloseHandle(out_rd); }
            if !err_rd.is_null() { CloseHandle(err_rd); }
            return Err(format!("proc: CreateProcess failed for '{}': error {}", exe_resolved, err));
        }

        let pid = pi.dwProcessId;
        if spec.bg {
            CloseHandle(pi.hThread);
            CloseHandle(pi.hProcess);
            return Ok(NativeProcOutput { pid, detached: true, ..Default::default() });
        }

        if !in_wr.is_null() {
            let in_raw = in_wr as usize;
            let payload = spec.stdin_bytes.clone();
            std::thread::spawn(move || {
                let h = in_raw as HANDLE;
                let mut offset = 0usize;
                while offset < payload.len() {
                    let mut written: u32 = 0;
                    let chunk = &payload[offset..];
                    let to_write = chunk.len().min(65536) as u32;
                    if WriteFile(h, chunk.as_ptr(), to_write, &mut written, std::ptr::null_mut()) == 0
                        || written == 0
                    {
                        break;
                    }
                    offset += written as usize;
                }
                CloseHandle(h);
            });
        }

        let read_all = |h: HANDLE| -> Result<Vec<u8>, String> {
            use std::io::Read;
            use std::os::windows::io::FromRawHandle;
            let mut file = std::fs::File::from_raw_handle(h);
            let mut bytes = Vec::new();
            match file.read_to_end(&mut bytes) {
                Ok(_) => Ok(bytes),
                Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(bytes),
                Err(e) => Err(e.to_string()),
            }
        };

        let out_raw = out_rd as usize;
        let err_raw = err_rd as usize;
        let t_out = std::thread::spawn(move || read_all(out_raw as HANDLE));
        let t_err = std::thread::spawn(move || read_all(err_raw as HANDLE));

        let wait_ms = spec.timeout_ms.map(|m| m.min(u32::MAX as u64 - 1) as u32).unwrap_or(INFINITE);
        let waited = WaitForSingleObject(pi.hProcess, wait_ms);
        let timed_out = waited == WAIT_TIMEOUT;
        let exit_status = (|| {
            if timed_out {
                if TerminateProcess(pi.hProcess, 124) == 0
                    && WaitForSingleObject(pi.hProcess, 0) != WAIT_OBJECT_0
                {
                    return Err(format!("proc: cannot terminate timed-out process: {}", std::io::Error::last_os_error()));
                }
                if WaitForSingleObject(pi.hProcess, INFINITE) != WAIT_OBJECT_0 {
                    return Err(format!("proc: wait after termination: {}", std::io::Error::last_os_error()));
                }
            } else if waited != WAIT_OBJECT_0 {
                return Err(format!("proc: wait failed: {}", std::io::Error::last_os_error()));
            }
            let mut code = 0;
            if GetExitCodeProcess(pi.hProcess, &mut code) == 0 {
                return Err(format!("proc: cannot read exit code: {}", std::io::Error::last_os_error()));
            }
            Ok(code)
        })();
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);

        let exit_code = exit_status?;
        let stdout = t_out.join().expect("stdout reader").map_err(|e| format!("proc: read stdout: {}", e))?;
        let stderr = t_err.join().expect("stderr reader").map_err(|e| format!("proc: read stderr: {}", e))?;
        write_proc_output(spec, &stdout, &stderr)?;
        let exit_code = if timed_out { 124 } else { exit_code as i32 };
        Ok(NativeProcOutput { pid, detached: false, timed_out, exit_code, stdout, stderr })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_runas_command() {
        let a = parse_runas_command("runas-user --list").unwrap();
        assert!(a.list_only);

        let b = parse_runas_command("runas-user --admin --active whoami /groups").unwrap();
        assert!(b.admin && b.active && b.command == "whoami /groups");

        let c = parse_runas_command("runas-user --session 2 echo hi").unwrap();
        assert_eq!(c.session_id, Some(2));
        assert!(c.in_session);
        assert_eq!(c.command, "echo hi");
    }

    #[test]
    fn test_build_runas_cmdline_qjs_bypasses_cmd() {
        let q = build_runas_cmdline(r#"qjs -e 'print("hi")'"#);
        assert!(!q.to_ascii_lowercase().contains("cmd.exe"), "got: {}", q);
        assert!(q.contains("--qjs-exec-b64 "), "got: {}", q);

        let q2 = build_runas_cmdline(r#"cd C:\Temp && QJS.EXE -p "2+2" > out.txt"#);
        assert!(!q2.to_ascii_lowercase().contains("cmd.exe"), "got: {}", q2);
        assert!(q2.contains("--qjs-exec-b64 "), "got: {}", q2);

        let normal = build_runas_cmdline("whoami");
        assert!(normal.contains("cmd.exe /d /c whoami"));
    }
}
