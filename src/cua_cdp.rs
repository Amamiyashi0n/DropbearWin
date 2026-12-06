#![cfg_attr(not(windows), allow(dead_code))]
//! Pure-Rust Chrome/Edge DevTools Protocol (CDP) client & Browser/Tab CUA engine.

use rand::RngCore;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct CdpEndpoint {
    pub id: String,
    pub port: u16,
    pub name: String,
    pub family: String,
}

#[derive(Debug, Clone, Default)]
struct TabObsEntry {
    last_ax_text: Option<String>,
    last_was_screenshot_only: bool,
}

static TAB_OBS_CACHE: OnceLock<Mutex<HashMap<String, TabObsEntry>>> = OnceLock::new();

fn tab_obs_map() -> &'static Mutex<HashMap<String, TabObsEntry>> {
    TAB_OBS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn tab_obs_disk_path() -> PathBuf {
    let dir = crate::sftp::default_transfer_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join("dropbear-cua-tabs-cache.json")
}

fn load_tab_obs_disk(map: &mut HashMap<String, TabObsEntry>) {
    if !map.is_empty() {
        return;
    }
    let Ok(txt) = fs::read_to_string(tab_obs_disk_path()) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&txt) else {
        return;
    };
    if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            map.insert(
                k.clone(),
                TabObsEntry {
                    last_ax_text: v.get("last_ax_text").and_then(|s| s.as_str()).map(|s| s.to_string()),
                    last_was_screenshot_only: v
                        .get("last_was_screenshot_only")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false),
                },
            );
        }
    }
}

fn save_tab_obs_disk(map: &HashMap<String, TabObsEntry>) {
    let mut obj = serde_json::Map::new();
    for (k, v) in map {
        obj.insert(
            k.clone(),
            json!({
                "last_ax_text": v.last_ax_text,
                "last_was_screenshot_only": v.last_was_screenshot_only,
            }),
        );
    }
    if let Ok(s) = serde_json::to_string(&Value::Object(obj)) {
        let _ = fs::write(tab_obs_disk_path(), s);
    }
}

pub fn reset_tab_obs_cache() {
    if let Ok(mut m) = tab_obs_map().lock() {
        m.clear();
    }
    let _ = fs::remove_file(tab_obs_disk_path());
}

pub fn format_tab_ax_observation(tab_id: &str, curr_full: &str, disable_diffing: bool) -> String {
    let mut guard = match tab_obs_map().lock() {
        Ok(g) => g,
        Err(_) => return curr_full.to_string(),
    };
    load_tab_obs_disk(&mut guard);
    let entry = guard.entry(tab_id.to_string()).or_default();
    let out = if disable_diffing || entry.last_was_screenshot_only {
        curr_full.to_string()
    } else if let Some(ref prev) = entry.last_ax_text {
        crate::cua_ax::diff_ax_state(prev, curr_full)
    } else {
        curr_full.to_string()
    };
    entry.last_ax_text = Some(curr_full.to_string());
    entry.last_was_screenshot_only = false;
    save_tab_obs_disk(&guard);
    out
}

pub fn mark_tab_screenshot_only(tab_id: &str) {
    if let Ok(mut guard) = tab_obs_map().lock() {
        load_tab_obs_disk(&mut guard);
        let entry = guard.entry(tab_id.to_string()).or_default();
        entry.last_was_screenshot_only = true;
        save_tab_obs_disk(&guard);
    }
}

pub fn is_newtab_url(url: &str) -> bool {
    let low = url.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "chrome://newtab"
            | "chrome://newtab/"
            | "edge://newtab"
            | "edge://newtab/"
            | "brave://newtab"
            | "brave://newtab/"
            | "about:newtab"
    )
}

fn parse_ws_url(ws_url: &str) -> Result<(String, u16, String), String> {
    let rest = ws_url
        .strip_prefix("ws://")
        .ok_or_else(|| format!("unsupported CDP WebSocket URL '{}' (expected ws://)", ws_url))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port_str) = host_port
        .rsplit_once(':')
        .ok_or_else(|| format!("missing port in ws URL '{}'", ws_url))?;
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("invalid port in ws URL '{}'", ws_url))?;
    let connect_host = if host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1".to_string()
    } else {
        host.to_string()
    };
    Ok((connect_host, port, path.to_string()))
}

pub fn http_request_local(
    port: u16,
    method: &str,
    path: &str,
    timeout_ms: u64,
) -> Result<(u16, Vec<u8>), String> {
    let addr: SocketAddr = format!("127.0.0.1:{}", port)
        .parse()
        .map_err(|e| format!("addr error: {}", e))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms))
        .map_err(|e| format!("connect 127.0.0.1:{} failed: {}", port, e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms.max(1500))));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(timeout_ms.max(1500))));

    let cl_hdr = if method.eq_ignore_ascii_case("PUT") || method.eq_ignore_ascii_case("POST") {
        "Content-Length: 0\r\n"
    } else {
        ""
    };
    let req = format!(
        "{} {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n{}\r\n",
        method, path, port, cl_hdr
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("http write error: {}", e))?;
    read_http_response_framed(&mut stream)
}


fn read_http_response_framed(stream: &mut TcpStream) -> Result<(u16, Vec<u8>), String> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    let mut hdr_end: Option<usize> = None;
    let mut expected_body_len: Option<usize> = None;
    let mut is_chunked = false;

    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if hdr_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        hdr_end = Some(end);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            let low = line.to_ascii_lowercase();
                            if let Some(rest) = low.strip_prefix("content-length:") {
                                if let Ok(cl) = rest.trim().parse::<usize>() {
                                    expected_body_len = Some(cl);
                                }
                            } else if low.starts_with("transfer-encoding:") && low.contains("chunked") {
                                is_chunked = true;
                            }
                        }
                    }
                }
                if let Some(end) = hdr_end {
                    if let Some(cl) = expected_body_len {
                        if raw.len() >= end + cl {
                            raw.truncate(end + cl);
                            break;
                        }
                    } else if is_chunked && raw[end..].windows(5).any(|w| w == b"0\r\n\r\n") {
                        break;
                    }
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                if hdr_end.is_some() {
                    break;
                }
                return Err(format!("http read timeout: {}", e));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if hdr_end.is_some() {
                    break;
                }
                return Err(format!("http read error: {}", e));
            }
        }
    }
    parse_http_response(&raw)
}

