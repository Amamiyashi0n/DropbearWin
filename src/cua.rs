//! Clean-room native Rust Windows Computer Use / Desktop Automation (CUA) module.
//!
//! Uses only standard public Win32 APIs (`EnumWindows`, `GetWindowRect`, `SetForegroundWindow`,
//! `SendInput`) plus `crate::screenshot` and `crate::win_runas` for transparent cross-session
//! execution from the LocalSystem SSH service into any logged-on interactive WTS session.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CuaAction {
    Windows,
    Focus {
        hwnd: Option<isize>,
        title: Option<String>,
    },
    Screenshot {
        hwnd: Option<isize>,
        title: Option<String>,
        out: Option<PathBuf>,
        max_width: Option<u32>,
        base64: bool,
    },
    Move {
        x: i32,
        y: i32,
        hwnd: Option<isize>,
    },
    Click {
        x: i32,
        y: i32,
        button: MouseButton,
        count: u32,
        hwnd: Option<isize>,
    },
    Drag {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        steps: u32,
        hwnd: Option<isize>,
    },
    Scroll {
        x: i32,
        y: i32,
        direction: ScrollDirection,
        amount: i32,
        hwnd: Option<isize>,
    },
    TypeText {
        text: String,
        hwnd: Option<isize>,
    },
    Key {
        combo: String,
        hwnd: Option<isize>,
    },
    Launch {
        app: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuaArgs {
    pub active: bool,
    pub session_id: Option<u32>,
    pub user: Option<String>,
    pub in_session_here: bool,
    pub action: CuaAction,
}

pub fn usage_text() -> &'static str {
    "Usage:\n\
  cua [--active | --session <id> | --user <name>] <action> [options]\n\
\n\
Actions:\n\
  windows                                           List visible top-level windows (JSON)\n\
  focus      [--hwnd <id> | --title <substr>]       Restore & focus target window\n\
  screenshot [--hwnd <id>|--title <s>] [--max-width <px>] [--out <p>] [--base64]\n\
  move       --x <n> --y <n> [--hwnd <id>]          Move cursor (screen or window-relative)\n\
  click      --x <n> --y <n> [--button left|right|middle] [--count 1|2] [--hwnd <id>]\n\
  drag       --from <x,y> --to <x,y> [--steps 12] [--hwnd <id>]\n\
  scroll     --x <n> --y <n> --direction up|down|left|right [--amount 3] [--hwnd <id>]\n\
  type       --text <utf8> [--hwnd <id>]            Type Unicode text via SendInput\n\
  key        --keys <combo> [--hwnd <id>]           Press key combo (e.g. ctrl+s, alt+f4, enter)\n\
  launch     --app <exe_or_path>                    Launch GUI app in interactive desktop session\n"
}

pub fn is_cua_command(cmd: &str) -> bool {
    let t = cmd.trim_start();
    t == "cua" || t.starts_with("cua ")
}

