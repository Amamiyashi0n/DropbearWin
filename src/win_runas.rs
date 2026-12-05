use serde_json::{json, Value};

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
    execute_with_args(&args)
}

pub fn run_bg_command(line: &str) -> RunasOutput {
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
    execute_with_args(&args)
}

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
        let _ = (session_id, expect_user, program, prog_args);
        eprintln!("--desktop-launch is only supported on Windows");
        1
    }
}

#[cfg(not(windows))]
pub fn list_sessions() -> Result<Vec<SessionInfo>, String> {
    Err("WTS sessions are only available on Windows".to_string())
}

#[cfg(not(windows))]
fn execute_with_args(_args: &RunasArgs) -> RunasOutput {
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
fn execute_with_args(args: &RunasArgs) -> RunasOutput {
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

    let cmdline = build_runas_cmdline(&args.command);
    let mut cmd_w = to_wide(&cmdline);

    unsafe {
        let mut env_block: *mut core::ffi::c_void = std::ptr::null_mut();
        if let Some(tok) = token_opt {
            let _ = CreateEnvironmentBlock(&mut env_block, tok, 0);
        }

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
            let log_w = to_wide(log_target);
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
                if !env_block.is_null() {
                    DestroyEnvironmentBlock(env_block);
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
                if !env_block.is_null() { DestroyEnvironmentBlock(env_block); }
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

        let mut flags: u32 = CREATE_NO_WINDOW;
        if args.detach {
            flags |= CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB;
        }
        if !env_block.is_null() {
            flags |= CREATE_UNICODE_ENVIRONMENT;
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
                    env_block,
                    std::ptr::null(),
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
                    env_block,
                    std::ptr::null(),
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

        if nul_in != INVALID_HANDLE_VALUE { CloseHandle(nul_in); }
        if log_handle != INVALID_HANDLE_VALUE { CloseHandle(log_handle); }
        if !out_wr.is_null() { CloseHandle(out_wr); }
        if !err_wr.is_null() { CloseHandle(err_wr); }
        if !env_block.is_null() { DestroyEnvironmentBlock(env_block); }
        if let Some(tok) = token_opt { CloseHandle(tok); }

        if ok == 0 {
            let err = GetLastError();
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
            let c = unsafe { WTSGetActiveConsoleSessionId() };
            if c == 0 || c == 0xFFFF_FFFF {
                return Err("no active console desktop session available".to_string());
            }
            c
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