pub fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let split_pos = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response (missing header terminator)".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split_pos]);
    let body = &raw[split_pos + 4..];
    let status_line = head.lines().next().unwrap_or("");
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid HTTP status line '{}'", status_line))?;

    let is_chunked = head.lines().any(|l| {
        let low = l.to_ascii_lowercase();
        low.starts_with("transfer-encoding:") && low.contains("chunked")
    });
    if !is_chunked {
        return Ok((code, body.to_vec()));
    }
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < body.len() {
        let Some(rel_end) = body[idx..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let len_str = String::from_utf8_lossy(&body[idx..idx + rel_end]);
        let hex_part = len_str.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        idx += rel_end + 2;
        if chunk_len == 0 || idx + chunk_len > body.len() {
            break;
        }
        out.extend_from_slice(&body[idx..idx + chunk_len]);
        idx += chunk_len + 2;
    }
    Ok((code, out))
}

pub fn encode_ws_client_frame(opcode: u8, payload: &[u8], mask_key: [u8; 4]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | (opcode & 0x0F));
    let len = payload.len();
    if len <= 125 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask_key);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask_key[i & 3]);
    }
    frame
}

struct CdpSession {
    stream: TcpStream,
    buf: Vec<u8>,
    next_id: u64,
}

impl CdpSession {
    fn connect(ws_url: &str) -> Result<Self, String> {
        let (host, port, path) = parse_ws_url(ws_url)?;
        let addr: SocketAddr = format!("{}:{}", host, port)
            .parse()
            .map_err(|e| format!("invalid ws socket addr: {}", e))?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(2000))
            .map_err(|e| format!("ws connect {} failed: {}", addr, e))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

        let mut nonce = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ws_key = crate::qjs::b64_encode(&nonce);
        let handshake = format!(
            "GET {} HTTP/1.1\r\nHost: {}:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            path, host, port, ws_key
        );
        stream
            .write_all(handshake.as_bytes())
            .map_err(|e| format!("ws handshake write failed: {}", e))?;

        let mut buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 2048];
        let hdr_end = loop {
            let n = stream
                .read(&mut tmp)
                .map_err(|e| format!("ws handshake read failed: {}", e))?;
            if n == 0 {
                return Err("ws server closed during handshake".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if buf.len() > 16384 {
                return Err("ws handshake header too large".to_string());
            }
        };
        let head = String::from_utf8_lossy(&buf[..hdr_end]);
        if !head.starts_with("HTTP/1.1 101") {
            return Err(format!(
                "ws upgrade rejected: {}",
                head.lines().next().unwrap_or("")
            ));
        }
        let leftover = buf[hdr_end..].to_vec();
        Ok(Self {
            stream,
            buf: leftover,
            next_id: 1,
        })
    }

    fn fill_at_least(&mut self, needed: usize) -> Result<(), String> {
        let mut tmp = [0u8; 16384];
        while self.buf.len() < needed {
            let n = self
                .stream
                .read(&mut tmp)
                .map_err(|e| format!("ws read error: {}", e))?;
            if n == 0 {
                return Err("unexpected EOF on CDP WebSocket".to_string());
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(())
    }

    fn read_message(&mut self) -> Result<String, String> {
        let mut message_bytes = Vec::new();
        loop {
            self.fill_at_least(2)?;
            let b0 = self.buf[0];
            let b1 = self.buf[1];
            let fin = (b0 & 0x80) != 0;
            let opcode = b0 & 0x0F;
            let masked = (b1 & 0x80) != 0;
            let mut len = (b1 & 0x7F) as usize;
            let mut header_len = 2usize;

            if len == 126 {
                self.fill_at_least(4)?;
                len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                header_len = 4;
            } else if len == 127 {
                self.fill_at_least(10)?;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&self.buf[2..10]);
                len = u64::from_be_bytes(arr) as usize;
                header_len = 10;
            }

            let mask_offset = header_len;
            if masked {
                header_len += 4;
            }
            self.fill_at_least(header_len + len)?;
            let mut payload = self.buf[header_len..header_len + len].to_vec();
            if masked {
                let mk = [
                    self.buf[mask_offset],
                    self.buf[mask_offset + 1],
                    self.buf[mask_offset + 2],
                    self.buf[mask_offset + 3],
                ];
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mk[i & 3];
                }
            }
            self.buf.drain(..header_len + len);

            match opcode {
                0x8 => return Err("CDP WebSocket closed by browser".to_string()),
                0x9 => {
                    let mut mk = [0u8; 4];
                    rand::thread_rng().fill_bytes(&mut mk);
                    let pong = encode_ws_client_frame(0xA, &payload, mk);
                    let _ = self.stream.write_all(&pong);
                    continue;
                }
                0xA => continue,
                0x0 | 0x1 | 0x2 => {
                    message_bytes.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message_bytes)
                            .map_err(|e| format!("invalid UTF-8 in CDP frame: {}", e));
                    }
                }
                _ => continue,
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();
        let mut mask = [0u8; 4];
        rand::thread_rng().fill_bytes(&mut mask);
        let frame = encode_ws_client_frame(0x1, payload.as_bytes(), mask);
        self.stream
            .write_all(&frame)
            .map_err(|e| format!("ws send '{}' failed: {}", method, e))?;

        loop {
            let txt = self.read_message()?;
            let Ok(v) = serde_json::from_str::<Value>(&txt) else {
                continue;
            };
            if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                if let Some(err) = v.get("error") {
                    return Err(format!("CDP {} error: {}", method, err));
                }
                return Ok(v.get("result").cloned().unwrap_or_else(|| json!({})));
            }
        }
    }
}