fn split_tokens(line: &str) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.trim().chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(&nc) = chars.peek() {
                    if nc == '"' || nc == '\\' {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                ' ' | '\t' | '\r' | '\n' => {
                    if !cur.is_empty() {
                        parts.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in cua command".to_string());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    Ok(parts)
}

fn parse_xy(s: &str) -> Result<(i32, i32), String> {
    let parts: Vec<&str> = s.split(',').map(|p| p.trim()).collect();
    if parts.len() != 2 {
        return Err(format!("invalid coordinate '{}': expected x,y", s));
    }
    let x: i32 = parts[0].parse().map_err(|_| format!("invalid x '{}'", parts[0]))?;
    let y: i32 = parts[1].parse().map_err(|_| format!("invalid y '{}'", parts[1]))?;
    Ok((x, y))
}

fn parse_hwnd(s: &str) -> Result<isize, String> {
    let t = s.trim();
    if let Some(hex_str) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        isize::from_str_radix(hex_str, 16).map_err(|_| format!("invalid hex hwnd '{}'", s))
    } else {
        t.parse::<isize>().map_err(|_| format!("invalid hwnd '{}'", s))
    }
}

/// Map a virtual-desktop pixel coordinate (x, y) into Win32 SendInput [0..65535] absolute space.
pub fn normalize_virtual_desktop_coord(
    x: i32,
    y: i32,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
) -> (i32, i32) {
    let w = vw.max(1) as i64;
    let h = vh.max(1) as i64;
    let nx = ((((x as i64) - (vx as i64)) * 65535) / (w - 1).max(1)).clamp(0, 65535) as i32;
    let ny = ((((y as i64) - (vy as i64)) * 65535) / (h - 1).max(1)).clamp(0, 65535) as i32;
    (nx, ny)
}

/// Parse a key combo string (e.g. "ctrl+shift+s", "alt+f4", "enter") into Win32 Virtual-Key codes.
pub fn parse_key_combo_to_vk(combo: &str) -> Result<Vec<u16>, String> {
    let parts: Vec<&str> = combo
        .split('+')
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("empty key combo".to_string());
    }
    let mut vks = Vec::with_capacity(parts.len());
    for part in parts {
        let low = part.to_ascii_lowercase();
        let vk: u16 = match low.as_str() {
            "ctrl" | "control" => 0x11,
            "alt" | "menu" => 0x12,
            "shift" => 0x10,
            "win" | "meta" | "super" | "cmd" => 0x5B,
            "enter" | "return" => 0x0D,
            "tab" => 0x09,
            "esc" | "escape" => 0x1B,
            "space" => 0x20,
            "backspace" | "bs" => 0x08,
            "delete" | "del" => 0x2E,
            "insert" | "ins" => 0x2D,
            "home" => 0x24,
            "end" => 0x23,
            "pageup" | "pgup" => 0x21,
            "pagedown" | "pgdn" => 0x22,
            "left" => 0x25,
            "up" => 0x26,
            "right" => 0x27,
            "down" => 0x28,
            "f1" => 0x70,
            "f2" => 0x71,
            "f3" => 0x72,
            "f4" => 0x73,
            "f5" => 0x74,
            "f6" => 0x75,
            "f7" => 0x76,
            "f8" => 0x77,
            "f9" => 0x78,
            "f10" => 0x79,
            "f11" => 0x7A,
            "f12" => 0x7B,
            _ if low.len() == 1 => {
                let ch = low.as_bytes()[0];
                if ch.is_ascii_lowercase() {
                    (ch - b'a' + b'A') as u16
                } else if ch.is_ascii_digit() {
                    ch as u16
                } else {
                    return Err(format!("unsupported key '{}'", part));
                }
            }
            _ => return Err(format!("unsupported key '{}'", part)),
        };
        vks.push(vk);
    }
    Ok(vks)
}

pub fn parse_cua_tokens(tokens: &[String]) -> Result<CuaArgs, String> {
    let mut i = 0usize;
    if let Some(first) = tokens.first() {
        if first.eq_ignore_ascii_case("cua") {
            i = 1;
        }
    }
    let mut active = false;
    let mut session_id: Option<u32> = None;
    let mut user: Option<String> = None;
    let mut in_session_here = false;

    while i < tokens.len() {
        match tokens[i].as_str() {
            "-h" | "--help" => return Err(usage_text().to_string()),
            "--active" => {
                active = true;
                i += 1;
            }
            "--in-session-here" => {
                in_session_here = true;
                i += 1;
            }
            "--session" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --session".to_string())?;
                session_id = Some(v.parse().map_err(|_| format!("invalid --session '{}'", v))?);
                i += 1;
            }
            "--user" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --user".to_string())?;
                user = Some(v.clone());
                i += 1;
            }
            _ => break,
        }
    }
    if !active && session_id.is_none() && user.is_none() {
        active = true;
    }

    let action_name = tokens
        .get(i)
        .ok_or_else(|| usage_text().to_string())?
        .to_ascii_lowercase();
    i += 1;

    let mut hwnd: Option<isize> = None;
    let mut title: Option<String> = None;
    let mut x: Option<i32> = None;
    let mut y: Option<i32> = None;
    let mut from_xy: Option<(i32, i32)> = None;
    let mut to_xy: Option<(i32, i32)> = None;
    let mut steps: u32 = 12;
    let mut button = MouseButton::Left;
    let mut count: u32 = 1;
    let mut direction: Option<ScrollDirection> = None;
    let mut amount: i32 = 3;
    let mut text: Option<String> = None;
    let mut keys: Option<String> = None;
    let mut app: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut max_width: Option<u32> = None;
    let mut base64 = false;

    while i < tokens.len() {
        match tokens[i].as_str() {
            "-h" | "--help" => return Err(usage_text().to_string()),
            "--hwnd" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --hwnd".to_string())?;
                hwnd = Some(parse_hwnd(v)?);
            }
            "--title" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --title".to_string())?;
                title = Some(v.clone());
            }
            "--x" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --x".to_string())?;
                x = Some(v.parse().map_err(|_| format!("invalid --x '{}'", v))?);
            }
            "--y" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --y".to_string())?;
                y = Some(v.parse().map_err(|_| format!("invalid --y '{}'", v))?);
            }
            "--from" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --from".to_string())?;
                from_xy = Some(parse_xy(v)?);
            }
            "--to" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --to".to_string())?;
                to_xy = Some(parse_xy(v)?);
            }
            "--steps" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --steps".to_string())?;
                steps = v.parse::<u32>().map_err(|_| format!("invalid --steps '{}'", v))?.max(1);
            }
            "--button" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --button".to_string())?;
                button = match v.to_ascii_lowercase().as_str() {
                    "left" | "l" => MouseButton::Left,
                    "right" | "r" => MouseButton::Right,
                    "middle" | "m" => MouseButton::Middle,
                    _ => return Err(format!("invalid --button '{}'", v)),
                };
            }
            "--count" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --count".to_string())?;
                count = v.parse::<u32>().map_err(|_| format!("invalid --count '{}'", v))?.clamp(1, 3);
            }
            "--direction" | "--dir" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --direction".to_string())?;
                direction = Some(match v.to_ascii_lowercase().as_str() {
                    "up" | "u" => ScrollDirection::Up,
                    "down" | "d" => ScrollDirection::Down,
                    "left" | "l" => ScrollDirection::Left,
                    "right" | "r" => ScrollDirection::Right,
                    _ => return Err(format!("invalid --direction '{}'", v)),
                });
            }
            "--amount" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --amount".to_string())?;
                amount = v.parse::<i32>().map_err(|_| format!("invalid --amount '{}'", v))?.max(1);
            }
            "--text" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --text".to_string())?;
                text = Some(v.clone());
            }
            "--keys" | "--key" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --keys".to_string())?;
                keys = Some(v.clone());
            }
            "--app" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --app".to_string())?;
                app = Some(v.clone());
            }
            "-o" | "--out" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --out".to_string())?;
                out_path = Some(PathBuf::from(v));
            }
            "--max-width" => {
                i += 1;
                let v = tokens.get(i).ok_or_else(|| "missing value for --max-width".to_string())?;
                max_width = Some(v.parse::<u32>().map_err(|_| format!("invalid --max-width '{}'", v))?);
            }
            "--base64" => base64 = true,
            other => return Err(format!("unknown cua option '{}'", other)),
        }
        i += 1;
    }

    let action = match action_name.as_str() {
        "windows" | "list-windows" => CuaAction::Windows,
        "focus" => {
            if hwnd.is_none() && title.is_none() {
                return Err("cua focus requires --hwnd <id> or --title <substr>".to_string());
            }
            CuaAction::Focus { hwnd, title }
        }
        "screenshot" | "shot" => CuaAction::Screenshot {
            hwnd,
            title,
            out: out_path,
            max_width,
            base64,
        },
        "move" => CuaAction::Move {
            x: x.ok_or_else(|| "cua move requires --x and --y".to_string())?,
            y: y.ok_or_else(|| "cua move requires --x and --y".to_string())?,
            hwnd,
        },
        "click" => CuaAction::Click {
            x: x.ok_or_else(|| "cua click requires --x and --y".to_string())?,
            y: y.ok_or_else(|| "cua click requires --x and --y".to_string())?,
            button,
            count,
            hwnd,
        },
        "drag" => {
            let (fx, fy) = from_xy.ok_or_else(|| "cua drag requires --from x,y and --to x,y".to_string())?;
            let (tx, ty) = to_xy.ok_or_else(|| "cua drag requires --from x,y and --to x,y".to_string())?;
            CuaAction::Drag {
                from_x: fx,
                from_y: fy,
                to_x: tx,
                to_y: ty,
                steps,
                hwnd,
            }
        }
        "scroll" => CuaAction::Scroll {
            x: x.ok_or_else(|| "cua scroll requires --x, --y, and --direction".to_string())?,
            y: y.ok_or_else(|| "cua scroll requires --x, --y, and --direction".to_string())?,
            direction: direction.ok_or_else(|| "cua scroll requires --direction up|down|left|right".to_string())?,
            amount,
            hwnd,
        },
        "type" | "type-text" => CuaAction::TypeText {
            text: text.ok_or_else(|| "cua type requires --text <string>".to_string())?,
            hwnd,
        },
        "key" | "keys" | "hotkey" => {
            let combo = keys.ok_or_else(|| "cua key requires --keys <combo>".to_string())?;
            let _ = parse_key_combo_to_vk(&combo)?;
            CuaAction::Key { combo, hwnd }
        }
        "launch" => CuaAction::Launch {
            app: app.ok_or_else(|| "cua launch requires --app <exe>".to_string())?,
        },
        other => return Err(format!("unknown cua action '{}'", other)),
    };

    Ok(CuaArgs {
        active,
        session_id,
        user,
        in_session_here,
        action,
    })
}

