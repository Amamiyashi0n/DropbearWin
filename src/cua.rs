//! Full-equivalent clean-room pure-Rust Windows Computer Use (CUA) engine.
//!
//! Combines:
//! - Native Win32 window inventory, app grouping, focus & multi-region popup screenshot capture
//! - Pure-Rust UIAutomation (`cua_ax`) indexed accessibility tree, diffing, & element patterns
//! - Pure-Rust Win32 Clipboard (`CF_UNICODETEXT` + `CF_HTML` v0.9) & `SendInput` mouse/keyboard
//! - Pure-Rust CDP Browser/Tab engine (`cua_cdp`)
//! - Transparent cross-session WTS execution from Session 0 (`LocalSystem`) into active desktop

#[cfg(windows)]
use crate::{cua_ax, cua_cdp};
use serde_json::{json, Value};
#[cfg(windows)]
use std::path::PathBuf;

const KNOWN_FOLDER_GUIDS: &[(&str, &str, &str)] = &[
    ("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}", "SystemRoot", r"C:\Windows\System32"),
    ("{D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27}", "SystemRoot", r"C:\Windows\SysWOW64"),
    ("{F38BF404-1D43-42F2-9305-67DE0B28FC23}", "SystemRoot", r"C:\Windows"),
    ("{6D809377-6AF0-444B-8957-A3773F02200E}", "ProgramFiles", r"C:\Program Files"),
    ("{905E63B6-C1BF-494E-B29C-65B732D3D21A}", "ProgramFiles", r"C:\Program Files"),
    ("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}", "ProgramFiles(x86)", r"C:\Program Files (x86)"),
    ("{FD228CB7-AE11-4AE3-864C-16F3910AB8FE}", "SystemRoot", r"C:\Windows\Fonts"),
];

fn resolve_known_folder_root(guid: &str) -> Option<String> {
    for &(g, env_key, fallback) in KNOWN_FOLDER_GUIDS {
        if guid.eq_ignore_ascii_case(g) {
            if env_key == "SystemRoot" {
                if let Ok(sr) = std::env::var("SystemRoot") {
                    let sr = sr.trim_end_matches(['\\', '/']);
                    if !sr.is_empty() {
                        if fallback.ends_with("System32") {
                            return Some(format!(r"{}\System32", sr));
                        } else if fallback.ends_with("SysWOW64") {
                            return Some(format!(r"{}\SysWOW64", sr));
                        } else if fallback.ends_with("Fonts") {
                            return Some(format!(r"{}\Fonts", sr));
                        } else {
                            return Some(sr.to_string());
                        }
                    }
                }
            } else if let Ok(pf) = std::env::var(env_key) {
                let pf = pf.trim_end_matches(['\\', '/']);
                if !pf.is_empty() {
                    return Some(pf.to_string());
                }
            }
            return Some(fallback.to_string());
        }
    }
    None
}