fn candidate_cdp_ports() -> Vec<u16> {
    let mut ports = BTreeSet::new();
    for p in 9222..=9226 {
        ports.insert(p);
    }
    if let Ok(extra) = std::env::var("CUA_CDP_PORTS") {
        for tok in extra.split(',') {
            if let Ok(p) = tok.trim().parse::<u16>() {
                ports.insert(p);
            }
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app);
        let rels = [
            "Google/Chrome/User Data/DevToolsActivePort",
            "Microsoft/Edge/User Data/DevToolsActivePort",
            "BraveSoftware/Brave-Browser/User Data/DevToolsActivePort",
            "Chromium/User Data/DevToolsActivePort",
        ];
        for r in &rels {
            if let Ok(txt) = fs::read_to_string(base.join(r)) {
                if let Some(first) = txt.lines().next() {
                    if let Ok(p) = first.trim().parse::<u16>() {
                        ports.insert(p);
                    }
                }
            }
        }
    }
    ports.into_iter().collect()
}

pub fn discover_browsers() -> Vec<CdpEndpoint> {
    let mut out = Vec::new();
    for port in candidate_cdp_ports() {
        let Ok((code, body)) = http_request_local(port, "GET", "/json/version", 45) else {
            continue;
        };
        if code != 200 {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&String::from_utf8_lossy(&body)) else {
            continue;
        };
        let browser_str = v
            .get("Browser")
            .and_then(|s| s.as_str())
            .unwrap_or("Chromium");
        let low = browser_str.to_ascii_lowercase();
        let family = if low.contains("edg") {
            "edge"
        } else if low.contains("brave") {
            "brave"
        } else {
            "chromium"
        };
        out.push(CdpEndpoint {
            id: format!("cdp-{}", port),
            port,
            name: browser_str.to_string(),
            family: family.to_string(),
        });
    }
    out
}

pub fn list_browsers_json() -> Value {
    let arr: Vec<Value> = discover_browsers()
        .into_iter()
        .map(|b| {
            json!({
                "id": b.id,
                "name": b.name,
                "family": b.family,
                "type": "cdp",
                "port": b.port,
            })
        })
        .collect();
    json!(arr)
}

fn resolve_browser_port(browser_id_or_url: Option<&str>) -> Result<CdpEndpoint, String> {
    let env_fallback = std::env::var("CUA_REPL_BROWSER_ENV").ok();
    let effective = browser_id_or_url
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| env_fallback.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()));

    if let Some(trimmed) = effective {
        if let Some(p_str) = trimmed.strip_prefix("cdp-") {
            if let Ok(port) = p_str.parse::<u16>() {
                return Ok(CdpEndpoint {
                    id: format!("cdp-{}", port),
                    port,
                    name: format!("CDP Browser ({})", port),
                    family: "chromium".to_string(),
                });
            }
        }
        if let Some(rest) = trimmed
            .strip_prefix("http://")
            .or_else(|| trimmed.strip_prefix("ws://"))
        {
            let hp = rest.split('/').next().unwrap_or(rest);
            if let Some((_, p_str)) = hp.rsplit_once(':') {
                if let Ok(port) = p_str.parse::<u16>() {
                    return Ok(CdpEndpoint {
                        id: format!("cdp-{}", port),
                        port,
                        name: format!("CDP Browser ({})", port),
                        family: "chromium".to_string(),
                    });
                }
            }
        }

        let discovered = discover_browsers();
        let alias = trimmed.to_ascii_lowercase();
        match alias.as_str() {
            "chrome" | "chromium" => {
                return discovered
                    .into_iter()
                    .find(|b| b.family == "chromium")
                    .ok_or_else(|| "no active Chrome/Chromium CDP browser found".to_string());
            }
            "edge" | "msedge" => {
                return discovered
                    .into_iter()
                    .find(|b| b.family == "edge")
                    .ok_or_else(|| "no active Edge CDP browser found".to_string());
            }
            "brave" => {
                return discovered
                    .into_iter()
                    .find(|b| b.family == "brave")
                    .ok_or_else(|| "no active Brave CDP browser found".to_string());
            }
            "cdp" | "iab" | "dot" => {
                return discovered.into_iter().next().ok_or_else(|| {
                    format!(
                        "no active CDP browser found for alias '{}' (launch Chrome/Edge with --remote-debugging-port=9222)",
                        trimmed
                    )
                });
            }
            _ => {
                if let Some(exact) = discovered
                    .into_iter()
                    .find(|b| b.id.eq_ignore_ascii_case(trimmed) || b.name.to_ascii_lowercase().contains(&alias))
                {
                    return Ok(exact);
                }
                return Err(format!("unknown or inactive browser '{}'", trimmed));
            }
        }
    }

    discover_browsers().into_iter().next().ok_or_else(|| {
        "no active CDP browser found on localhost (launch Chrome/Edge with --remote-debugging-port=9222)".to_string()
    })
}

pub fn browser_documentation_markdown(browser_id: &str, name: &str) -> String {
    format!("Browser `{}` ({}): listTabs, createBrowserTab, getTab(id | {{ url }} | {{ mention }}).", browser_id, name)
}

pub fn get_browser_json(id_or_url: Option<&str>) -> Result<Value, String> {
    let b = resolve_browser_port(id_or_url)?;
    let doc = browser_documentation_markdown(&b.id, &b.name);
    Ok(json!({
        "browserId": b.id,
        "name": b.name,
        "family": b.family,
        "type": "cdp",
        "documentation": doc,
    }))
}