pub fn parse_cua_line(line: &str) -> Result<CuaArgs, String> {
    let tokens = split_tokens(line)?;
    parse_cua_tokens(&tokens)
}

#[cfg(not(windows))]
pub fn execute_cua(_args: &CuaArgs) -> Result<String, String> {
    Err("cua desktop automation is only supported on Windows".to_string())
}

#[cfg(windows)]
pub fn execute_cua(args: &CuaArgs) -> Result<String, String> {
    imp::execute_cua_win(args)
}

pub fn run_cua_command_line(line: &str) -> crate::win_runas::RunasOutput {
    match parse_cua_line(line).and_then(|a| execute_cua(&a)) {
        Ok(json_out) => crate::win_runas::RunasOutput {
            stdout: format!("{}\n", json_out).into_bytes(),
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

pub fn run_cua_cli(cli_args: &[String]) -> i32 {
    match parse_cua_tokens(cli_args).and_then(|a| execute_cua(&a)) {
        Ok(json_out) => {
            println!("{}", json_out);
            0
        }
        Err(e) => {
            eprintln!("cua error: {}", e);
            1
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use serde_json::json;
    use std::mem::size_of;
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
        MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
        SetProcessDPIAware, ShowWindow, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SW_RESTORE, WHEEL_DELTA,
    };

    #[derive(Debug, Clone)]
    struct WinEntry {
        hwnd: isize,
        pid: u32,
        title: String,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        focused: bool,
    }

    fn current_session_id() -> u32 {
        let mut sid: u32 = 0;
        unsafe {
            let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut sid);
        }
        sid
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]).trim().to_string();
        if title.is_empty() {
            return 1;
        }
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return 1;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return 1;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let fg = GetForegroundWindow();
        let list = &mut *(lparam as *mut Vec<WinEntry>);
        list.push(WinEntry {
            hwnd: hwnd as isize,
            pid,
            title,
            x: rect.left,
            y: rect.top,
            width,
            height,
            focused: hwnd == fg,
        });
        1
    }

    fn list_visible_windows() -> Vec<WinEntry> {
        unsafe {
            let _ = SetProcessDPIAware();
        }
        let mut list: Vec<WinEntry> = Vec::new();
        unsafe {
            EnumWindows(Some(enum_cb), (&mut list as *mut Vec<WinEntry>) as LPARAM);
        }
        list
    }

    fn find_window(hwnd: Option<isize>, title: Option<&str>) -> Result<WinEntry, String> {
        let list = list_visible_windows();
        if let Some(h) = hwnd {
            return list
                .into_iter()
                .find(|w| w.hwnd == h)
                .ok_or_else(|| format!("window hwnd={} not found", h));
        }
        if let Some(t) = title {
            let needle = t.to_ascii_lowercase();
            return list
                .into_iter()
                .find(|w| w.title.to_ascii_lowercase().contains(&needle))
                .ok_or_else(|| format!("no visible window matching title '{}'", t));
        }
        Err("either --hwnd or --title is required".to_string())
    }

    fn focus_hwnd(hwnd: isize) -> Result<WinEntry, String> {
        let w = find_window(Some(hwnd), None)?;
        unsafe {
            let h = hwnd as HWND;
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            }
            SetForegroundWindow(h);
        }
        thread::sleep(Duration::from_millis(60));
        find_window(Some(hwnd), None)
    }

    fn resolve_screen_xy(x: i32, y: i32, hwnd: Option<isize>) -> Result<(i32, i32), String> {
        if let Some(h) = hwnd {
            let w = focus_hwnd(h)?;
            Ok((w.x + x, w.y + y))
        } else {
            Ok((x, y))
        }
    }

    fn send_mouse_event(screen_x: i32, screen_y: i32, flags: u32, mouse_data: u32) -> Result<(), String> {
        unsafe {
            let _ = SetProcessDPIAware();
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            let (nx, ny) = normalize_virtual_desktop_coord(screen_x, screen_y, vx, vy, vw, vh);
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: nx,
                        dy: ny,
                        mouseData: mouse_data,
                        dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            if SendInput(1, &input, size_of::<INPUT>() as i32) != 1 {
                return Err("SendInput(mouse) failed".to_string());
            }
        }
        Ok(())
    }

    fn send_unicode_text(text: &str) -> Result<usize, String> {
        let mut inputs: Vec<INPUT> = Vec::with_capacity(text.len() * 2);
        for unit in text.encode_utf16() {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0,
                        wScan: unit,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        if inputs.is_empty() {
            return Ok(0);
        }
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(format!("SendInput(type) sent {}/{}", sent, inputs.len()));
        }
        Ok(text.chars().count())
    }

    fn send_key_combo(combo: &str) -> Result<Vec<u16>, String> {
        let vks = parse_key_combo_to_vk(combo)?;
        let mut inputs: Vec<INPUT> = Vec::with_capacity(vks.len() * 2);
        for &vk in &vks {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        for &vk in vks.iter().rev() {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(format!("SendInput(key) sent {}/{}", sent, inputs.len()));
        }
        Ok(vks)
    }

    fn execute_in_current_session(args: &CuaArgs) -> Result<String, String> {
        let sid = current_session_id();
        match &args.action {
            CuaAction::Windows => {
                let wins = list_visible_windows();
                let arr: Vec<serde_json::Value> = wins
                    .into_iter()
                    .map(|w| {
                        json!({
                            "hwnd": w.hwnd,
                            "pid": w.pid,
                            "title": w.title,
                            "x": w.x,
                            "y": w.y,
                            "width": w.width,
                            "height": w.height,
                            "focused": w.focused,
                        })
                    })
                    .collect();
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "count": arr.len(),
                    "windows": arr,
                })
                .to_string())
            }
            CuaAction::Focus { hwnd, title } => {
                let target = find_window(*hwnd, title.as_deref())?;
                let focused = focus_hwnd(target.hwnd)?;
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "hwnd": focused.hwnd,
                    "pid": focused.pid,
                    "title": focused.title,
                    "x": focused.x,
                    "y": focused.y,
                    "width": focused.width,
                    "height": focused.height,
                })
                .to_string())
            }
            CuaAction::Screenshot {
                hwnd,
                title,
                out,
                max_width,
                base64,
            } => {
                let region = if hwnd.is_some() || title.is_some() {
                    let w = find_window(*hwnd, title.as_deref())?;
                    Some(crate::screenshot::CaptureRegion {
                        x: w.x,
                        y: w.y,
                        width: w.width.max(1) as u32,
                        height: w.height.max(1) as u32,
                    })
                } else {
                    None
                };
                let ss = crate::screenshot::ScreenshotArgs {
                    active: true,
                    session_id: Some(sid),
                    user: None,
                    out_path: out.clone(),
                    primary_only: false,
                    region,
                    max_width: *max_width,
                    include_base64: *base64,
                    capture_here: true,
                };
                crate::screenshot::execute_screenshot(&ss)
            }
            CuaAction::Move { x, y, hwnd } => {
                let (sx, sy) = resolve_screen_xy(*x, *y, *hwnd)?;
                send_mouse_event(sx, sy, MOUSEEVENTF_MOVE, 0)?;
                Ok(json!({ "ok": true, "session_id": sid, "action": "move", "x": sx, "y": sy }).to_string())
            }
            CuaAction::Click {
                x,
                y,
                button,
                count,
                hwnd,
            } => {
                let (sx, sy) = resolve_screen_xy(*x, *y, *hwnd)?;
                let (down, up) = match button {
                    MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                };
                send_mouse_event(sx, sy, MOUSEEVENTF_MOVE, 0)?;
                for idx in 0..*count {
                    send_mouse_event(sx, sy, down, 0)?;
                    thread::sleep(Duration::from_millis(20));
                    send_mouse_event(sx, sy, up, 0)?;
                    if idx + 1 < *count {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "action": "click",
                    "x": sx,
                    "y": sy,
                    "count": count,
                })
                .to_string())
            }
            CuaAction::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                steps,
                hwnd,
            } => {
                let (sx0, sy0) = resolve_screen_xy(*from_x, *from_y, *hwnd)?;
                let (sx1, sy1) = if let Some(h) = hwnd {
                    let w = find_window(Some(*h), None)?;
                    (w.x + *to_x, w.y + *to_y)
                } else {
                    (*to_x, *to_y)
                };
                send_mouse_event(sx0, sy0, MOUSEEVENTF_MOVE, 0)?;
                thread::sleep(Duration::from_millis(20));
                send_mouse_event(sx0, sy0, MOUSEEVENTF_LEFTDOWN, 0)?;
                for step in 1..=*steps {
                    let t = (step as f64) / (*steps as f64);
                    let cx = (sx0 as f64 + (sx1 - sx0) as f64 * t).round() as i32;
                    let cy = (sy0 as f64 + (sy1 - sy0) as f64 * t).round() as i32;
                    send_mouse_event(cx, cy, MOUSEEVENTF_MOVE, 0)?;
                    thread::sleep(Duration::from_millis(12));
                }
                send_mouse_event(sx1, sy1, MOUSEEVENTF_LEFTUP, 0)?;
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "action": "drag",
                    "from": [sx0, sy0],
                    "to": [sx1, sy1],
                    "steps": steps,
                })
                .to_string())
            }
            CuaAction::Scroll {
                x,
                y,
                direction,
                amount,
                hwnd,
            } => {
                let (sx, sy) = resolve_screen_xy(*x, *y, *hwnd)?;
                send_mouse_event(sx, sy, MOUSEEVENTF_MOVE, 0)?;
                let delta_unit = WHEEL_DELTA as i32;
                let (flag, delta) = match direction {
                    ScrollDirection::Up => (MOUSEEVENTF_WHEEL, (*amount * delta_unit) as u32),
                    ScrollDirection::Down => (MOUSEEVENTF_WHEEL, (-*amount * delta_unit) as u32),
                    ScrollDirection::Right => (MOUSEEVENTF_HWHEEL, (*amount * delta_unit) as u32),
                    ScrollDirection::Left => (MOUSEEVENTF_HWHEEL, (-*amount * delta_unit) as u32),
                };
                send_mouse_event(sx, sy, flag, delta)?;
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "action": "scroll",
                    "x": sx,
                    "y": sy,
                    "amount": amount,
                })
                .to_string())
            }
            CuaAction::TypeText { text, hwnd } => {
                if let Some(h) = hwnd {
                    let _ = focus_hwnd(*h)?;
                }
                let chars = send_unicode_text(text)?;
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "action": "type",
                    "chars_sent": chars,
                })
                .to_string())
            }
            CuaAction::Key { combo, hwnd } => {
                if let Some(h) = hwnd {
                    let _ = focus_hwnd(*h)?;
                }
                let vks = send_key_combo(combo)?;
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "action": "key",
                    "keys": combo,
                    "vk_count": vks.len(),
                })
                .to_string())
            }
            CuaAction::Launch { app } => {
                let launch_args = vec![app.clone()];
                let code = crate::win_runas::run_desktop_launch(&launch_args);
                if code == 0 {
                    Ok(json!({ "ok": true, "session_id": sid, "action": "launch", "app": app }).to_string())
                } else {
                    Err(format!("launch '{}' failed with exit {}", app, code))
                }
            }
        }
    }

    fn quote_arg(s: &str) -> String {
        if s.is_empty() || s.contains(' ') || s.contains('"') || s.contains('\t') {
            format!("\"{}\"", s.replace('"', "\\\""))
        } else {
            s.to_string()
        }
    }

    fn serialize_action_cli(action: &CuaAction) -> String {
        match action {
            CuaAction::Windows => "windows".to_string(),
            CuaAction::Focus { hwnd, title } => {
                let mut s = "focus".to_string();
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                if let Some(t) = title { s.push_str(&format!(" --title {}", quote_arg(t))); }
                s
            }
            CuaAction::Screenshot { hwnd, title, out, max_width, base64 } => {
                let mut s = "screenshot".to_string();
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                if let Some(t) = title { s.push_str(&format!(" --title {}", quote_arg(t))); }
                if let Some(o) = out { s.push_str(&format!(" --out {}", quote_arg(&o.to_string_lossy()))); }
                if let Some(mw) = max_width { s.push_str(&format!(" --max-width {}", mw)); }
                if *base64 { s.push_str(" --base64"); }
                s
            }
            CuaAction::Move { x, y, hwnd } => {
                let mut s = format!("move --x {} --y {}", x, y);
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                s
            }
            CuaAction::Click { x, y, button, count, hwnd } => {
                let b = match button {
                    MouseButton::Left => "left",
                    MouseButton::Right => "right",
                    MouseButton::Middle => "middle",
                };
                let mut s = format!("click --x {} --y {} --button {} --count {}", x, y, b, count);
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                s
            }
            CuaAction::Drag { from_x, from_y, to_x, to_y, steps, hwnd } => {
                let mut s = format!("drag --from {},{} --to {},{} --steps {}", from_x, from_y, to_x, to_y, steps);
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                s
            }
            CuaAction::Scroll { x, y, direction, amount, hwnd } => {
                let d = match direction {
                    ScrollDirection::Up => "up",
                    ScrollDirection::Down => "down",
                    ScrollDirection::Left => "left",
                    ScrollDirection::Right => "right",
                };
                let mut s = format!("scroll --x {} --y {} --direction {} --amount {}", x, y, d, amount);
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                s
            }
            CuaAction::TypeText { text, hwnd } => {
                let mut s = format!("type --text {}", quote_arg(text));
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                s
            }
            CuaAction::Key { combo, hwnd } => {
                let mut s = format!("key --keys {}", quote_arg(combo));
                if let Some(h) = hwnd { s.push_str(&format!(" --hwnd {}", h)); }
                s
            }
            CuaAction::Launch { app } => format!("launch --app {}", quote_arg(app)),
        }
    }

    pub fn execute_cua_win(args: &CuaArgs) -> Result<String, String> {
        if let CuaAction::Launch { app } = &args.action {
            let mut launch_args: Vec<String> = Vec::new();
            if let Some(sid) = args.session_id {
                launch_args.push("--session".to_string());
                launch_args.push(sid.to_string());
            }
            if let Some(ref u) = args.user {
                launch_args.push("--expect-user".to_string());
                launch_args.push(u.clone());
            }
            launch_args.push(app.clone());
            let code = crate::win_runas::run_desktop_launch(&launch_args);
            return if code == 0 {
                Ok(json!({ "ok": true, "action": "launch", "app": app }).to_string())
            } else {
                Err(format!("cua launch '{}' failed (exit={})", app, code))
            };
        }

        let cur_sid = current_session_id();
        let wants_current = args.in_session_here
            || (cur_sid != 0
                && args.user.is_none()
                && args.session_id.map(|s| s == cur_sid).unwrap_or(true));
        if wants_current {
            return execute_in_current_session(args);
        }

        // Delegate silently into target interactive WTS session via win_runas (winsta0\default)
        let exe = std::env::current_exe().map_err(|e| format!("cannot resolve current_exe: {}", e))?;
        let action_str = serialize_action_cli(&args.action);
        let child_cmd = format!(
            "{} --cua --in-session-here {}",
            quote_arg(&exe.to_string_lossy()),
            action_str
        );
        let runas_line = if let Some(sid) = args.session_id {
            format!("runas-user --in-session --session {} {}", sid, child_cmd)
        } else if let Some(ref u) = args.user {
            format!("runas-user --in-session {} {}", quote_arg(u), child_cmd)
        } else {
            format!("runas-user --in-session --active {}", child_cmd)
        };
        let res = crate::win_runas::run_runas_command(&runas_line);
        if res.exit_code != 0 {
            let err_txt = String::from_utf8_lossy(&res.stderr).trim().to_string();
            let out_txt = String::from_utf8_lossy(&res.stdout).trim().to_string();
            return Err(format!(
                "in-session cua helper failed (exit={}): {}{}",
                res.exit_code,
                err_txt,
                if out_txt.is_empty() { String::new() } else { format!(" {}", out_txt) }
            ));
        }
        Ok(String::from_utf8_lossy(&res.stdout).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cua_commands() {
        let w = parse_cua_line("cua windows").unwrap();
        assert!(w.active && w.action == CuaAction::Windows);

        let c = parse_cua_line("cua --session 2 click --x 120 --y 340 --button right --count 2 --hwnd 0x1A2B").unwrap();
        assert_eq!(c.session_id, Some(2));
        assert_eq!(
            c.action,
            CuaAction::Click {
                x: 120,
                y: 340,
                button: MouseButton::Right,
                count: 2,
                hwnd: Some(0x1A2B),
            }
        );

        let d = parse_cua_line("cua drag --from 10,20 --to 300,400 --steps 8").unwrap();
        assert_eq!(
            d.action,
            CuaAction::Drag {
                from_x: 10,
                from_y: 20,
                to_x: 300,
                to_y: 400,
                steps: 8,
                hwnd: None,
            }
        );

        let k = parse_cua_line("cua key --keys ctrl+shift+p").unwrap();
        assert_eq!(
            k.action,
            CuaAction::Key {
                combo: "ctrl+shift+p".to_string(),
                hwnd: None,
            }
        );
    }

    #[test]
    fn test_parse_key_combo_to_vk() {
        assert_eq!(parse_key_combo_to_vk("ctrl+s").unwrap(), vec![0x11, 0x53]);
        assert_eq!(parse_key_combo_to_vk("alt+f4").unwrap(), vec![0x12, 0x73]);
        assert_eq!(parse_key_combo_to_vk("enter").unwrap(), vec![0x0D]);
        assert!(parse_key_combo_to_vk("not_a_real_key").is_err());
    }

    #[test]
    fn test_virtual_desktop_normalization() {
        assert_eq!(normalize_virtual_desktop_coord(0, 0, 0, 0, 1920, 1080), (0, 0));
        assert_eq!(normalize_virtual_desktop_coord(1919, 1079, 0, 0, 1920, 1080), (65535, 65535));
        // Negative-origin left monitor (-1920..1920)
        let (nx, ny) = normalize_virtual_desktop_coord(0, 540, -1920, 0, 3840, 1080);
        assert!((nx - 32768).abs() <= 20);
        assert!((ny - 32768).abs() <= 40);
    }
}