pub fn path_to_known_folder_aumid(path: &str) -> String {
    let norm = path.trim().replace('/', "\\");
    let low = norm.to_ascii_lowercase();
    let mappings = [
        (r"c:\windows\system32\", "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\"),
        (r"c:\windows\syswow64\", "{D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27}\\"),
        (r"c:\program files (x86)\", "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}\\"),
        (r"c:\program files\", "{6D809377-6AF0-444B-8957-A3773F02200E}\\"),
        (r"c:\windows\", "{F38BF404-1D43-42F2-9305-67DE0B28FC23}\\"),
    ];
    for (prefix, guid_prefix) in mappings {
        if low.starts_with(prefix) {
            return format!("{}{}", guid_prefix, &norm[prefix.len()..]);
        }
    }
    norm
}

pub fn resolve_windows_app_launch(app: &str) -> Result<(String, Vec<String>, String), String> {
    let trimmed = app.trim();
    if trimmed.is_empty() {
        return Err("launch_app target must be non-empty".to_string());
    }
    if trimmed.starts_with('{') {
        if let Some(close_idx) = trimmed.find('}') {
            let guid = &trimmed[..=close_idx];
            let rest = trimmed[close_idx + 1..].trim_start_matches(['\\', '/']);
            if let Some(root) = resolve_known_folder_root(guid) {
                if rest.is_empty() {
                    return Err(format!("KnownFolder AUMID '{}' is missing relative executable", trimmed));
                }
                let full = format!(r"{}\{}", root, rest.replace('/', "\\"));
                let hint = full.rsplit(['\\', '/']).next().unwrap_or(rest).to_string();
                return Ok((full, Vec::new(), hint));
            }
        }
    }
    if trimmed.to_ascii_lowercase().starts_with("shell:appsfolder\\") {
        let explorer = resolve_known_folder_root("{F38BF404-1D43-42F2-9305-67DE0B28FC23}")
            .map(|w| format!(r"{}\explorer.exe", w))
            .unwrap_or_else(|| r"C:\Windows\explorer.exe".to_string());
        return Ok((explorer, vec![trimmed.to_string()], String::new()));
    }
    if trimmed.contains('!') && !trimmed.contains('\\') && !trimmed.contains('/') {
        let explorer = resolve_known_folder_root("{F38BF404-1D43-42F2-9305-67DE0B28FC23}")
            .map(|w| format!(r"{}\explorer.exe", w))
            .unwrap_or_else(|| r"C:\Windows\explorer.exe".to_string());
        return Ok((explorer, vec![format!(r"shell:AppsFolder\{}", trimmed)], String::new()));
    }
    let hint = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).to_string();
    if std::path::Path::new(trimmed).exists() {
        return Ok((trimmed.to_string(), Vec::new(), hint));
    }
    let toks = split_windows_cmdline(trimmed);
    if let Some((prog, rest)) = toks.split_first() {
        if !prog.is_empty() {
            let h2 = prog.rsplit(['\\', '/']).next().unwrap_or(prog).to_string();
            return Ok((prog.clone(), rest.to_vec(), h2));
        }
    }
    Ok((trimmed.to_string(), Vec::new(), hint))
}

pub fn split_windows_cmdline(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in s.chars() {
        if c == '"' {
            in_quotes = !in_quotes;
        } else if c.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Build a valid Windows `HTML Format` (`CF_HTML` v0.9) UTF-8 byte payload with exact byte offsets.
pub fn build_cf_html_payload(fragment: &str) -> Vec<u8> {
    const PREFIX: &str = "<html>\r\n<body>\r\n<!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment-->\r\n</body>\r\n</html>";
    // Header template with fixed 10-digit zero-padded offsets:
    // Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n
    let dummy_hdr = format!(
        "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n",
        0, 0, 0, 0
    );
    let start_html = dummy_hdr.len();
    let start_frag = start_html + PREFIX.len();
    let end_frag = start_frag + fragment.len();
    let end_html = end_frag + SUFFIX.len();
    let real_hdr = format!(
        "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n",
        start_html, end_html, start_frag, end_frag
    );
    let mut out = Vec::with_capacity(end_html + 1);
    out.extend_from_slice(real_hdr.as_bytes());
    out.extend_from_slice(PREFIX.as_bytes());
    out.extend_from_slice(fragment.as_bytes());
    out.extend_from_slice(SUFFIX.as_bytes());
    out.push(0u8); // NUL terminator for GlobalAlloc clipboard buffer
    out
}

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

pub fn parse_key_combo_to_vk(combo: &str) -> Result<Vec<u16>, String> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return Err("empty key combo".to_string());
    }
    let mut parts: Vec<&str> = Vec::new();
    if trimmed == "+" {
        parts.push("+");
    } else {
        let mut rest = trimmed;
        let trailing_plus = rest.ends_with("++");
        if trailing_plus {
            rest = &rest[..rest.len() - 2];
        }
        for p in rest.split('+').map(|s| s.trim()).filter(|s| !s.is_empty()) {
            parts.push(p);
        }
        if trailing_plus {
            parts.push("+");
        }
    }
    if parts.is_empty() {
        return Err("empty key combo".to_string());
    }
    let mut vks = Vec::with_capacity(parts.len());
    for part in parts {
        let low = part.to_ascii_lowercase();
        let vk: u16 = match low.as_str() {
            "ctrl" | "control" | "control_l" | "control_r" => 0x11,
            "alt" | "alt_l" | "alt_r" | "meta_l" | "meta_r" => 0x12,
            "shift" | "shift_l" | "shift_r" => 0x10,
            "win" | "lwin" | "meta" | "super" | "super_l" | "cmd" => 0x5B,
            "rwin" | "super_r" => 0x5C,
            "apps" | "menu" | "menu_key" => 0x5D,
            "enter" | "return" | "kp_enter" => 0x0D,
            "tab" | "iso_left_tab" => 0x09,
            "esc" | "escape" => 0x1B,
            "space" => 0x20,
            "backspace" | "bs" => 0x08,
            "delete" | "del" | "kp_delete" => 0x2E,
            "insert" | "ins" | "kp_insert" => 0x2D,
            "home" | "kp_home" => 0x24,
            "end" | "kp_end" => 0x23,
            "prior" | "page_up" | "pageup" | "pgup" | "kp_prior" | "kp_page_up" => 0x21,
            "next" | "page_down" | "pagedown" | "pgdn" | "kp_next" | "kp_page_down" => 0x22,
            "left" | "arrowleft" | "kp_left" => 0x25,
            "up" | "arrowup" | "kp_up" => 0x26,
            "right" | "arrowright" | "kp_right" => 0x27,
            "down" | "arrowdown" | "kp_down" => 0x28,
            "caps_lock" | "capslock" => 0x14,
            "num_lock" | "numlock" => 0x90,
            "scroll_lock" | "scrolllock" => 0x91,
            "print" | "printscreen" | "sys_req" => 0x2C,
            "pause" | "break" => 0x13,
            "kp_0" | "numpad_0" => 0x60,
            "kp_1" | "numpad_1" => 0x61,
            "kp_2" | "numpad_2" => 0x62,
            "kp_3" | "numpad_3" => 0x63,
            "kp_4" | "numpad_4" => 0x64,
            "kp_5" | "numpad_5" => 0x65,
            "kp_6" | "numpad_6" => 0x66,
            "kp_7" | "numpad_7" => 0x67,
            "kp_8" | "numpad_8" => 0x68,
            "kp_9" | "numpad_9" => 0x69,
            "kp_multiply" => 0x6A,
            "kp_add" => 0x6B,
            "kp_separator" => 0x6C,
            "kp_subtract" => 0x6D,
            "kp_decimal" => 0x6E,
            "kp_divide" => 0x6F,
            "minus" | "underscore" | "-" | "_" => 0xBD,
            "equal" | "plus" | "=" | "+" => 0xBB,
            "comma" | "less" | "," | "<" => 0xBC,
            "period" | "greater" | "." | ">" => 0xBE,
            "slash" | "question" | "/" | "?" => 0xBF,
            "semicolon" | "colon" | ";" | ":" => 0xBA,
            "apostrophe" | "quotedbl" | "'" => 0xDE,
            "bracketleft" | "[" => 0xDB,
            "bracketright" | "]" => 0xDD,
            "backslash" | "\\" => 0xDC,
            "grave" | "`" => 0xC0,
            _ if low.starts_with('f') && low.len() >= 2 => {
                if let Ok(fn_num) = low[1..].parse::<u16>() {
                    if (1..=24).contains(&fn_num) {
                        0x70 + (fn_num - 1)
                    } else {
                        return Err(format!("unsupported function key '{}'", part));
                    }
                } else {
                    return Err(format!("unsupported key '{}'", part));
                }
            }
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

pub fn match_unique_app_window(
    query: &str,
    candidates: &[(isize, String, String, String)],
) -> Result<isize, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("cua.getApp target string must be non-empty".to_string());
    }
    let q_low = q.to_ascii_lowercase();
    let exact: Vec<isize> = candidates
        .iter()
        .filter(|(_, app, path, title)| {
            let base = std::path::Path::new(path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            let stem = std::path::Path::new(path).file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let app_stem = std::path::Path::new(app).file_stem().and_then(|s| s.to_str()).unwrap_or(app);
            app.eq_ignore_ascii_case(q)
                || app_stem.eq_ignore_ascii_case(q)
                || path.eq_ignore_ascii_case(q)
                || base.eq_ignore_ascii_case(q)
                || stem.eq_ignore_ascii_case(q)
                || title.eq_ignore_ascii_case(q)
        })
        .map(|(h, _, _, _)| *h)
        .collect();
    if exact.len() == 1 {
        return Ok(exact[0]);
    }
    if exact.len() > 1 {
        return Err(format!(
            "ambiguous app target '{}' matched {} windows; pass {{ windowId }} to cua.getApp()",
            q,
            exact.len()
        ));
    }
    let sub: Vec<isize> = candidates
        .iter()
        .filter(|(_, app, path, title)| {
            app.to_ascii_lowercase().contains(&q_low)
                || path.to_ascii_lowercase().contains(&q_low)
                || title.to_ascii_lowercase().contains(&q_low)
        })
        .map(|(h, _, _, _)| *h)
        .collect();
    match sub.len() {
        0 => Err(format!(
            "no running Windows app/window matches '{}' (use cua.computer.launch_app to launch or cua.listWindows())",
            q
        )),
        1 => Ok(sub[0]),
        n => Err(format!(
            "ambiguous app target '{}' matched {} windows; pass {{ windowId }} to cua.getApp()",
            q, n
        )),
    }
}

pub fn usage_text() -> &'static str {
    "Usage:\n\
  cua [--active | --session <id> | --user <name>] <action> [options]\n\
\n\
Full Pure-Rust CUA Actions:\n\
  state       Get full inventory (apps, windows, CDP browsers)\n\
  apps        List grouped running GUI apps and their windows\n\
  windows     List visible top-level windows (id/hwnd, app, pid, title, bounds)\n\
  ax          Get UIAutomation indexed accessibility tree (--hwnd <id>|--title <s> [--no-diff])\n\
  ax-shot     Get AX state AND multi-region screenshots (--hwnd <id>|--title <s>)\n\
  screenshot  Capture full desktop or multi-region window+popups (--hwnd <id>|--title <s>)\n\
  focus       Restore & focus window (--hwnd <id>|--title <s>)\n\
  click       Click element (--element <idx>) or coord (--x <n> --y <n>) [--screenshot-id <id>]\n\
  move        Move cursor (--x <n> --y <n>) [--hwnd <id>] [--screenshot-id <id>]\n\
  drag        Drag (--from x,y --to x,y) [--steps 12] [--hwnd <id>] [--screenshot-id <id>]\n\
  scroll      Scroll (--element <idx> | --x <n> --y <n>) --direction up|down|left|right [--pixels <n>]\n\
  paste       Set clipboard (text|md|html) & Ctrl+V (--text <s> [--format text|md|html] [--hwnd <id>])\n\
  clipboard   Read or write clipboard (--get | --text <s> [--format text|html])\n\
  type        Type Unicode text (--text <s> [--element <idx>] [--hwnd <id>])\n\
  key         Press hotkey/key (--keys <combo> [--hwnd <id>])\n\
  set-value   Set UIA element value (--hwnd <id> --element <idx> --value <s>)\n\
  select-text Select text in element (--hwnd <id> --element <idx> --text <s> [--prefix p] [--suffix s] [--selection-type text|cursor_before|cursor_after])\n\
  secondary   Run UIA secondary action (--hwnd <id> --element <idx> --action-name <invoke|toggle|expand|collapse|select|scroll_into_view|focus|default|context_menu>)\n\
  launch      Launch GUI app in interactive session (--app <exe>)\n\
  browsers    List active local CDP browsers (Chrome/Edge/Brave)\n\
  tabs        List open CDP browser tabs [--browser <id>]\n"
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

fn parse_hwnd_str(s: &str) -> Result<isize, String> {
    let t = s.trim();
    if let Some(hex_s) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        isize::from_str_radix(hex_s, 16).map_err(|_| format!("invalid hex hwnd '{}'", s))
    } else {
        t.parse::<isize>().map_err(|_| format!("invalid hwnd '{}'", s))
    }
}

fn parse_xy_str(s: &str) -> Result<(i32, i32), String> {
    let parts: Vec<&str> = s.split(',').map(|p| p.trim()).collect();
    if parts.len() != 2 {
        return Err(format!("invalid coordinate '{}': expected x,y", s));
    }
    let x: i32 = parts[0].parse().map_err(|_| format!("invalid x '{}'", parts[0]))?;
    let y: i32 = parts[1].parse().map_err(|_| format!("invalid y '{}'", parts[1]))?;
    Ok((x, y))
}

/// Convert CLI tokens into a normalized JSON request object for `dispatch_cua_value`.
pub fn cli_tokens_to_request(tokens: &[String]) -> Result<Value, String> {
    let mut i = 0usize;
    if let Some(first) = tokens.first() {
        if first.eq_ignore_ascii_case("cua") {
            i = 1;
        }
    }
    let mut req = serde_json::Map::new();
    while i < tokens.len() {
        match tokens[i].as_str() {
            "-h" | "--help" => return Err(usage_text().to_string()),
            "--active" => { req.insert("active".into(), Value::Bool(true)); i += 1; }
            "--in-session-here" => { req.insert("inSessionHere".into(), Value::Bool(true)); i += 1; }
            "--session" => {
                i += 1;
                let v = tokens.get(i).ok_or("missing value for --session")?;
                let sid: u64 = v.parse().map_err(|_| format!("invalid --session '{}'", v))?;
                req.insert("sessionId".into(), json!(sid));
                i += 1;
            }
            "--user" => {
                i += 1;
                let v = tokens.get(i).ok_or("missing value for --user")?;
                req.insert("user".into(), json!(v));
                i += 1;
            }
            _ => break,
        }
    }
    let action = tokens.get(i).ok_or_else(|| usage_text().to_string())?.to_ascii_lowercase();
    req.insert("action".into(), json!(action));
    i += 1;

    while i < tokens.len() {
        match tokens[i].as_str() {
            "-h" | "--help" => return Err(usage_text().to_string()),
            "--session" | "--session-id" => {
                i += 1;
                let v = tokens.get(i).ok_or("missing value for --session")?;
                let sid: u64 = v.parse().map_err(|_| format!("invalid --session '{}'", v))?;
                req.insert("sessionId".into(), json!(sid));
            }
            "--user" => {
                i += 1;
                let v = tokens.get(i).ok_or("missing value for --user")?;
                req.insert("user".into(), json!(v));
            }
            "--hwnd" => {
                i += 1;
                let v = tokens.get(i).ok_or("missing --hwnd")?;
                req.insert("hwnd".into(), json!(parse_hwnd_str(v)?));
            }
            "--title" => {
                i += 1;
                req.insert("title".into(), json!(tokens.get(i).ok_or("missing --title")?));
            }
            "--element" | "--idx" => {
                i += 1;
                let idx: u64 = tokens.get(i).ok_or("missing --element")?.parse().map_err(|_| "invalid --element")?;
                req.insert("elementIndex".into(), json!(idx));
            }
            "--x" => {
                i += 1;
                let n: i64 = tokens.get(i).ok_or("missing --x")?.parse().map_err(|_| "invalid --x")?;
                req.insert("x".into(), json!(n));
            }
            "--y" => {
                i += 1;
                let n: i64 = tokens.get(i).ok_or("missing --y")?.parse().map_err(|_| "invalid --y")?;
                req.insert("y".into(), json!(n));
            }
            "--from" => {
                i += 1;
                let (fx, fy) = parse_xy_str(tokens.get(i).ok_or("missing --from")?)?;
                req.insert("from".into(), json!([fx, fy]));
            }
            "--to" => {
                i += 1;
                let (tx, ty) = parse_xy_str(tokens.get(i).ok_or("missing --to")?)?;
                req.insert("to".into(), json!([tx, ty]));
            }
            "--steps" => {
                i += 1;
                let n: u64 = tokens.get(i).ok_or("missing --steps")?.parse().map_err(|_| "invalid --steps")?;
                req.insert("steps".into(), json!(n));
            }
            "--button" => {
                i += 1;
                req.insert("mouseButton".into(), json!(tokens.get(i).ok_or("missing --button")?));
            }
            "--count" => {
                i += 1;
                let n: u64 = tokens.get(i).ok_or("missing --count")?.parse().map_err(|_| "invalid --count")?;
                req.insert("clickCount".into(), json!(n));
            }
            "--direction" | "--dir" => {
                i += 1;
                req.insert("direction".into(), json!(tokens.get(i).ok_or("missing --direction")?));
            }
            "--amount" => {
                i += 1;
                let n: i64 = tokens.get(i).ok_or("missing --amount")?.parse().map_err(|_| "invalid --amount")?;
                req.insert("amount".into(), json!(n));
            }
            "--pixels" => {
                i += 1;
                let n: i64 = tokens.get(i).ok_or("missing --pixels")?.parse().map_err(|_| "invalid --pixels")?;
                req.insert("pixels".into(), json!(n));
            }
            "--screenshot-id" => {
                i += 1;
                req.insert("screenshotId".into(), json!(tokens.get(i).ok_or("missing --screenshot-id")?));
            }
            "--text" => {
                i += 1;
                req.insert("text".into(), json!(tokens.get(i).ok_or("missing --text")?));
            }
            "--value" => {
                i += 1;
                req.insert("value".into(), json!(tokens.get(i).ok_or("missing --value")?));
            }
            "--format" => {
                i += 1;
                req.insert("format".into(), json!(tokens.get(i).ok_or("missing --format")?));
            }
            "--prefix" => {
                i += 1;
                req.insert("prefix".into(), json!(tokens.get(i).ok_or("missing --prefix")?));
            }
            "--suffix" => {
                i += 1;
                req.insert("suffix".into(), json!(tokens.get(i).ok_or("missing --suffix")?));
            }
            "--selection-type" => {
                i += 1;
                req.insert("selectionType".into(), json!(tokens.get(i).ok_or("missing --selection-type")?));
            }
            "--action-name" => {
                i += 1;
                req.insert("secondaryAction".into(), json!(tokens.get(i).ok_or("missing --action-name")?));
            }
            "--keys" | "--key" => {
                i += 1;
                req.insert("keys".into(), json!(tokens.get(i).ok_or("missing --keys")?));
            }
            "--app" => {
                i += 1;
                req.insert("app".into(), json!(tokens.get(i).ok_or("missing --app")?));
            }
            "--browser" => {
                i += 1;
                req.insert("browser".into(), json!(tokens.get(i).ok_or("missing --browser")?));
            }
            "-o" | "--out" => {
                i += 1;
                req.insert("out".into(), json!(tokens.get(i).ok_or("missing --out")?));
            }
            "--max-width" => {
                i += 1;
                let n: u64 = tokens.get(i).ok_or("missing --max-width")?.parse().map_err(|_| "invalid --max-width")?;
                req.insert("maxWidth".into(), json!(n));
            }
            "--base64" => { req.insert("base64".into(), Value::Bool(true)); }
            "--no-diff" | "--disable-diffing" => { req.insert("disableDiffing".into(), Value::Bool(true)); }
            "--get" => { req.insert("get".into(), Value::Bool(true)); }
            "--stop" => { req.insert("stop".into(), Value::Bool(true)); }
            other if !other.starts_with('-') => {
                let act = req.get("action").and_then(|v| v.as_str()).unwrap_or("");
                if (act == "launch" || act == "launch_app") && !req.contains_key("app") { req.insert("app".into(), json!(other)); }
                else if matches!(act, "focus" | "maximize" | "minimize" | "restore" | "close") && !req.contains_key("hwnd") && !req.contains_key("title") {
                    if let Ok(h) = parse_hwnd_str(other) { req.insert("hwnd".into(), json!(h)); } else { req.insert("title".into(), json!(other)); }
                } else if matches!(act, "key" | "keys" | "presskey") && !req.contains_key("keys") { req.insert("keys".into(), json!(other)); }
                else if act == "type" && !req.contains_key("text") { req.insert("text".into(), json!(other)); }
                else { return Err(format!("unknown cua option '{}'", other)); }
            }
            other => return Err(format!("unknown cua option '{}'", other)),
        }
        i += 1;
    }
    Ok(Value::Object(req))
}

#[cfg(not(windows))]
pub fn dispatch_cua_value(_req: &Value) -> Result<Value, String> {
    Err("cua desktop automation is only supported on Windows".to_string())
}

#[cfg(windows)]
pub fn dispatch_cua_value(req: &Value) -> Result<Value, String> {
    imp::dispatch_cua_win(req)
}

pub fn dispatch_cua_json(req_json: &str) -> Result<String, String> {
    let req: Value = serde_json::from_str(req_json)
        .map_err(|e| format!("invalid cua request JSON: {}", e))?;
    let val = dispatch_cua_value(&req)?;
    serde_json::to_string(&val).map_err(|e| format!("json serialize error: {}", e))
}

pub fn run_cua_command_line(line: &str, cwd: Option<&std::path::Path>) -> crate::win_runas::RunasOutput {
    let res = split_tokens(line)
        .and_then(|t| cli_tokens_to_request(&t))
        .and_then(|mut req| {
            if let (Some(cwd), Some(path)) = (cwd, req["out"].as_str()) {
                req["out"] = json!(cwd.join(path));
            }
            dispatch_cua_value(&req)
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

pub fn run_cua_cli(cli_args: &[String]) -> i32 {
    if cli_args.first().map(|s| s.as_str()) == Some("--json-stdin") {
        use std::io::Read;
        let mut raw = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut raw) {
            eprintln!("cua error: failed to read --json-stdin: {}", e);
            return 2;
        }
        let res = dispatch_cua_json(&raw);
        crate::rdp::zeroize_string(&mut raw);
        return match res {
            Ok(out) => { println!("{}", out); 0 }
            Err(e) => { eprintln!("cua error: {}", e); 1 }
        };
    }
    if cli_args.first().map(|s| s.as_str()) == Some("--json-b64") {
        let Some(b64) = cli_args.get(1) else {
            eprintln!("cua error: missing payload for --json-b64");
            return 2;
        };
        let res = crate::qjs::b64_decode(b64)
            .and_then(|b| String::from_utf8(b).map_err(|e| e.to_string()))
            .and_then(|s| dispatch_cua_json(&s));
        return match res {
            Ok(out) => { println!("{}", out); 0 }
            Err(e) => { eprintln!("cua error: {}", e); 1 }
        };
    }
    match cli_tokens_to_request(cli_args).and_then(|r| dispatch_cua_value(&r)) {
        Ok(val) => {
            println!("{}", val);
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
    use std::collections::BTreeMap;
    use std::ffi::OsStr;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
        MOUSEINPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowLongW,
        GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        PostMessageW, SetForegroundWindow, SetProcessDPIAware, ShowWindow, GWL_STYLE,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WHEEL_DELTA, WM_CLOSE,
        WS_POPUP,
    };

    #[derive(Debug, Clone)]
    struct WinEntry {
        hwnd: isize,
        pid: u32,
        app: String,
        app_path: String,
        class_name: String,
        title: String,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        is_popup: bool,
        z_order: usize,
        focused: bool,
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn current_session_id() -> u32 {
        let mut sid: u32 = 0;
        unsafe {
            let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut sid);
        }
        sid
    }

    fn process_exe_info(pid: u32) -> (String, String) {
        if pid == 0 {
            return ("system".to_string(), String::new());
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return (format!("pid-{}", pid), String::new());
            }
            let mut buf = [0u16; 1024];
            let mut sz = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut sz);
            CloseHandle(h);
            if ok == 0 || sz == 0 {
                return (format!("pid-{}", pid), String::new());
            }
            let full = String::from_utf16_lossy(&buf[..sz as usize]);
            let name = std::path::Path::new(&full)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("app.exe")
                .to_string();
            (name, full)
        }
    }

    unsafe extern "system" fn enum_all_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return 1;
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 2 || height <= 2 {
            return 1;
        }
        let mut cbuf = [0u16; 128];
        let clen = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
        let class_name = if clen > 0 {
            String::from_utf16_lossy(&cbuf[..clen as usize])
        } else {
            String::new()
        };
        if crate::cua_overlay::is_cua_overlay_class(&class_name)
            || class_name == "IME"
            || class_name == "MSCTFIME UI"
        {
            return 1;
        }
        let mut tbuf = [0u16; 512];
        let tlen = GetWindowTextW(hwnd, tbuf.as_mut_ptr(), tbuf.len() as i32);
        let title = if tlen > 0 {
            String::from_utf16_lossy(&tbuf[..tlen as usize]).trim().to_string()
        } else {
            String::new()
        };
        if matches!(title.as_str(), "Default IME" | "MSCTFIME UI" | "Backstop Window" | "Input Occlusion Window") {
            return 1;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let is_popup_menu = class_name == "#32768"
            || class_name == "ComboLBox"
            || class_name.contains("Popup")
            || ((style & WS_POPUP) != 0 && width < 1400 && height < 1000);
        if title.is_empty() && !is_popup_menu {
            return 1;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let (app, app_path) = process_exe_info(pid);
        let fg = GetForegroundWindow();
        let list = &mut *(lparam as *mut Vec<WinEntry>);
        let z = list.len();
        list.push(WinEntry {
            hwnd: hwnd as isize,
            pid,
            app,
            app_path,
            class_name,
            title,
            x: rect.left,
            y: rect.top,
            width,
            height,
            is_popup: is_popup_menu,
            z_order: z,
            focused: hwnd == fg,
        });
        1
    }

    fn scan_windows() -> Vec<WinEntry> {
        unsafe {
            let _ = SetProcessDPIAware();
        }
        let mut list: Vec<WinEntry> = Vec::new();
        unsafe {
            EnumWindows(Some(enum_all_cb), (&mut list as *mut Vec<WinEntry>) as LPARAM);
        }
        list
    }

    fn list_top_windows() -> Vec<WinEntry> {
        scan_windows()
            .into_iter()
            .filter(|w| !w.title.is_empty())
            .collect()
    }

    fn find_window_from_req(req: &Value) -> Result<WinEntry, String> {
        let wins = scan_windows();
        if let Some(h) = req.get("hwnd").or_else(|| req.get("windowId")).and_then(|v| v.as_i64()) {
            let target = h as isize;
            return wins
                .into_iter()
                .find(|w| w.hwnd == target)
                .ok_or_else(|| format!("window id={} not found", target));
        }
        if let Some(app_q) = req.get("appTarget").or_else(|| req.get("app")).and_then(|v| v.as_str()) {
            let top: Vec<WinEntry> = wins.into_iter().filter(|w| !w.title.is_empty()).collect();
            let cands: Vec<(isize, String, String, String)> = top
                .iter()
                .map(|w| (w.hwnd, w.app.clone(), w.app_path.clone(), w.title.clone()))
                .collect();
            let matched_hwnd = match_unique_app_window(app_q, &cands)?;
            return top
                .into_iter()
                .find(|w| w.hwnd == matched_hwnd)
                .ok_or_else(|| format!("window id={} disappeared", matched_hwnd));
        }
        if let Some(t) = req.get("title").and_then(|v| v.as_str()) {
            let low = t.to_ascii_lowercase();
            return wins
                .into_iter()
                .find(|w| w.title.to_ascii_lowercase().contains(&low))
                .ok_or_else(|| format!("no visible window matching title '{}'", t));
        }
        Err("window target requires windowId/hwnd, app string, or title".to_string())
    }

    fn activate_window(hwnd: isize) -> Result<WinEntry, String> {
        ACTIVE_TARGET_HWND.with(|c| c.set(Some(hwnd)));
        let _ = scan_windows()
            .into_iter()
            .find(|w| w.hwnd == hwnd)
            .ok_or_else(|| format!("window id={} not found", hwnd))?;
        unsafe {
            use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
            use windows_sys::Win32::UI::WindowsAndMessaging::{BringWindowToTop, SwitchToThisWindow};
            let h = hwnd as HWND;
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
                thread::sleep(Duration::from_millis(35));
            }
            let cur_tid = GetCurrentThreadId();
            let fg = GetForegroundWindow();
            let fg_tid = if !fg.is_null() {
                GetWindowThreadProcessId(fg, ptr::null_mut())
            } else {
                0
            };
            let target_tid = GetWindowThreadProcessId(h, ptr::null_mut());
            let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
            let attached_target = target_tid != 0
                && target_tid != cur_tid
                && target_tid != fg_tid
                && AttachThreadInput(cur_tid, target_tid, 1) != 0;
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
            if GetForegroundWindow() != h {
                SwitchToThisWindow(h, 1);
                let _ = SetForegroundWindow(h);
            }
            if attached_target {
                let _ = AttachThreadInput(cur_tid, target_tid, 0);
            }
            if attached_fg {
                let _ = AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }
        thread::sleep(Duration::from_millis(55));
        scan_windows()
            .into_iter()
            .find(|w| w.hwnd == hwnd)
            .ok_or_else(|| format!("window id={} disappeared", hwnd))
    }

    fn overlay_sync_win(sid: u32, w: &WinEntry) -> Result<(), String> {
        crate::cua_overlay::client::ensure_overlay(sid, Some(w.hwnd), Some(&w.title))
    }

    fn overlay_glide_to(sid: u32, sx: i32, sy: i32, hwnd_opt: Option<isize>) -> Result<(), String> {
        let title_str = hwnd_opt.and_then(|h| scan_windows().into_iter().find(|w| w.hwnd == h).map(|w| w.title));
        crate::cua_overlay::client::ensure_overlay(sid, hwnd_opt, title_str.as_deref())?;
        let mut wait_glide = false;
        unsafe {
            use windows_sys::Win32::Foundation::POINT;
            use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
            let mut pt = POINT { x: sx, y: sy };
            if GetCursorPos(&mut pt) != 0 {
                let dx = (sx - pt.x) as i64;
                let dy = (sy - pt.y) as i64;
                if dx * dx + dy * dy > 60 * 60 {
                    wait_glide = true;
                }
            }
        }
        crate::cua_overlay::client::notify_move(sid, sx, sy, hwnd_opt, title_str.as_deref(), wait_glide);
        Ok(())
    }

    thread_local! {
        static ACTIVE_TARGET_HWND: std::cell::Cell<Option<isize>> = const { std::cell::Cell::new(None) };
    }

    #[link(name = "user32")]
    extern "system" {
        fn WindowFromPoint(pt: windows_sys::Win32::Foundation::POINT) -> HWND;
        fn ChildWindowFromPointEx(hwnd: HWND, pt: windows_sys::Win32::Foundation::POINT, flags: u32) -> HWND;
        fn ScreenToClient(hwnd: HWND, lp_point: *mut windows_sys::Win32::Foundation::POINT) -> BOOL;
        fn SendMessageW(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetFocus() -> HWND;
    }

    fn resolve_deepest_hwnd_at(sx: i32, sy: i32) -> Option<HWND> {
        use windows_sys::Win32::Foundation::POINT;
        unsafe {
            let mut cur: HWND = ACTIVE_TARGET_HWND
                .with(|c| c.get())
                .map(|v| v as HWND)
                .unwrap_or(ptr::null_mut());
            if cur.is_null() {
                cur = WindowFromPoint(POINT { x: sx, y: sy });
            }
            if cur.is_null() {
                cur = GetForegroundWindow();
            }
            if cur.is_null() {
                return None;
            }
            for _ in 0..16 {
                let mut pt = POINT { x: sx, y: sy };
                let _ = ScreenToClient(cur, &mut pt);
                let child = ChildWindowFromPointEx(cur, pt, 0x0007);
                if child.is_null() || child == cur {
                    break;
                }
                cur = child;
            }
            Some(cur)
        }
    }

    fn resolve_focused_hwnd() -> Option<HWND> {
        use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        unsafe {
            let top: HWND = ACTIVE_TARGET_HWND
                .with(|c| c.get())
                .map(|v| v as HWND)
                .unwrap_or_else(|| GetForegroundWindow());
            if top.is_null() {
                return None;
            }
            let cur_tid = GetCurrentThreadId();
            let target_tid = GetWindowThreadProcessId(top, ptr::null_mut());
            let attached = target_tid != 0 && target_tid != cur_tid && AttachThreadInput(cur_tid, target_tid, 1) != 0;
            let f = GetFocus();
            if attached {
                let _ = AttachThreadInput(cur_tid, target_tid, 0);
            }
            Some(if !f.is_null() { f } else { top })
        }
    }

    fn pack_lparam_xy(x: i32, y: i32) -> isize {
        (((y as i16 as u16 as usize) << 16) | (x as i16 as u16 as usize)) as isize
    }

    fn send_mouse_event(screen_x: i32, screen_y: i32, flags: u32, mouse_data: u32) -> Result<(), String> {
        unsafe {
            use windows_sys::Win32::Foundation::POINT;
            use windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos;
            let _ = SetCursorPos(screen_x, screen_y);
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
            if SendInput(1, &input, size_of::<INPUT>() as i32) == 1 {
                return Ok(());
            }
            let Some(hwnd) = resolve_deepest_hwnd_at(screen_x, screen_y) else {
                return Err("SendInput(mouse) blocked by inactive desktop and no target HWND available".to_string());
            };
            let mut pt = POINT { x: screen_x, y: screen_y };
            let _ = ScreenToClient(hwnd, &mut pt);
            let clp = pack_lparam_xy(pt.x, pt.y);
            let slp = pack_lparam_xy(screen_x, screen_y);
            if flags & MOUSEEVENTF_MOVE != 0 { let _ = PostMessageW(hwnd, 0x0200, 0, clp); }
            if flags & MOUSEEVENTF_LEFTDOWN != 0 { let _ = PostMessageW(hwnd, 0x0201, 0x0001, clp); }
            if flags & MOUSEEVENTF_LEFTUP != 0 { let _ = PostMessageW(hwnd, 0x0202, 0, clp); }
            if flags & MOUSEEVENTF_RIGHTDOWN != 0 { let _ = PostMessageW(hwnd, 0x0204, 0x0002, clp); }
            if flags & MOUSEEVENTF_RIGHTUP != 0 { let _ = PostMessageW(hwnd, 0x0205, 0, clp); }
            if flags & MOUSEEVENTF_MIDDLEDOWN != 0 { let _ = PostMessageW(hwnd, 0x0207, 0x0010, clp); }
            if flags & MOUSEEVENTF_MIDDLEUP != 0 { let _ = PostMessageW(hwnd, 0x0208, 0, clp); }
            if flags & MOUSEEVENTF_WHEEL != 0 { let _ = PostMessageW(hwnd, 0x020A, (mouse_data as u16 as usize) << 16, slp); }
            if flags & MOUSEEVENTF_HWHEEL != 0 { let _ = PostMessageW(hwnd, 0x020E, (mouse_data as u16 as usize) << 16, slp); }
        }
        Ok(())
    }

    fn send_unicode_text(text: &str) -> Result<usize, String> {
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.is_empty() { return Ok(0); }
        let mut inputs: Vec<INPUT> = Vec::with_capacity(units.len() * 2);
        for &unit in &units {
            inputs.push(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: 0, wScan: unit, dwFlags: KEYEVENTF_UNICODE, time: 0, dwExtraInfo: 0 } } });
            inputs.push(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: 0, wScan: unit, dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP, time: 0, dwExtraInfo: 0 } } });
        }
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent as usize == inputs.len() {
            return Ok(text.chars().count());
        }
        let Some(hwnd) = resolve_focused_hwnd() else {
            return Err(format!("SendInput(type) sent {}/{} and no target HWND available", sent, inputs.len()));
        };
        unsafe {
            for &unit in &units {
                let _ = PostMessageW(hwnd, 0x0102, unit as usize, 1);
            }
        }
        Ok(text.chars().count())
    }

    fn send_vk_edges(vks: &[u16], key_up: bool) -> Result<(), String> {
        if vks.is_empty() { return Ok(()); }
        let flags = if key_up { KEYEVENTF_KEYUP } else { 0 };
        let inputs: Vec<INPUT> = vks.iter().map(|&vk| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        }).collect();
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if sent as usize == inputs.len() {
            return Ok(());
        }
        let Some(hwnd) = resolve_focused_hwnd() else {
            return Err(format!("SendInput(key) sent {}/{} and no target HWND available", sent, inputs.len()));
        };
        unsafe {
            if !key_up && vks == [0x11, 0x56] {
                let _ = SendMessageW(hwnd, 0x0302, 0, 0);
            }
            if !key_up && vks == [0x12, 0x73] {
                let top = ACTIVE_TARGET_HWND.with(|c| c.get()).map(|v| v as HWND).unwrap_or(hwnd);
                let _ = PostMessageW(top, WM_CLOSE, 0, 0);
                return Ok(());
            }
            let has_alt = vks.contains(&0x12);
            let msg = match (has_alt, key_up) {
                (true, false) => 0x0104,
                (true, true) => 0x0105,
                (false, false) => 0x0100,
                (false, true) => 0x0101,
            };
            let lp: isize = if key_up { (0xC000_0001u32) as i32 as isize } else { 1 };
            for &vk in vks {
                let _ = PostMessageW(hwnd, msg, vk as usize, lp);
            }
        }
        Ok(())
    }

    fn send_key_combo_with_hold(combo: &str, hold_ms: u64) -> Result<Vec<u16>, String> {
        let vks = parse_key_combo_to_vk(combo)?;
        send_vk_edges(&vks, false)?;
        if hold_ms > 0 {
            thread::sleep(Duration::from_millis(hold_ms.min(10_000)));
        }
        let rev: Vec<u16> = vks.iter().copied().rev().collect();
        send_vk_edges(&rev, true)?;
        Ok(vks)
    }

    fn send_key_combo(combo: &str) -> Result<Vec<u16>, String> {
        send_key_combo_with_hold(combo, 0)
    }

    fn write_clipboard(text: &str, format: &str) -> Result<(), String> {
        unsafe {
            let mut opened = false;
            for _ in 0..8 {
                if OpenClipboard(ptr::null_mut()) != 0 {
                    opened = true;
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            if !opened {
                return Err("OpenClipboard failed".to_string());
            }
            let _ = EmptyClipboard();

            // 1. Always set CF_UNICODETEXT
            let wide = to_wide(text);
            let byte_len = wide.len() * 2;
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if !hmem.is_null() {
                let dst = GlobalLock(hmem);
                if !dst.is_null() {
                    ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), dst.cast::<u8>(), byte_len);
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(CF_UNICODETEXT as u32, hmem);
                }
            }

            // 2. Also set Windows HTML Format (CF_HTML) if requested
            if format.eq_ignore_ascii_case("html") {
                let fmt_w = to_wide("HTML Format");
                let cf_html = RegisterClipboardFormatW(fmt_w.as_ptr());
                if cf_html != 0 {
                    let html_bytes = build_cf_html_payload(text);
                    let hhtml = GlobalAlloc(GMEM_MOVEABLE, html_bytes.len());
                    if !hhtml.is_null() {
                        let dst = GlobalLock(hhtml);
                        if !dst.is_null() {
                            ptr::copy_nonoverlapping(html_bytes.as_ptr(), dst.cast::<u8>(), html_bytes.len());
                            let _ = GlobalUnlock(hhtml);
                            let _ = SetClipboardData(cf_html, hhtml);
                        }
                    }
                }
            }

            let _ = CloseClipboard();
        }
        Ok(())
    }

    fn read_clipboard_text() -> Result<String, String> {
        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return Err("OpenClipboard failed".to_string());
            }
            let h = GetClipboardData(CF_UNICODETEXT as u32);
            if h.is_null() {
                let _ = CloseClipboard();
                return Ok(String::new());
            }
            let ptr_w = GlobalLock(h) as *const u16;
            let out = if ptr_w.is_null() {
                String::new()
            } else {
                let mut len = 0usize;
                while *ptr_w.add(len) != 0 && len < 4_000_000 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr_w, len));
                let _ = GlobalUnlock(h);
                s
            };
            let _ = CloseClipboard();
            Ok(out)
        }
    }

    fn capture_window_multi_regions(
        sid: u32,
        main_win: &WinEntry,
        max_width: Option<u32>,
        include_b64: bool,
        out_override: Option<PathBuf>,
        fmt_override: Option<&str>,
        qual_override: Option<u8>,
    ) -> Result<(Vec<cua_ax::ScreenshotRegionMeta>, Vec<Value>), String> {
        let all = scan_windows();
        // Detect transient popups/menus above main_win (z_order < main_win.z_order) belonging to same pid or #32768
        let mut popups: Vec<WinEntry> = all
            .into_iter()
            .filter(|w| {
                w.hwnd != main_win.hwnd
                    && w.z_order < main_win.z_order
                    && (w.class_name == "#32768"
                        || w.class_name == "ComboLBox"
                        || (w.pid == main_win.pid && w.is_popup))
            })
            .collect();
        // Order bottom-to-top: main window zIndex=0, popups zIndex=1..N
        popups.reverse();

        let mut metas = Vec::new();
        let mut json_regions = Vec::new();

        let mut targets: Vec<(String, usize, &WinEntry)> = vec![(
            format!("win-{}", main_win.hwnd),
            0usize,
            main_win,
        )];
        for (idx, p) in popups.iter().enumerate() {
            targets.push((format!("popup-{}", p.hwnd), idx + 1, p));
        }

        for (reg_id, z_idx, w) in targets {
            let want_png = fmt_override.map(|s| s.eq_ignore_ascii_case("png")).unwrap_or_else(|| {
                std::env::var("CUA_SCREENSHOT_FORMAT").map(|s| s.eq_ignore_ascii_case("png")).unwrap_or(false)
            });
            let env_q = qual_override.or_else(|| {
                std::env::var("CUA_JPEG_QUALITY").ok().and_then(|s| s.parse::<u8>().ok())
            }).unwrap_or(78);
            let ss_args = crate::screenshot::ScreenshotArgs {
                active: true,
                session_id: Some(sid),
                user: None,
                hwnd: Some(w.hwnd),
                out_path: if z_idx == 0 { out_override.clone() } else { None },
                primary_only: false,
                region: Some(crate::screenshot::CaptureRegion {
                    x: w.x,
                    y: w.y,
                    width: w.width.max(1) as u32,
                    height: w.height.max(1) as u32,
                }),
                max_width,
                include_base64: include_b64,
                capture_here: true,
                format: if want_png { crate::screenshot::ImageFormat::Png } else { crate::screenshot::ImageFormat::Jpeg },
                quality: env_q,
                include_overlay: false,
            };
            let raw = crate::screenshot::execute_screenshot(&ss_args)?;
            let mut v: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
            v["id"] = Value::String(reg_id.clone());
            v["zIndex"] = json!(z_idx);
            v["originX"] = json!(w.x);
            v["originY"] = json!(w.y);
            metas.push(cua_ax::ScreenshotRegionMeta {
                id: reg_id,
                z_index: z_idx,
                hwnd: w.hwnd,
                origin_x: w.x,
                origin_y: w.y,
                width: w.width.max(1) as u32,
                height: w.height.max(1) as u32,
            });
            json_regions.push(v);
        }
        Ok((metas, json_regions))
    }

    fn collect_ax_and_cache(
        sid: u32,
        win: &WinEntry,
        _disable_diffing: bool,
        clear_regions: bool,
    ) -> Result<String, String> {
        // Windows native apps ALWAYS return full accessibility state
        let elements = cua_ax::win::collect_window_ax_elements(win.hwnd)?;
        let full_text = cua_ax::format_ax_tree_with_app(&win.title, &win.app, win.hwnd, &elements);
        let mut cache = cua_ax::load_session_cache(sid);
        let entry = cache.windows.entry(win.hwnd).or_default();
        entry.last_ax_text = Some(full_text.clone());
        entry.elements = elements;
        if clear_regions {
            entry.regions.clear();
        }
        cua_ax::save_session_cache(sid, &cache);
        Ok(full_text)
    }

    fn lookup_cached_element(sid: u32, hwnd: isize, element_index: u32) -> Result<cua_ax::AxElement, String> {
        let mut cache = cua_ax::load_session_cache(sid);
        if !cache.windows.contains_key(&hwnd) {
            let elements = cua_ax::win::collect_window_ax_elements(hwnd)?;
            let entry = cache.windows.entry(hwnd).or_default();
            entry.elements = elements;
            cua_ax::save_session_cache(sid, &cache);
        }
        let entry = cache
            .windows
            .get(&hwnd)
            .ok_or_else(|| format!("no AX observation cached for window {}", hwnd))?;
        entry
            .elements
            .iter()
            .find(|e| e.index == element_index)
            .cloned()
            .ok_or_else(|| format!("elementIndex [{}] not found in window {}", element_index, hwnd))
    }

    fn resolve_target_xy(
        sid: u32,
        req: &Value,
        hwnd_opt: Option<isize>,
    ) -> Result<(i32, i32), String> {
        if let Some(el_idx) = req.get("elementIndex").and_then(|v| v.as_u64()) {
            let h = hwnd_opt.ok_or("elementIndex requires a bound windowId/hwnd")?;
            let _ = activate_window(h)?;
            let el = lookup_cached_element(sid, h, el_idx as u32)?;
            return Ok((el.x + el.width / 2, el.y + el.height / 2));
        }
        let rx = req.get("x").and_then(|v| v.as_i64()).ok_or("missing x coordinate")? as i32;
        let ry = req.get("y").and_then(|v| v.as_i64()).ok_or("missing y coordinate")? as i32;
        if let Some(h) = hwnd_opt {
            let w = activate_window(h)?;
            let cache = cua_ax::load_session_cache(sid);
            let regions = cache
                .windows
                .get(&h)
                .map(|e| e.regions.as_slice())
                .unwrap_or(&[]);
            let ssid = req.get("screenshotId").and_then(|v| v.as_str());
            cua_ax::resolve_region_coord(regions, (w.x, w.y), rx, ry, ssid)
        } else {
            Ok((rx, ry))
        }
    }

    fn build_apps_inventory() -> (Vec<Value>, Vec<Value>) {
        let wins = list_top_windows();
        let mut win_infos: Vec<Value> = Vec::with_capacity(wins.len());
        let mut grouped: BTreeMap<String, (String, Vec<Value>)> = BTreeMap::new();
        for w in wins {
            let w_val = json!({
                "id": w.hwnd,
                "hwnd": w.hwnd,
                "pid": w.pid,
                "app": w.app,
                "title": w.title,
                "x": w.x,
                "y": w.y,
                "width": w.width,
                "height": w.height,
                "focused": w.focused,
            });
            win_infos.push(w_val.clone());
            let app_id = if w.app_path.is_empty() {
                w.app.clone()
            } else {
                path_to_known_folder_aumid(&w.app_path)
            };
            let disp = std::path::Path::new(&w.app)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&w.app)
                .to_string();
            let entry = grouped
                .entry(app_id)
                .or_insert_with(|| (disp, Vec::new()));
            entry.1.push(json!({
                "id": w.hwnd,
                "app": w.app,
                "title": w.title,
            }));
        }
        let apps: Vec<Value> = grouped
            .into_iter()
            .map(|(id, (disp, wlist))| {
                json!({
                    "id": id,
                    "displayName": disp,
                    "isRunning": true,
                    "windows": wlist,
                })
            })
            .collect();
        (apps, win_infos)
    }

    fn execute_in_session(req: &Value) -> Result<Value, String> {
        if let Some(ports) = req.get("__cdpPorts").and_then(|v| v.as_str()) {
            if !ports.is_empty() {
                std::env::set_var("CUA_CDP_PORTS", ports);
            }
        }
        if let Some(benv) = req.get("__browserEnv").and_then(|v| v.as_str()) {
            if !benv.is_empty() {
                std::env::set_var("CUA_REPL_BROWSER_ENV", benv);
            }
        }
        let sid = current_session_id();
        if !req.get("action").and_then(|v| v.as_str()).map(|a| a.contains("turn")).unwrap_or(false) { crate::rdp::notify_cua_activity(sid, true); }
        let action = req
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        ACTIVE_TARGET_HWND.with(|c| c.set(None));
        let hwnd_opt = req
            .get("hwnd")
            .or_else(|| req.get("windowId"))
            .and_then(|v| v.as_i64())
            .map(|n| n as isize);
        if hwnd_opt.is_some() { ACTIVE_TARGET_HWND.with(|c| c.set(hwnd_opt)); }

        match action.as_str() {
            "state" | "getstate" => {
                cua_ax::wait_post_action_settle(sid);
                let (apps, windows) = build_apps_inventory();
                let browsers = cua_cdp::discover_browsers();
                let mut browser_states = Vec::new();
                for b in browsers {
                    let tabs = cua_cdp::list_tabs_raw(Some(&b.id)).unwrap_or_default();
                    browser_states.push(json!({
                        "id": b.id,
                        "name": b.name,
                        "family": b.family,
                        "type": "cdp",
                        "tabs": tabs,
                    }));
                }
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "apps": apps,
                    "windows": windows,
                    "browsers": browser_states,
                }))
            }
            "apps" | "listapps" => {
                let (apps, _) = build_apps_inventory();
                Ok(json!({ "ok": true, "session_id": sid, "apps": apps }))
            }
            "windows" | "listwindows" | "list-windows" => {
                let (_, windows) = build_apps_inventory();
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "count": windows.len(),
                    "windows": windows,
                }))
            }
            "getapp" => {
                cua_ax::wait_post_action_settle(sid);
                let w = find_window_from_req(req)?;
                let _ = overlay_sync_win(sid, &w);
                let ax = collect_ax_and_cache(sid, &w, true, true).unwrap_or_default();
                Ok(json!({
                    "ok": true,
                    "windowId": w.hwnd,
                    "app": w.app,
                    "title": w.title,
                    "state": ax,
                }))
            }
            "maximize" | "minimize" | "restore" => {
                let w = find_window_from_req(req)?;
                let cmd = match action.as_str() { "maximize" => SW_MAXIMIZE, "minimize" => SW_MINIMIZE, _ => SW_RESTORE };
                unsafe { ShowWindow(w.hwnd as HWND, cmd); }
                thread::sleep(Duration::from_millis(80));
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": action, "hwnd": w.hwnd, "title": w.title }))
            }
            "close" => {
                let w = find_window_from_req(req)?;
                let ok = unsafe { PostMessageW(w.hwnd as HWND, WM_CLOSE, 0, 0) != 0 };
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": ok, "session_id": sid, "action": "close", "hwnd": w.hwnd, "title": w.title }))
            }
            "focus" | "activate" => {
                let w = find_window_from_req(req)?;
                let f = activate_window(w.hwnd)?;
                overlay_sync_win(sid, &f)?;
                cua_ax::record_mutation(sid);
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "hwnd": f.hwnd,
                    "pid": f.pid,
                    "title": f.title,
                    "x": f.x,
                    "y": f.y,
                    "width": f.width,
                    "height": f.height,
                }))
            }
            "ax" | "getaxstate" => {
                cua_ax::wait_post_action_settle(sid);
                let w = find_window_from_req(req)?;
                let state = collect_ax_and_cache(sid, &w, true, true)?;
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "hwnd": w.hwnd,
                    "title": w.title,
                    "state": state,
                }))
            }
            "ax-shot" | "ax_and_screenshot" | "getaxstateandscreenshot" => {
                cua_ax::wait_post_action_settle(sid);
                let w = find_window_from_req(req)?;
                let max_w = req.get("maxWidth").and_then(|v| v.as_u64()).map(|n| n as u32);
                let inc_b64 = req.get("base64").and_then(|v| v.as_bool()).unwrap_or(false);
                let out_p = req.get("out").and_then(|v| v.as_str()).map(PathBuf::from);
                let state = collect_ax_and_cache(sid, &w, true, false)?;
                let fmt_s = req.get("format").and_then(|v| v.as_str());
                let qual_u = req.get("quality").and_then(|v| v.as_u64()).map(|q| q.clamp(1, 100) as u8);
                let (metas, regions_json) = capture_window_multi_regions(sid, &w, max_w, inc_b64, out_p, fmt_s, qual_u)?;
                let mut cache = cua_ax::load_session_cache(sid);
                cache.windows.entry(w.hwnd).or_default().regions = metas;
                cua_ax::save_session_cache(sid, &cache);
                Ok(json!({
                    "ok": true,
                    "session_id": sid,
                    "hwnd": w.hwnd,
                    "state": state,
                    "screenshots": regions_json,
                }))
            }
            "screenshot" | "shot" | "getscreenshot" => {
                cua_ax::wait_post_action_settle(sid);
                let max_w = req.get("maxWidth").and_then(|v| v.as_u64()).map(|n| n as u32);
                let inc_b64 = req.get("base64").and_then(|v| v.as_bool()).unwrap_or(false);
                let out_p = req.get("out").and_then(|v| v.as_str()).map(PathBuf::from);
                if hwnd_opt.is_some() || req.get("title").is_some() || req.get("appTarget").is_some() {
                    let w = find_window_from_req(req)?;
                    let fmt_s = req.get("format").and_then(|v| v.as_str());
                let qual_u = req.get("quality").and_then(|v| v.as_u64()).map(|q| q.clamp(1, 100) as u8);
                let (metas, regions_json) = capture_window_multi_regions(sid, &w, max_w, inc_b64, out_p, fmt_s, qual_u)?;
                    let mut cache = cua_ax::load_session_cache(sid);
                    cache.windows.entry(w.hwnd).or_default().regions = metas;
                    cua_ax::save_session_cache(sid, &cache);
                    Ok(json!({
                        "ok": true,
                        "session_id": sid,
                        "hwnd": w.hwnd,
                        "screenshots": regions_json,
                    }))
                } else {
                    let fmt = match req.get("format").and_then(|v| v.as_str()) {
                        Some(s) if s.eq_ignore_ascii_case("jpeg") || s.eq_ignore_ascii_case("jpg") => {
                            crate::screenshot::ImageFormat::Jpeg
                        }
                        _ => crate::screenshot::ImageFormat::Png,
                    };
                    let qual = req
                        .get("quality")
                        .and_then(|v| v.as_u64())
                        .map(|q| q.clamp(1, 100) as u8)
                        .unwrap_or(75);
                    let inc_ov = req
                        .get("include_overlay")
                        .or_else(|| req.get("includeOverlay"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let ss = crate::screenshot::ScreenshotArgs {
                        active: true,
                        session_id: Some(sid),
                        user: None,
                        hwnd: None,
                        out_path: out_p,
                        primary_only: false,
                        region: None,
                        max_width: max_w,
                        include_base64: inc_b64,
                        capture_here: true,
                        format: fmt,
                        quality: qual,
                        include_overlay: inc_ov,
                    };
                    let raw = crate::screenshot::execute_screenshot(&ss)?;
                    serde_json::from_str(&raw).map_err(|e| e.to_string())
                }
            }
            "move" => {
                let (sx, sy) = resolve_target_xy(sid, req, hwnd_opt)?;
                overlay_glide_to(sid, sx, sy, hwnd_opt)?;
                send_mouse_event(sx, sy, MOUSEEVENTF_MOVE, 0)?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": "move", "x": sx, "y": sy }))
            }
            "click" => {
                let hold_ms = req.get("durationMs").and_then(|v| v.as_u64()).map(|n| n.clamp(1, 10_000)).unwrap_or(24);
                let hold_vks = match req.get("key").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    Some(k) => parse_key_combo_to_vk(k)?,
                    None => Vec::new(),
                };
                let btn_str = req.get("mouseButton").and_then(|v| v.as_str()).unwrap_or("left").to_ascii_lowercase();
                let count = req.get("clickCount").and_then(|v| v.as_u64()).unwrap_or(1).clamp(1, 3) as u32;

                if hold_vks.is_empty() && req.get("durationMs").is_none() {
                    if let (Some(h), Some(el_idx)) = (hwnd_opt, req.get("elementIndex").and_then(|v| v.as_u64())) {
                        let _ = activate_window(h)?;
                        let el = lookup_cached_element(sid, h, el_idx as u32)?;
                        if (btn_str == "left" || btn_str == "l") && count == 1 {
                            let cx = el.x + el.width / 2;
                            let cy = el.y + el.height / 2;
                            overlay_glide_to(sid, cx, cy, Some(h))?;
                            if cua_ax::win::try_uia_invoke(h, &el) {
                                crate::cua_overlay::client::notify_press(sid, cx, cy);
                                thread::sleep(Duration::from_millis(35));
                                crate::cua_overlay::client::notify_release(sid, cx, cy);
                                return Ok(json!({ "ok": true, "session_id": sid, "action": "click", "via": "uia_pattern", "elementIndex": el_idx }));
                            }
                        }
                    }
                }

                let (sx, sy) = resolve_target_xy(sid, req, hwnd_opt)?;
                let (down, up) = match btn_str.as_str() {
                    "right" | "r" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    "middle" | "m" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                    _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                };
                overlay_glide_to(sid, sx, sy, hwnd_opt)?;
                send_mouse_event(sx, sy, MOUSEEVENTF_MOVE, 0)?;
                send_vk_edges(&hold_vks, false)?;
                for idx in 0..count {
                    crate::cua_overlay::client::notify_press(sid, sx, sy);
                    send_mouse_event(sx, sy, down, 0)?;
                    thread::sleep(Duration::from_millis(if idx + 1 == count { hold_ms } else { 24 }));
                    send_mouse_event(sx, sy, up, 0)?;
                    crate::cua_overlay::client::notify_release(sid, sx, sy);
                    if idx + 1 < count {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
                let rev_vks: Vec<u16> = hold_vks.iter().copied().rev().collect();
                send_vk_edges(&rev_vks, true)?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": "click", "x": sx, "y": sy, "count": count }))
            }
            "drag" => {
                let from_arr = req.get("from").and_then(|v| v.as_array()).ok_or("missing from [x,y]")?;
                let to_arr = req.get("to").and_then(|v| v.as_array()).ok_or("missing to [x,y]")?;
                let fx = from_arr.first().and_then(|v| v.as_i64()).ok_or("invalid from x")? as i32;
                let fy = from_arr.get(1).and_then(|v| v.as_i64()).ok_or("invalid from y")? as i32;
                let tx = to_arr.first().and_then(|v| v.as_i64()).ok_or("invalid to x")? as i32;
                let ty = to_arr.get(1).and_then(|v| v.as_i64()).ok_or("invalid to y")? as i32;
                let steps = req.get("steps").and_then(|v| v.as_u64()).unwrap_or(12).max(1) as u32;

                let (sx0, sy0, sx1, sy1) = if let Some(h) = hwnd_opt {
                    let w = activate_window(h)?;
                    let cache = cua_ax::load_session_cache(sid);
                    let regions = cache.windows.get(&h).map(|e| e.regions.as_slice()).unwrap_or(&[]);
                    let ssid = req.get("screenshotId").and_then(|v| v.as_str());
                    let (a0, b0) = cua_ax::resolve_region_coord(regions, (w.x, w.y), fx, fy, ssid)?;
                    let (a1, b1) = cua_ax::resolve_region_coord(regions, (w.x, w.y), tx, ty, ssid)?;
                    (a0, b0, a1, b1)
                } else {
                    (fx, fy, tx, ty)
                };

                overlay_glide_to(sid, sx0, sy0, hwnd_opt)?;
                send_mouse_event(sx0, sy0, MOUSEEVENTF_MOVE, 0)?;
                thread::sleep(Duration::from_millis(20));
                crate::cua_overlay::client::notify_press(sid, sx0, sy0);
                send_mouse_event(sx0, sy0, MOUSEEVENTF_LEFTDOWN, 0)?;
                let (mut last_x, mut last_y) = (sx0, sy0);
                let mut drag_err: Option<String> = None;
                for step in 1..=steps {
                    if step % 6 == 0 {
                        if let Err(e) = crate::cua_overlay::client::ensure_overlay(sid, hwnd_opt, None) {
                            drag_err = Some(e);
                            break;
                        }
                    }
                    let t = (step as f64) / (steps as f64);
                    let cx = (sx0 as f64 + (sx1 - sx0) as f64 * t).round() as i32;
                    let cy = (sy0 as f64 + (sy1 - sy0) as f64 * t).round() as i32;
                    let _ = crate::cua_overlay::client::send_udp(sid, &json!({ "cmd": "drag_to", "x": cx, "y": cy }));
                    if let Err(e) = send_mouse_event(cx, cy, MOUSEEVENTF_MOVE, 0) {
                        drag_err = Some(e);
                        break;
                    }
                    last_x = cx;
                    last_y = cy;
                    thread::sleep(Duration::from_millis(14));
                }
                if let Some(e) = drag_err {
                    let _ = send_mouse_event(last_x, last_y, MOUSEEVENTF_LEFTUP, 0);
                    crate::cua_overlay::client::notify_release(sid, last_x, last_y);
                    return Err(e);
                }
                send_mouse_event(sx1, sy1, MOUSEEVENTF_LEFTUP, 0)?;
                crate::cua_overlay::client::notify_release(sid, sx1, sy1);
                Ok(json!({ "ok": true, "session_id": sid, "action": "drag", "from": [sx0, sy0], "to": [sx1, sy1] }))
            }
            "scroll" => {
                let wheel_units = if let Some(px) = req.get("pixels").and_then(|v| v.as_i64()) {
                    if px <= 0 { return Err("scroll pixels must be > 0".to_string()); }
                    px as i32
                } else {
                    let amt = req.get("amount").and_then(|v| v.as_i64()).unwrap_or(1).max(1) as i32;
                    amt * (WHEEL_DELTA as i32)
                };
                let (sx, sy) = if let Some(h) = hwnd_opt {
                    let w = activate_window(h)?;
                    if let Some(el_idx) = req.get("elementIndex").and_then(|v| v.as_u64()) {
                        let el = lookup_cached_element(sid, h, el_idx as u32)?;
                        (el.x + el.width / 2, el.y + el.height / 2)
                    } else {
                        let rx = req.get("x").and_then(|v| v.as_i64()).ok_or("scroll requires elementIndex or [x, y]")? as i32;
                        let ry = req.get("y").and_then(|v| v.as_i64()).ok_or("scroll requires elementIndex or [x, y]")? as i32;
                        let cache = cua_ax::load_session_cache(sid);
                        let regions = cache.windows.get(&h).map(|e| e.regions.as_slice()).unwrap_or(&[]);
                        let ssid = req.get("screenshotId").and_then(|v| v.as_str());
                        cua_ax::resolve_region_coord(regions, (w.x, w.y), rx, ry, ssid)?
                    }
                } else {
                    resolve_target_xy(sid, req, None)?
                };
                let dir = req.get("direction").and_then(|v| v.as_str()).unwrap_or("down").to_ascii_lowercase();
                let (flag, delta) = match dir.as_str() {
                    "up" | "u" => (MOUSEEVENTF_WHEEL, wheel_units as u32),
                    "down" | "d" => (MOUSEEVENTF_WHEEL, (-wheel_units) as u32),
                    "right" | "r" => (MOUSEEVENTF_HWHEEL, wheel_units as u32),
                    "left" | "l" => (MOUSEEVENTF_HWHEEL, (-wheel_units) as u32),
                    other => return Err(format!("invalid scroll direction '{}'", other)),
                };
                overlay_glide_to(sid, sx, sy, hwnd_opt)?;
                crate::cua_overlay::client::notify_ripple(sid, sx, sy);
                send_mouse_event(sx, sy, MOUSEEVENTF_MOVE, 0)?;
                send_mouse_event(sx, sy, flag, delta)?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": "scroll", "x": sx, "y": sy }))
            }
            "paste" => {
                let text = req.get("text").and_then(|v| v.as_str()).ok_or("missing text for paste")?;
                let fmt = req.get("format").and_then(|v| v.as_str()).unwrap_or("text");
                if !matches!(fmt, "text" | "md" | "html") {
                    return Err(format!("unsupported paste format '{}' (expected 'text', 'md', or 'html')", fmt));
                }
                if let Some(h) = hwnd_opt {
                    let f = activate_window(h)?;
                    overlay_sync_win(sid, &f)?;
                } else {
                    crate::cua_overlay::client::ensure_overlay(sid, None, None)?;
                }
                write_clipboard(text, fmt)?;
                thread::sleep(Duration::from_millis(20));
                send_key_combo("ctrl+v")?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": "paste", "format": fmt, "bytes": text.len() }))
            }
            "clipboard" => {
                if req.get("get").and_then(|v| v.as_bool()).unwrap_or(false) || req.get("text").is_none() {
                    let txt = read_clipboard_text()?;
                    Ok(json!({ "ok": true, "session_id": sid, "text": txt }))
                } else {
                    let txt = req.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let fmt = req.get("format").and_then(|v| v.as_str()).unwrap_or("text");
                    write_clipboard(txt, fmt)?;
                    Ok(json!({ "ok": true, "session_id": sid, "bytes": txt.len() }))
                }
            }
            "type" | "type-text" | "typetext" => {
                let text = req.get("text").and_then(|v| v.as_str()).ok_or("missing text")?;
                if let Some(h) = hwnd_opt {
                    let f = activate_window(h)?;
                    overlay_sync_win(sid, &f)?;
                    if let Some(el_idx) = req.get("elementIndex").and_then(|v| v.as_u64()) {
                        let el = lookup_cached_element(sid, h, el_idx as u32)?;
                        let cx = el.x + el.width / 2;
                        let cy = el.y + el.height / 2;
                        overlay_glide_to(sid, cx, cy, Some(h))?;
                        crate::cua_overlay::client::notify_ripple(sid, cx, cy);
                        send_mouse_event(cx, cy, MOUSEEVENTF_MOVE, 0)?;
                        send_mouse_event(cx, cy, MOUSEEVENTF_LEFTDOWN, 0)?;
                        send_mouse_event(cx, cy, MOUSEEVENTF_LEFTUP, 0)?;
                        thread::sleep(Duration::from_millis(30));
                    }
                } else {
                    crate::cua_overlay::client::ensure_overlay(sid, None, None)?;
                }
                let chars = send_unicode_text(text)?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": "type", "chars_sent": chars }))
            }
            "key" | "keys" | "presskey" => {
                let combo = req.get("keys").or_else(|| req.get("key")).and_then(|v| v.as_str()).ok_or("missing keys")?;
                if let Some(h) = hwnd_opt {
                    let f = activate_window(h)?;
                    overlay_sync_win(sid, &f)?;
                } else {
                    crate::cua_overlay::client::ensure_overlay(sid, None, None)?;
                }
                if parse_key_combo_to_vk(combo).map(|v| v.contains(&0x1Bu16)).unwrap_or(false) {
                    crate::cua_overlay::client::notify_suppress_esc(sid, 550);
                }
                let hold_ms = req.get("durationMs").and_then(|v| v.as_u64()).unwrap_or(0);
                let vks = send_key_combo_with_hold(combo, hold_ms)?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": "key", "keys": combo, "vk_count": vks.len() }))
            }
            "set-value" | "setvalue" => {
                let h = hwnd_opt.ok_or("setValue requires windowId/hwnd")?;
                let el_idx = req.get("elementIndex").and_then(|v| v.as_u64()).ok_or("missing elementIndex")? as u32;
                let val = req.get("value").and_then(|v| v.as_str()).ok_or("missing value")?;
                let f = activate_window(h)?;
                overlay_sync_win(sid, &f)?;
                let el = lookup_cached_element(sid, h, el_idx)?;
                let cx_v = el.x + el.width / 2;
                let cy_v = el.y + el.height / 2;
                overlay_glide_to(sid, cx_v, cy_v, Some(h))?;
                crate::cua_overlay::client::notify_ripple(sid, cx_v, cy_v);
                if cua_ax::win::try_uia_set_value(h, &el, val) {
                    cua_ax::record_mutation(sid);
                    return Ok(json!({ "ok": true, "session_id": sid, "via": "uia_value_pattern" }));
                }
                let cx = el.x + el.width / 2;
                let cy = el.y + el.height / 2;
                send_mouse_event(cx, cy, MOUSEEVENTF_MOVE, 0)?;
                send_mouse_event(cx, cy, MOUSEEVENTF_LEFTDOWN, 0)?;
                send_mouse_event(cx, cy, MOUSEEVENTF_LEFTUP, 0)?;
                thread::sleep(Duration::from_millis(30));
                send_key_combo("ctrl+a")?;
                thread::sleep(Duration::from_millis(20));
                write_clipboard(val, "text")?;
                send_key_combo("ctrl+v")?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "via": "focus_select_paste" }))
            }
            "secondary" | "secondary-action" | "performsecondaryaction" => {
                let h = hwnd_opt.ok_or("performSecondaryAction requires windowId/hwnd")?;
                let el_idx = req.get("elementIndex").and_then(|v| v.as_u64()).ok_or("missing elementIndex")? as u32;
                let act_name = req.get("secondaryAction").or_else(|| req.get("actionName")).and_then(|v| v.as_str()).ok_or("missing secondaryAction")?;
                let el = lookup_cached_element(sid, h, el_idx)?;
                let _ = cua_ax::validate_exposed_secondary_action(&el, act_name)?;
                let f = activate_window(h)?;
                overlay_sync_win(sid, &f)?;
                let cx_s = el.x + el.width / 2;
                let cy_s = el.y + el.height / 2;
                overlay_glide_to(sid, cx_s, cy_s, Some(h))?;
                crate::cua_overlay::client::notify_ripple(sid, cx_s, cy_s);
                let _ = cua_ax::win::uia_secondary_action(h, &el, act_name)?;
                cua_ax::record_mutation(sid);
                Ok(json!({ "ok": true, "session_id": sid, "action": "performSecondaryAction", "secondaryAction": act_name }))
            }
            "browsers" | "listbrowsers" => Ok(json!({ "ok": true, "browsers": cua_cdp::list_browsers_json() })),
            "getbrowser" => {
                let id_or_u = req.get("id").or_else(|| req.get("url")).and_then(|v| v.as_str());
                cua_cdp::get_browser_json(id_or_u)
            }
            "tabs" | "listtabs" => {
                let b = req.get("browser").and_then(|v| v.as_str());
                Ok(json!({ "ok": true, "tabs": cua_cdp::list_tabs_raw(b)? }))
            }
            "new-tab" | "createbrowsertab" => {
                let b = req.get("browserId").or_else(|| req.get("browser")).and_then(|v| v.as_str()).ok_or("missing browserId")?;
                let u = req.get("url").and_then(|v| v.as_str());
                cua_cdp::create_browser_tab(b, u)
            }
            "gettab" => {
                let r = req.get("reference").ok_or("missing tab reference")?;
                let b = req.get("browser").and_then(|v| v.as_str());
                cua_cdp::get_tab_with_state(r, b)
            }
            "tab-op" | "tabop" => cua_cdp::execute_tab_op(req),
            "reset-tab-cache" | "resettabcache" => { cua_cdp::reset_tab_obs_cache(); Ok(json!({ "ok": true })) },
            "overlay" => {
                if req.get("stop") == Some(&Value::Bool(true)) {
                    crate::cua_overlay::client::notify_stop(sid);
                crate::rdp::notify_cua_activity(sid, false);
                } else {
                    crate::cua_overlay::client::ensure_overlay(sid, hwnd_opt, req.get("title").and_then(|v| v.as_str()))?;
                }
                Ok(json!({ "ok": true, "session_id": sid, "action": "overlay" }))
            }
            "turn-ended" | "turn_ended" | "end_turn" => {
                crate::cua_overlay::client::notify_stop(sid);
                crate::rdp::notify_cua_activity(sid, false);
                Ok(json!({ "ok": true, "session_id": sid, "action": "turn_ended" }))
            }
            other => Err(format!("unknown cua action '{}'", other)),
        }
    }



    pub fn dispatch_cua_win(req: &Value) -> Result<Value, String> {
        let action = req.get("action").and_then(|v| v.as_str()).unwrap_or("");
        if action.eq_ignore_ascii_case("sessions") || action.eq_ignore_ascii_case("listsessions") {
            let sessions = crate::win_runas::list_sessions()?;
            let arr: Vec<Value> = sessions.into_iter().map(|s| json!({
                "session_id": s.session_id, "domain": s.domain, "username": s.username, "state": s.state
            })).collect();
            return Ok(json!({ "ok": true, "sessions": arr }));
        }
        if matches!(action.to_ascii_lowercase().as_str(), "ensure_session" | "ensuresession" | "rdp_ensure" | "rdp") {
            let mut sub = req.clone();
            if let Some(obj) = sub.as_object_mut() {
                if let Some(ra) = obj.remove("rdpAction") {
                    obj.insert("action".to_string(), ra);
                } else {
                    obj.insert("action".to_string(), json!("ensure"));
                }
            }
            return crate::rdp::dispatch_rdp_value(&sub);
        }
        if action.eq_ignore_ascii_case("launch") || action.eq_ignore_ascii_case("launch_app") {
            let raw_app = req.get("app").and_then(|v| v.as_str()).ok_or("missing app to launch")?;
            let (prog, mut extra_args, exe_hint) = resolve_windows_app_launch(raw_app)?;
            if let Some(arr) = req.get("args").and_then(|v| v.as_array()) {
                for item in arr {
                    if let Some(s) = item.as_str() { extra_args.push(s.to_string()); }
                }
            }
            let mut eff_launch_sid = req.get("sessionId").and_then(|v| v.as_u64()).map(|n| n as u32);
            if eff_launch_sid.is_none() {
                let want_u = req.get("user").and_then(|v| v.as_str());
                if let Some(bsid) = crate::rdp::maybe_auto_bootstrap_session(want_u)? {
                    eff_launch_sid = Some(bsid);
                } else if let Some(raw_u) = want_u.map(str::trim).filter(|s| !s.is_empty()) {
                    let bare_u = raw_u.rsplit_once(char::from(92)).map(|(_, u)| u).unwrap_or(raw_u);
                    if let Ok(list) = crate::win_runas::list_sessions() {
                        if let Some(found) = list.iter().find(|s| s.username.eq_ignore_ascii_case(bare_u) && s.state.eq_ignore_ascii_case("Active")).or_else(|| list.iter().find(|s| s.username.eq_ignore_ascii_case(bare_u))) {
                            eff_launch_sid = Some(found.session_id);
                        }
                    }
                }
            }
            let query_matching = |hint: &str| -> Vec<Value> {
                if hint.is_empty() { return Vec::new(); }
                let mut q = serde_json::Map::new();
                q.insert("action".into(), json!("listWindows"));
                if let Some(sid) = eff_launch_sid { q.insert("sessionId".into(), json!(sid)); }
                else if let Some(u) = req.get("user") { q.insert("user".into(), u.clone()); }
                let stem = std::path::Path::new(hint).file_stem().and_then(|s| s.to_str()).unwrap_or(hint).to_ascii_lowercase();
                dispatch_cua_win(&Value::Object(q))
                    .ok()
                    .and_then(|r| r.get("windows").and_then(|w| w.as_array()).map(|arr| {
                        arr.iter().filter(|it| it.get("app").and_then(|a| a.as_str()).map(|a| a.to_ascii_lowercase().contains(&stem)).unwrap_or(false)).cloned().collect()
                    }))
                    .unwrap_or_default()
            };
            let before_wins = query_matching(&exe_hint);
            let before_ids: Vec<i64> = before_wins.iter().filter_map(|w| w.get("hwnd").or_else(|| w.get("id")).and_then(|v| v.as_i64())).collect();
            let mut launch_args = Vec::new();
            if let Some(sid) = eff_launch_sid {
                launch_args.push("--session".to_string());
                launch_args.push(sid.to_string());
            }
            if let Some(u) = req.get("user").and_then(|v| v.as_str()) {
                launch_args.push("--expect-user".to_string());
                launch_args.push(u.to_string());
            }
            launch_args.push(prog.clone());
            launch_args.extend(extra_args);
            let code = crate::win_runas::run_desktop_launch_quiet(&launch_args);
            if code != 0 {
                return Err(format!("launch '{}' (resolved '{}') failed (exit={})", raw_app, prog, code));
            }
            let mut launched_win: Option<Value> = None;
            if !exe_hint.is_empty() {
                let deadline = Instant::now() + Duration::from_millis(3200);
                while Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(160));
                    let cur = query_matching(&exe_hint);
                    if let Some(nw) = cur.iter().find(|w| w.get("hwnd").or_else(|| w.get("id")).and_then(|v| v.as_i64()).map(|id| !before_ids.contains(&id)).unwrap_or(false)).cloned().or_else(|| if cur.len() > before_wins.len() { cur.first().cloned() } else { None }) { launched_win = Some(nw); break; }
                }
            } else { thread::sleep(Duration::from_millis(450)); }
            let mut out = json!({ "ok": true, "action": "launch", "app": raw_app, "resolved": prog });
            if let (Some(obj), Some(nw)) = (out.as_object_mut(), launched_win) {
                if let Some(id) = nw.get("hwnd").or_else(|| nw.get("id")) { obj.insert("windowId".into(), id.clone()); }
                if let Some(t) = nw.get("title") { obj.insert("title".into(), t.clone()); }
                if let Some(a) = nw.get("app") { obj.insert("matchedApp".into(), a.clone()); }
            }
            return Ok(out);
        }

        // Browser CDP commands operate over 127.0.0.1 TCP and can run directly if already in user session,
        // or hop into user session so LOCALAPPDATA DevToolsActivePort matches the desktop user.
        let cur_sid = current_session_id();
        let in_here = req.get("inSessionHere").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut req_sid = req.get("sessionId").and_then(|v| v.as_u64()).map(|n| n as u32);
        let req_user = req.get("user").and_then(|v| v.as_str());

        let wants_current = in_here
            || (cur_sid != 0 && req_user.is_none() && req_sid.map(|s| s == cur_sid).unwrap_or(true));
        if wants_current {
            return execute_in_session(req);
        }
        if req_sid.is_none() {
            if let Some(bsid) = crate::rdp::maybe_auto_bootstrap_session(req_user)? {
                req_sid = Some(bsid);
            }
        }

        // Hop from Session 0 (LocalSystem) into target interactive WTS session via piped --cua --json-stdin
        // (avoids Windows 32,767-char CreateProcessAsUserW lpCommandLine ceiling and hides text from Win32_Process.CommandLine).
        let mut child_req = req.clone();
        if let Some(obj) = child_req.as_object_mut() {
            obj.insert("inSessionHere".to_string(), Value::Bool(true));
            if let Ok(ports) = std::env::var("CUA_CDP_PORTS") {
                if !ports.trim().is_empty() {
                    obj.insert("__cdpPorts".to_string(), Value::String(ports));
                }
            }
            if let Ok(benv) = std::env::var("CUA_REPL_BROWSER_ENV") {
                if !benv.trim().is_empty() {
                    obj.insert("__browserEnv".to_string(), Value::String(benv));
                }
            }
        }
        let mut payload_bytes = child_req.to_string().into_bytes();
        let exe = std::env::current_exe().map_err(|e| format!("cannot resolve current_exe: {}", e))?;
        let spec = crate::win_runas::NativeProcSpec {
            file: exe.to_string_lossy().into_owned(),
            args: vec!["--cua".to_string(), "--json-stdin".to_string()],
            stdin_bytes: std::mem::take(&mut payload_bytes),
            user: if req_sid.is_none() { req_user.map(String::from) } else { None },
            session: req_sid,
            active: req_sid.is_none() && req_user.is_none(),
            elevated: true,
            in_session: true,
            ..Default::default()
        };
        let res = crate::win_runas::run_native_proc(&spec);
        drop(spec);
        let res = res.map_err(|e| format!("cua session hop failed: {}", e))?;
        if res.exit_code != 0 {
            let err_txt = String::from_utf8_lossy(&res.stderr).trim().to_string();
            let out_txt = String::from_utf8_lossy(&res.stdout).trim().to_string();
            return Err(format!(
                "{}{}",
                err_txt,
                if out_txt.is_empty() { String::new() } else { format!(" {}", out_txt) }
            ));
        }
        let out_str = String::from_utf8_lossy(&res.stdout);
        serde_json::from_str(out_str.trim())
            .map_err(|e| format!("invalid JSON from in-session cua helper: {}", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cua_cli_post_action_session_and_user_flags() {
        let t1: Vec<String> = ["cua", "windows", "--session", "5"].iter().map(|s| s.to_string()).collect();
        let r1 = cli_tokens_to_request(&t1).unwrap();
        assert_eq!(r1["action"], "windows");
        assert_eq!(r1["sessionId"], 5);
        let t2: Vec<String> = ["cua", "windows", "--user", "zcode"].iter().map(|s| s.to_string()).collect();
        let r2 = cli_tokens_to_request(&t2).unwrap();
        assert_eq!(r2["user"], "zcode");
    }

    #[test]
    fn test_resolve_windows_app_launch_splits_cmdline_args() {
        let (p1, a1, h1) = resolve_windows_app_launch("notepad.exe C:/Windows/Temp/note.txt").unwrap();
        assert_eq!(p1, "notepad.exe");
        assert_eq!(a1, vec!["C:/Windows/Temp/note.txt".to_string()]);
        assert_eq!(h1, "notepad.exe");

        let (p2, a2, h2) = resolve_windows_app_launch(r#""C:/Program Files/App/my app.exe" --flag "hello world""#).unwrap();
        assert_eq!(p2, "C:/Program Files/App/my app.exe");
        assert_eq!(a2, vec!["--flag".to_string(), "hello world".to_string()]);
        assert_eq!(h2, "my app.exe");
    }

    #[test]
    fn test_known_folder_aumid_resolution_and_roundtrip() {
        let (prog, args, hint) = resolve_windows_app_launch(r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\mspaint.exe").unwrap();
        assert!(prog.to_ascii_lowercase().ends_with(r"\system32\mspaint.exe"));
        assert!(args.is_empty());
        assert_eq!(hint.to_ascii_lowercase(), "mspaint.exe");
        assert_eq!(path_to_known_folder_aumid(r"C:\Windows\System32\mspaint.exe"), r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\mspaint.exe");
        let (uwp_prog, uwp_args, _) = resolve_windows_app_launch("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App").unwrap();
        assert!(uwp_prog.to_ascii_lowercase().ends_with("explorer.exe"));
        assert_eq!(uwp_args, vec!["shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"]);
    }

    #[test]
    fn test_cli_tokens_to_request_full_actions() {
        let toks: Vec<String> = vec!["cua", "--session", "2", "click", "--hwnd", "0x1A2B", "--element", "7"]
            .into_iter().map(String::from).collect();
        let r = cli_tokens_to_request(&toks).unwrap();
        assert_eq!(r["sessionId"], 2);
        assert_eq!(r["action"], "click");
        assert_eq!(r["hwnd"], 0x1A2B);
        assert_eq!(r["elementIndex"], 7);

        let sel: Vec<String> = vec!["cua", "select-text", "--hwnd", "100", "--element", "3", "--text", "hello", "--selection-type", "cursor_after"]
            .into_iter().map(String::from).collect();
        let rs = cli_tokens_to_request(&sel).unwrap();
        assert_eq!(rs["action"], "select-text");
        assert_eq!(rs["selectionType"], "cursor_after");
    }

    #[test]
    fn test_cf_html_payload_offsets() {
        let frag = "<b>Hello CUA</b>";
        let payload = build_cf_html_payload(frag);
        assert_eq!(*payload.last().unwrap(), 0u8);
        let s = std::str::from_utf8(&payload[..payload.len() - 1]).unwrap();
        let start_html: usize = s.lines().nth(1).unwrap().strip_prefix("StartHTML:").unwrap().parse().unwrap();
        let end_html: usize = s.lines().nth(2).unwrap().strip_prefix("EndHTML:").unwrap().parse().unwrap();
        let start_frag: usize = s.lines().nth(3).unwrap().strip_prefix("StartFragment:").unwrap().parse().unwrap();
        let end_frag: usize = s.lines().nth(4).unwrap().strip_prefix("EndFragment:").unwrap().parse().unwrap();
        assert_eq!(&s[start_frag..end_frag], frag);
        assert!(s[start_html..end_html].starts_with("<html>"));
        assert!(s[start_html..end_html].ends_with("</html>"));
    }

    #[test]
    fn test_parse_key_combo_xdotool_and_coord_norm() {
        assert_eq!(parse_key_combo_to_vk("ctrl+s").unwrap(), vec![0x11, 0x53]);
        assert_eq!(parse_key_combo_to_vk("alt+f4").unwrap(), vec![0x12, 0x73]);
        assert_eq!(parse_key_combo_to_vk("Return").unwrap(), vec![0x0D]);
        assert_eq!(parse_key_combo_to_vk("KP_Enter").unwrap(), vec![0x0D]);
        assert_eq!(parse_key_combo_to_vk("BackSpace").unwrap(), vec![0x08]);
        assert_eq!(parse_key_combo_to_vk("Prior").unwrap(), vec![0x21]);
        assert_eq!(parse_key_combo_to_vk("Next").unwrap(), vec![0x22]);
        assert_eq!(parse_key_combo_to_vk("super+c").unwrap(), vec![0x5B, 0x43]);
        assert_eq!(parse_key_combo_to_vk("Control_L+Shift_L+F12").unwrap(), vec![0x11, 0x10, 0x7B]);
        assert_eq!(parse_key_combo_to_vk("KP_0").unwrap(), vec![0x60]);
        assert_eq!(parse_key_combo_to_vk("KP_Add").unwrap(), vec![0x6B]);
        assert_eq!(normalize_virtual_desktop_coord(0, 0, 0, 0, 1920, 1080), (0, 0));
        assert_eq!(normalize_virtual_desktop_coord(1919, 1079, 0, 0, 1920, 1080), (65535, 65535));
    }

    #[test]
    fn test_getapp_unique_window_matching() {
        let wins = vec![
            (101isize, "calc.exe".to_string(), r"C:\Windows\System32\calc.exe".to_string(), "Calculator".to_string()),
            (202isize, "Code.exe".to_string(), r"C:\Program Files\VSCode\Code.exe".to_string(), "main.rs - DropbearWin".to_string()),
            (203isize, "Code.exe".to_string(), r"C:\Program Files\VSCode\Code.exe".to_string(), "qjs.rs - DropbearWin".to_string()),
        ];
        assert_eq!(match_unique_app_window("Calculator", &wins).unwrap(), 101);
        assert!(match_unique_app_window("Code", &wins).is_err());
        assert_eq!(match_unique_app_window("main.rs", &wins).unwrap(), 202);
        assert!(match_unique_app_window("NonExistentApp", &wins).is_err());
    }
}