pub fn list_tabs_raw(browser_id: Option<&str>) -> Result<Vec<Value>, String> {
    let endpoints = if browser_id.filter(|s| !s.trim().is_empty()).is_some() {
        vec![resolve_browser_port(browser_id)?]
    } else {
        discover_browsers()
    };
    let mut tabs = Vec::new();
    for ep in endpoints {
        let Ok((code, body)) = http_request_local(ep.port, "GET", "/json/list", 400) else {
            continue;
        };
        if code != 200 {
            continue;
        }
        let Ok(arr) = serde_json::from_str::<Vec<Value>>(&String::from_utf8_lossy(&body)) else {
            continue;
        };
        for item in arr {
            if item.get("type").and_then(|t| t.as_str()) != Some("page") {
                continue;
            }
            let raw_id = item.get("id").and_then(|s| s.as_str()).unwrap_or("");
            if raw_id.is_empty() {
                continue;
            }
            let full_id = format!("{}:{}", ep.port, raw_id);
            tabs.push(json!({
                "id": full_id,
                "providerTabId": raw_id,
                "browserId": ep.id,
                "title": item.get("title").and_then(|s| s.as_str()).unwrap_or(""),
                "url": item.get("url").and_then(|s| s.as_str()).unwrap_or(""),
                "webSocketDebuggerUrl": item.get("webSocketDebuggerUrl").and_then(|s| s.as_str()).unwrap_or(""),
            }));
        }
    }
    Ok(tabs)
}

pub fn select_matching_tab(
    tabs: &[Value],
    tab_ref: &Value,
    _browser_id: Option<&str>,
) -> Result<Value, String> {
    if let Some(id_str) = tab_ref.as_str() {
        return tabs
            .iter()
            .find(|t| {
                t.get("id").and_then(|x| x.as_str()) == Some(id_str)
                    || t.get("providerTabId").and_then(|x| x.as_str()) == Some(id_str)
            })
            .cloned()
            .ok_or_else(|| format!("browser tab '{}' not found", id_str));
    }
    if let Some(url_sub) = tab_ref.get("url").and_then(|x| x.as_str()) {
        let low = url_sub.to_ascii_lowercase();
        let exact: Vec<&Value> = tabs
            .iter()
            .filter(|t| {
                t.get("url")
                    .and_then(|x| x.as_str())
                    .map(|u| u.eq_ignore_ascii_case(url_sub))
                    .unwrap_or(false)
            })
            .collect();
        if exact.len() == 1 {
            return Ok(exact[0].clone());
        }
        let matches: Vec<&Value> = tabs
            .iter()
            .filter(|t| {
                t.get("url")
                    .and_then(|x| x.as_str())
                    .map(|u| u.to_ascii_lowercase().contains(&low))
                    .unwrap_or(false)
            })
            .collect();
        return match matches.len() {
            0 => Err(format!("no open browser tab matches url '{}'", url_sub)),
            1 => Ok(matches[0].clone()),
            n => Err(format!(
                "ambiguous tab url '{}' matched {} tabs; pass exact tab id",
                url_sub, n
            )),
        };
    }
    if let Some(men) = tab_ref.get("mention").and_then(|x| x.as_str()) {
        let low = men.to_ascii_lowercase();
        let matches: Vec<&Value> = tabs
            .iter()
            .filter(|t| {
                let title_m = t
                    .get("title")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_ascii_lowercase().contains(&low))
                    .unwrap_or(false);
                let url_m = t
                    .get("url")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_ascii_lowercase().contains(&low))
                    .unwrap_or(false);
                title_m || url_m
            })
            .collect();
        return match matches.len() {
            0 => Err(format!("no open browser tab matches mention '{}'", men)),
            1 => Ok(matches[0].clone()),
            n => Err(format!(
                "ambiguous tab mention '{}' matched {} tabs; pass exact tab id",
                men, n
            )),
        };
    }
    Err("invalid tab reference (expected string id, { url }, or { mention })".to_string())
}

fn resolve_tab_ws(tab_ref: &Value, browser_id: Option<&str>) -> Result<Value, String> {
    let tabs = list_tabs_raw(browser_id)?;
    select_matching_tab(&tabs, tab_ref, browser_id)
}

const DOM_SNAPSHOT_JS: &str = "(() => { const sels = 'a[href],button,input,textarea,select,[role=button],[role=link],[role=textbox],[role=checkbox],[role=tab],[role=menuitem],[contenteditable=true],h1,h2,h3,label'; const nodes = Array.from(document.querySelectorAll(sels)); const map = {}; const lines = ['Page ' + JSON.stringify(document.title) + ' url=' + location.href]; let idx = 1; for (const el of nodes) { if (idx > 350) break; const r = el.getBoundingClientRect(); if (r.width <= 0 || r.height <= 0) continue; const style = window.getComputedStyle(el); if (style.visibility === 'hidden' || style.display === 'none') continue; const tag = (el.getAttribute('role') || el.tagName.toLowerCase()); const label = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('name') || '').trim().replace(/\\s+/g, ' ').slice(0, 90); const val = ('value' in el && typeof el.value === 'string' && el.value.length > 0) ? el.value.slice(0, 90) : ''; map[idx] = { el, x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2), w: Math.round(r.width), h: Math.round(r.height) }; let line = '  [' + idx + '] ' + tag; if (label) line += ' ' + JSON.stringify(label); if (val && val !== label) line += ' value=' + JSON.stringify(val); line += ' (' + Math.round(r.left) + ',' + Math.round(r.top) + ',' + Math.round(r.width) + 'x' + Math.round(r.height) + ')'; lines.push(line); idx++; } window.__dbwCuaTabEls = map; return lines.join('\\n') + '\\n'; })()";

pub fn create_browser_tab(browser_id: &str, url: Option<&str>) -> Result<Value, String> {
    let ep = resolve_browser_port(Some(browser_id))?;
    let target_url = url.unwrap_or("about:blank");
    let encoded_path = format!("/json/new?{}", target_url);
    let (code, body) = match http_request_local(ep.port, "PUT", &encoded_path, 2500) {
        Ok((200, b)) => (200, b),
        _ => http_request_local(ep.port, "GET", &encoded_path, 2500)?,
    };
    if code != 200 {
        return Err(format!("CDP /json/new failed with HTTP {}", code));
    }
    let item: Value = serde_json::from_str(&String::from_utf8_lossy(&body))
        .map_err(|e| format!("invalid /json/new JSON: {}", e))?;
    let raw_id = item
        .get("id")
        .and_then(|s| s.as_str())
        .ok_or_else(|| "missing tab id in /json/new".to_string())?;
    let full_id = format!("{}:{}", ep.port, raw_id);
    let title = item.get("title").and_then(|s| s.as_str()).unwrap_or("");
    let actual_url = item.get("url").and_then(|s| s.as_str()).unwrap_or(target_url);
    let ws = item
        .get("webSocketDebuggerUrl")
        .and_then(|s| s.as_str())
        .unwrap_or("");
    let state = if is_newtab_url(actual_url) || is_newtab_url(target_url) {
        format!("Page {:?} url={}\n", title, actual_url)
    } else if !ws.is_empty() {
        std::thread::sleep(Duration::from_millis(150));
        let full = tab_ax_state(ws).unwrap_or_default();
        let _ = format_tab_ax_observation(&full_id, &full, true);
        full
    } else {
        String::new()
    };
    Ok(json!({
        "id": full_id,
        "providerTabId": raw_id,
        "browserId": ep.id,
        "title": title,
        "url": actual_url,
        "state": state,
    }))
}

pub fn get_tab_with_state(tab_ref: &Value, browser_id: Option<&str>) -> Result<Value, String> {
    crate::cua_ax::wait_post_action_settle(0);
    let mut tab = resolve_tab_ws(tab_ref, browser_id)?;
    let full_id = tab
        .get("id")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let title = tab
        .get("title")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let url = tab
        .get("url")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let ws = tab
        .get("webSocketDebuggerUrl")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let state = if is_newtab_url(&url) {
        format!("Page {:?} url={}\n", title, url)
    } else if !ws.is_empty() {
        let full = tab_ax_state(&ws).unwrap_or_default();
        let _ = format_tab_ax_observation(&full_id, &full, true);
        full
    } else {
        String::new()
    };
    tab["state"] = Value::String(state);
    Ok(tab)
}

pub fn tab_ax_state(ws_url: &str) -> Result<String, String> {
    let mut cdp = CdpSession::connect(ws_url)?;
    let res = cdp.call(
        "Runtime.evaluate",
        json!({ "expression": DOM_SNAPSHOT_JS, "returnByValue": true }),
    )?;
    Ok(res
        .pointer("/result/value")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

pub fn tab_screenshot(ws_url: &str, out_path: Option<PathBuf>, include_b64: bool) -> Result<Value, String> {
    let mut cdp = CdpSession::connect(ws_url)?;
    let res = cdp.call("Page.captureScreenshot", json!({ "format": "png" }))?;
    let b64 = res
        .get("data")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "CDP Page.captureScreenshot missing data".to_string())?;
    let png = crate::qjs::b64_decode(b64)?;
    let path = out_path.unwrap_or_else(|| {
        let dir = crate::sftp::default_transfer_dir();
        let _ = fs::create_dir_all(&dir);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        dir.join(format!("dropbear-tab-shot-{}.png", ts))
    });
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(&path, &png).map_err(|e| format!("write tab PNG failed: {}", e))?;
    let mut h = Sha256::new();
    h.update(&png);
    let mut out = json!({
        "ok": true,
        "path": path.to_string_lossy(),
        "bytes": png.len(),
        "sha256": hex::encode(h.finalize()),
    });
    if include_b64 {
        out["base64_png"] = Value::String(b64.to_string());
    }
    Ok(out)
}

fn parse_cdp_hold_keys(combo: &str) -> (i32, Vec<String>) {
    let mut modifiers = 0i32;
    let mut keys = Vec::new();
    for raw in combo.split('+').map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let low = raw.to_ascii_lowercase();
        match low.as_str() {
            "alt" | "alt_l" | "alt_r" => {
                modifiers |= 1;
                keys.push("Alt".to_string());
            }
            "ctrl" | "control" | "control_l" | "control_r" => {
                modifiers |= 2;
                keys.push("Control".to_string());
            }
            "meta" | "super" | "super_l" | "win" | "cmd" => {
                modifiers |= 4;
                keys.push("Meta".to_string());
            }
            "shift" | "shift_l" | "shift_r" => {
                modifiers |= 8;
                keys.push("Shift".to_string());
            }
            _ => keys.push(raw.to_string()),
        }
    }
    (modifiers, keys)
}

pub fn execute_tab_op(req: &Value) -> Result<Value, String> {
    let tab_id_val = req
        .get("tabId")
        .ok_or_else(|| "missing tabId".to_string())?;
    let browser_id = req.get("browserId").and_then(|s| s.as_str());
    let tab = resolve_tab_ws(tab_id_val, browser_id)?;
    let full_tab_id = tab
        .get("id")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let tab_url = tab
        .get("url")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let tab_title = tab
        .get("title")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let ws = tab
        .get("webSocketDebuggerUrl")
        .and_then(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "tab has no active webSocketDebuggerUrl".to_string())?;
    let op = req.get("op").and_then(|s| s.as_str()).unwrap_or("");

    match op {
        "ax" => {
            crate::cua_ax::wait_post_action_settle(0);
            let disable_diff = req
                .get("disableDiffing")
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            let curr = if is_newtab_url(&tab_url) {
                format!("Page {:?} url={}\n", tab_title, tab_url)
            } else {
                tab_ax_state(ws)?
            };
            let state = format_tab_ax_observation(&full_tab_id, &curr, disable_diff);
            Ok(json!({ "ok": true, "state": state }))
        }
        "screenshot" => {
            crate::cua_ax::wait_post_action_settle(0);
            let out = req.get("out").and_then(|s| s.as_str()).map(PathBuf::from);
            let b64 = req.get("base64").and_then(|b| b.as_bool()).unwrap_or(true);
            let shot = tab_screenshot(ws, out, b64)?;
            mark_tab_screenshot_only(&full_tab_id);
            Ok(shot)
        }
        "ax_and_screenshot" => {
            crate::cua_ax::wait_post_action_settle(0);
            let disable_diff = req
                .get("disableDiffing")
                .and_then(|b| b.as_bool())
                .unwrap_or(false);
            let curr = if is_newtab_url(&tab_url) {
                format!("Page {:?} url={}\n", tab_title, tab_url)
            } else {
                tab_ax_state(ws)?
            };
            let st = format_tab_ax_observation(&full_tab_id, &curr, disable_diff);
            let mut shot = tab_screenshot(ws, None, true)?;
            shot["state"] = Value::String(st);
            Ok(shot)
        }
        "goto" => {
            let url = req.get("url").and_then(|s| s.as_str()).ok_or("missing url")?;
            let mut cdp = CdpSession::connect(ws)?;
            cdp.call("Page.navigate", json!({ "url": url }))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "back" => {
            let mut cdp = CdpSession::connect(ws)?;
            cdp.call("Runtime.evaluate", json!({ "expression": "history.back()" }))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "forward" => {
            let mut cdp = CdpSession::connect(ws)?;
            cdp.call("Runtime.evaluate", json!({ "expression": "history.forward()" }))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "reload" => {
            let mut cdp = CdpSession::connect(ws)?;
            cdp.call("Page.reload", json!({}))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "close" => {
            if let Some((p_str, raw_id)) = full_tab_id.split_once(':') {
                if let Ok(port) = p_str.parse::<u16>() {
                    let _ = http_request_local(port, "GET", &format!("/json/close/{}", raw_id), 1500);
                }
            }
            Ok(json!({ "ok": true }))
        }
        "click" => {
            let duration_ms = match req.get("durationMs") {
                Some(v) => {
                    let n = v
                        .as_i64()
                        .ok_or_else(|| "durationMs must be an integer".to_string())?;
                    if !(0..=30_000).contains(&n) {
                        return Err("tab.click durationMs must be between 0 and 30000".to_string());
                    }
                    n as u64
                }
                None => 0,
            };
            let (modifiers, hold_keys) = req
                .get("key")
                .and_then(|v| v.as_str())
                .map(parse_cdp_hold_keys)
                .unwrap_or((0, Vec::new()));

            let mut cdp = CdpSession::connect(ws)?;
            let (x, y) = if let Some(idx) = req.get("elementIndex").and_then(|v| v.as_u64()) {
                let js = format!(
                    "(() => {{ const m = window.__dbwCuaTabEls && window.__dbwCuaTabEls[{}]; if (!m) return null; m.el.scrollIntoView({{block:'center'}}); const r = m.el.getBoundingClientRect(); return [Math.round(r.left + r.width/2), Math.round(r.top + r.height/2)]; }})()",
                    idx
                );
                let r = cdp.call("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))?;
                let arr = r
                    .pointer("/result/value")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| format!("tab element [{}] not found (call getAXState first)", idx))?;
                (arr[0].as_f64().unwrap_or(0.0), arr[1].as_f64().unwrap_or(0.0))
            } else {
                (
                    req.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
                    req.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
                )
            };
            let btn = req.get("button").and_then(|s| s.as_str()).unwrap_or("left");
            let count = req.get("clickCount").and_then(|v| v.as_u64()).unwrap_or(1).max(1);

            for k in &hold_keys {
                cdp.call(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyDown", "key": k, "modifiers": modifiers }),
                )?;
            }
            cdp.call(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y, "modifiers": modifiers }),
            )?;
            for c_idx in 1..=count {
                cdp.call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mousePressed", "x": x, "y": y, "button": btn, "clickCount": c_idx, "modifiers": modifiers }),
                )?;
                if duration_ms > 0 && c_idx == count {
                    std::thread::sleep(Duration::from_millis(duration_ms));
                }
                cdp.call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseReleased", "x": x, "y": y, "button": btn, "clickCount": c_idx, "modifiers": modifiers }),
                )?;
            }
            for k in hold_keys.iter().rev() {
                cdp.call("Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": k }))?;
            }
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true, "x": x, "y": y }))
        }
        "type" | "paste" => {
            let fmt = req.get("format").and_then(|s| s.as_str()).unwrap_or("text");
            if op == "paste" && !matches!(fmt, "text" | "md" | "html") {
                return Err(format!("unsupported tab.paste format '{}' (expected 'text', 'md', or 'html')", fmt));
            }
            let mut cdp = CdpSession::connect(ws)?;
            if let Some(idx) = req.get("elementIndex").and_then(|v| v.as_u64()) {
                let js = format!(
                    "(() => {{ const m = window.__dbwCuaTabEls && window.__dbwCuaTabEls[{}]; if (m && m.el.focus) m.el.focus(); }})()",
                    idx
                );
                let _ = cdp.call("Runtime.evaluate", json!({ "expression": js }))?;
            }
            let text = req.get("text").and_then(|s| s.as_str()).unwrap_or("");
            if op == "paste" && fmt == "html" {
                let idx_num = req.get("elementIndex").and_then(|v| v.as_u64()).unwrap_or(0);
                let js = format!(
                    "(() => {{ const html = {}; const m = ({} > 0 && window.__dbwCuaTabEls) ? window.__dbwCuaTabEls[{}] : null; const el = (m && m.el) ? m.el : document.activeElement; if (el && el.isContentEditable) {{ el.focus(); const before = el.innerHTML; if (!document.execCommand('insertHTML', false, html) || el.innerHTML === before) {{ el.insertAdjacentHTML('beforeend', html); el.dispatchEvent(new Event('input', {{bubbles:true}})); }} return true; }} return false; }})()",
                    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()),
                    idx_num,
                    idx_num
                );
                let r = cdp.call("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))?;
                if r.pointer("/result/value").and_then(|b| b.as_bool()) != Some(true) {
                    cdp.call("Input.insertText", json!({ "text": text }))?;
                }
            } else {
                cdp.call("Input.insertText", json!({ "text": text }))?;
            }
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "setValue" => {
            let idx = req.get("elementIndex").and_then(|v| v.as_u64()).ok_or("missing elementIndex")?;
            let val = req.get("value").and_then(|s| s.as_str()).unwrap_or("");
            let mut cdp = CdpSession::connect(ws)?;
            let js = format!(
                "(() => {{ const m = window.__dbwCuaTabEls && window.__dbwCuaTabEls[{}]; if (!m) throw new Error('missing el'); m.el.focus(); m.el.value = {}; m.el.dispatchEvent(new Event('input', {{bubbles:true}})); m.el.dispatchEvent(new Event('change', {{bubbles:true}})); return true; }})()",
                idx,
                serde_json::to_string(val).unwrap_or_else(|_| String::from("\"\""))
            );
            cdp.call("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "selectText" => {
            let idx = req.get("elementIndex").and_then(|v| v.as_u64()).ok_or("missing elementIndex")?;
            let text = req.get("text").and_then(|s| s.as_str()).unwrap_or("");
            let pfx = req.get("prefix").and_then(|s| s.as_str()).unwrap_or("");
            let sfx = req.get("suffix").and_then(|s| s.as_str()).unwrap_or("");
            let sel_type = req.get("selectionType").and_then(|s| s.as_str()).unwrap_or("text");
            let mut cdp = CdpSession::connect(ws)?;
            let js = format!(
                "(() => {{ const m = window.__dbwCuaTabEls && window.__dbwCuaTabEls[{idx}]; if (!m) throw new Error('missing element'); m.el.focus(); const needle = {needle}; const pfx = {pfx}; const sfx = {sfx}; const mode = {mode}; const full = pfx + needle + sfx; if (typeof m.el.setSelectionRange === 'function' && typeof m.el.value === 'string') {{ const pos = m.el.value.indexOf(full); if (pos < 0) throw new Error('text not found'); const start = pos + pfx.length; const end = start + needle.length; const s = mode === 'cursor_after' ? end : start; const e = mode === 'cursor_before' ? start : end; m.el.setSelectionRange(s, e); return true; }} const walker = document.createTreeWalker(m.el, NodeFilter.SHOW_TEXT); let node; while ((node = walker.nextNode())) {{ const v = node.nodeValue || ''; const pos = v.indexOf(full); if (pos >= 0) {{ const start = pos + pfx.length; const end = start + needle.length; const range = document.createRange(); range.setStart(node, mode === 'cursor_after' ? end : start); range.setEnd(node, mode === 'cursor_before' ? start : end); const sel = window.getSelection(); sel.removeAllRanges(); sel.addRange(range); return true; }} }} throw new Error('text not found in DOM element'); }})()",
                idx = idx,
                needle = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()),
                pfx = serde_json::to_string(pfx).unwrap_or_else(|_| "\"\"".to_string()),
                sfx = serde_json::to_string(sfx).unwrap_or_else(|_| "\"\"".to_string()),
                mode = serde_json::to_string(sel_type).unwrap_or_else(|_| "\"text\"".to_string()),
            );
            let r = cdp.call("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))?;
            if r.get("exceptionDetails").is_some() {
                return Err(format!("tab.selectText failed: {}", r["exceptionDetails"]));
            }
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "secondaryAction" => {
            let idx = req.get("elementIndex").and_then(|v| v.as_u64()).ok_or("missing elementIndex")?;
            let act = req.get("action").and_then(|s| s.as_str()).unwrap_or("click");
            let mut cdp = CdpSession::connect(ws)?;
            let js = format!(
                "(() => {{ const m = window.__dbwCuaTabEls && window.__dbwCuaTabEls[{}]; if (!m) throw new Error('missing el'); if ({} === 'focus') m.el.focus(); else m.el.click(); return true; }})()",
                idx,
                serde_json::to_string(act).unwrap_or_else(|_| String::from("'click'")),
            );
            cdp.call("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "pressKey" => {
            let mut cdp = CdpSession::connect(ws)?;
            if let Some(idx) = req.get("elementIndex").and_then(|v| v.as_u64()) {
                let js = format!(
                    "(() => {{ const m = window.__dbwCuaTabEls && window.__dbwCuaTabEls[{}]; if (m && m.el.focus) m.el.focus(); }})()",
                    idx
                );
                let _ = cdp.call("Runtime.evaluate", json!({ "expression": js }))?;
            }
            let key = req.get("key").and_then(|s| s.as_str()).unwrap_or("Enter");
            let (mods, keys) = parse_cdp_hold_keys(key);
            for k in &keys {
                cdp.call("Input.dispatchKeyEvent", json!({ "type": "keyDown", "key": k, "modifiers": mods }))?;
            }
            for k in keys.iter().rev() {
                cdp.call("Input.dispatchKeyEvent", json!({ "type": "keyUp", "key": k }))?;
            }
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "scroll" => {
            let pages = req.get("pages").and_then(|v| v.as_f64()).unwrap_or(1.0);
            if pages <= 0.0 {
                return Err("tab.scroll pages must be > 0".to_string());
            }
            let mut cdp = CdpSession::connect(ws)?;
            let (x, y) = if let Some(idx) = req.get("elementIndex").and_then(|v| v.as_u64()) {
                let js = format!(
                    "(() => {{ const m = window.__dbwCuaTabEls && window.__dbwCuaTabEls[{}]; if (!m) return null; const r = m.el.getBoundingClientRect(); return [Math.round(r.left + r.width/2), Math.round(r.top + r.height/2)]; }})()",
                    idx
                );
                let r = cdp.call("Runtime.evaluate", json!({ "expression": js, "returnByValue": true }))?;
                let arr = r
                    .pointer("/result/value")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| format!("tab element [{}] not found", idx))?;
                (arr[0].as_f64().unwrap_or(200.0), arr[1].as_f64().unwrap_or(200.0))
            } else {
                (
                    req.get("x").and_then(|v| v.as_f64()).unwrap_or(200.0),
                    req.get("y").and_then(|v| v.as_f64()).unwrap_or(200.0),
                )
            };
            let dir = req.get("direction").and_then(|s| s.as_str()).unwrap_or("down");
            let (dx, dy) = match dir {
                "up" | "u" => (0.0, -400.0 * pages),
                "down" | "d" => (0.0, 400.0 * pages),
                "left" | "l" => (-400.0 * pages, 0.0),
                "right" | "r" => (400.0 * pages, 0.0),
                other => return Err(format!("invalid scroll direction '{}'", other)),
            };
            cdp.call("Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy }))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        "drag" => {
            let mut cdp = CdpSession::connect(ws)?;
            let fx = req.get("fromX").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let fy = req.get("fromY").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let tx = req.get("toX").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let ty = req.get("toY").and_then(|v| v.as_f64()).unwrap_or(0.0);
            cdp.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": fx, "y": fy }))?;
            cdp.call("Input.dispatchMouseEvent", json!({ "type": "mousePressed", "x": fx, "y": fy, "button": "left", "clickCount": 1 }))?;
            cdp.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": tx, "y": ty, "buttons": 1 }))?;
            cdp.call("Input.dispatchMouseEvent", json!({ "type": "mouseReleased", "x": tx, "y": ty, "button": "left", "clickCount": 1 }))?;
            crate::cua_ax::record_mutation(0);
            Ok(json!({ "ok": true }))
        }
        other => Err(format!("unsupported tab operation '{}'", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ws_frame_encoding_and_http_chunked_parsing() {
        let f = encode_ws_client_frame(0x1, b"hello", [1, 2, 3, 4]);
        assert_eq!(f[0], 0x81);
        assert_eq!(f[1], 0x80 | 5);
        assert_eq!(&f[2..6], &[1, 2, 3, 4]);
        let mut unmasked = f[6..].to_vec();
        for (i, b) in unmasked.iter_mut().enumerate() {
            *b ^= [1, 2, 3, 4][i & 3];
        }
        assert_eq!(&unmasked, b"hello");

        let raw_http = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n";
        let (code, body) = parse_http_response(raw_http).unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, b"{\"a\":1}");
    }

    #[test]
    #[test]
    fn test_http_request_local_handles_keepalive_server_without_eof() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf);
            let body = br#"[{"id":"T1","type":"page","url":"http://127.0.0.1/cua-e2e"}]"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            sock.write_all(resp.as_bytes()).unwrap();
            sock.write_all(body).unwrap();
            sock.flush().unwrap();
            std::thread::sleep(Duration::from_secs(5));
        });
        let t0 = std::time::Instant::now();
        let (code, body) = http_request_local(port, "GET", "/json/list", 200).unwrap();
        assert_eq!(code, 200);
        assert!(t0.elapsed() < Duration::from_millis(800));
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed[0]["id"], "T1");
        drop(handle);
    }

    fn test_strict_get_tab_selection_and_newtab_guard() {
        let tabs = vec![
            json!({ "id": "9222:t1", "providerTabId": "t1", "title": "Docs One", "url": "https://example.com/docs/a" }),
            json!({ "id": "9222:t2", "providerTabId": "t2", "title": "Docs Two", "url": "https://example.com/docs/b" }),
        ];
        assert_eq!(select_matching_tab(&tabs, &json!({ "url": "docs/a" }), None).unwrap()["id"], "9222:t1");
        assert!(select_matching_tab(&tabs, &json!({ "url": "example.com/docs" }), Some("cdp")).is_err());
        let got = select_matching_tab(&tabs, &json!({ "url": "docs/b" }), Some("cdp")).unwrap();
        assert_eq!(got["id"], "9222:t2");

        assert!(is_newtab_url("chrome://newtab"));
        assert!(is_newtab_url("chrome://newtab/"));
        assert!(is_newtab_url("edge://newtab/"));
        assert!(!is_newtab_url("https://example.com"));
    }

    #[test]
    fn test_tab_ax_diff_and_post_screenshot_reset() {
        reset_tab_obs_cache();
        let tid = "9222:test-diff";
        let s1 = "Page \"A\" url=https://a\n  [1] button \"Save\" (1,2,30x20)\n  [2] input \"Name\" value=\"v1\" (1,30,80x20)\n";
        let s2 = "Page \"A\" url=https://a\n  [1] button \"Save\" (1,2,30x20)\n  [2] input \"Name\" value=\"v2\" (1,30,80x20)\n";

        let o1 = format_tab_ax_observation(tid, s1, false);
        assert_eq!(o1, s1);
        let o2 = format_tab_ax_observation(tid, s2, false);
        assert!(o2.contains("(AX state diff"), "expected diff, got: {}", o2);

        mark_tab_screenshot_only(tid);
        let o3 = format_tab_ax_observation(tid, s2, false);
        assert_eq!(o3, s2);
    }
}
