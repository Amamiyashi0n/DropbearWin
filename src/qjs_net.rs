//! Built-in TCP/UDP socket (`net`) and HTTP/HTTPS (`http`) host primitives for `qjs`.
//!
//! - `net`: zero-dependency Rust `std::net::{TcpStream, UdpSocket, ToSocketAddrs}`
//! - `http`: native Windows `WinHTTP` (`winhttp.dll`, supports HTTPS TLS 1.2/1.3 & system proxy)
//!   with a pure `std::net` HTTP/1.1 fallback on non-Windows for Linux unit testing.

use crate::qjs::{b64_decode, b64_encode};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

const MAX_NET_BYTES: usize = 16 * 1024 * 1024;

pub fn dns_resolve(host: &str) -> Result<Vec<String>, String> {
    let addrs = (host, 0u16)
        .to_socket_addrs()
        .map_err(|e| format!("dns resolve '{}' failed: {}", host, e))?;
    let mut out = Vec::new();
    for a in addrs {
        let ip = a.ip().to_string();
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    Ok(out)
}

fn connect_tcp_with_timeout(host: &str, port: u16, timeout_ms: u64) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve '{}:{}' failed: {}", host, port, e))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no addresses resolved for '{}:{}'", host, port));
    }
    let timeout = Duration::from_millis(timeout_ms.max(50));
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last_err = Some(e),
        }
    }
    Err(format!(
        "tcp connect '{}:{}' failed: {}",
        host,
        port,
        last_err.map(|e| e.to_string()).unwrap_or_else(|| "unknown error".to_string())
    ))
}

pub fn tcp_ping(host: &str, port: u16, timeout_ms: u64) -> bool {
    connect_tcp_with_timeout(host, port, timeout_ms).is_ok()
}

pub fn tcp_request(
    host: &str,
    port: u16,
    payload_b64: &str,
    timeout_ms: u64,
    max_bytes: usize,
    shutdown_write: bool,
) -> Result<String, String> {
    let payload = b64_decode(payload_b64)?;
    let mut stream = connect_tcp_with_timeout(host, port, timeout_ms)?;
    let timeout = Duration::from_millis(timeout_ms.max(50));
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    if !payload.is_empty() {
        stream
            .write_all(&payload)
            .map_err(|e| format!("tcp write failed: {}", e))?;
        let _ = stream.flush();
    }
    if shutdown_write {
        let _ = stream.shutdown(Shutdown::Write);
    }

    let limit = max_bytes.clamp(1, MAX_NET_BYTES);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    while out.len() < limit {
        let to_read = (limit - out.len()).min(buf.len());
        match stream.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if !out.is_empty() || !shutdown_write {
                    break;
                }
                return Err(format!("tcp read timed out: {}", e));
            }
            Err(e) => return Err(format!("tcp read failed: {}", e)),
        }
    }
    Ok(b64_encode(&out))
}

pub fn udp_send(
    host: &str,
    port: u16,
    payload_b64: &str,
    timeout_ms: u64,
    wait_reply: bool,
) -> Result<String, String> {
    let payload = b64_decode(payload_b64)?;
    let target = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve '{}:{}' failed: {}", host, port, e))?
        .next()
        .ok_or_else(|| format!("no address for '{}:{}'", host, port))?;

    let bind_addr = if target.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let sock = UdpSocket::bind(bind_addr).map_err(|e| format!("udp bind failed: {}", e))?;
    let timeout = Duration::from_millis(timeout_ms.max(50));
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));

    sock.send_to(&payload, target)
        .map_err(|e| format!("udp send failed: {}", e))?;

    if !wait_reply {
        return Ok(json!({ "sent": payload.len(), "b64": "", "from": "" }).to_string());
    }

    let mut buf = vec![0u8; 65535];
    let (n, from) = sock
        .recv_from(&mut buf)
        .map_err(|e| format!("udp recv failed: {}", e))?;
    buf.truncate(n);
    Ok(json!({
        "sent": payload.len(),
        "b64": b64_encode(&buf),
        "from": from.to_string(),
    })
    .to_string())
}

// ============================================================================
// HTTP / HTTPS Client
// ============================================================================

#[derive(Debug)]
struct ParsedUrl {
    scheme: String,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_http_url(raw: &str) -> Result<ParsedUrl, String> {
    let s = raw.trim();
    let (scheme, rest) = if let Some(r) = s.strip_prefix("https://") {
        ("https".to_string(), r)
    } else if let Some(r) = s.strip_prefix("http://") {
        ("http".to_string(), r)
    } else if let Some(idx) = s.find("://") {
        return Err(format!("unsupported URL scheme '{}'", &s[..idx]));
    } else {
        return Err(format!("invalid URL (missing http:// or https://): '{}'", s));
    };

    let default_port = if scheme == "https" { 443 } else { 80 };
    let (authority, path_and_query) = match rest.find(|c| c == '/' || c == '?') {
        Some(idx) => {
            let tail = &rest[idx..];
            let pq = if tail.starts_with('?') {
                format!("/{}", tail)
            } else {
                tail.to_string()
            };
            (&rest[..idx], pq)
        }
        None => (rest, "/".to_string()),
    };

    if authority.is_empty() {
        return Err("URL missing host".to_string());
    }

    // Handle IPv6 literal [::1]:8080 or standard host:port
    let (host, port) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| "invalid IPv6 host in URL".to_string())?;
        let h = authority[1..close].to_string();
        let after = &authority[close + 1..];
        let p = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port '{}'", p_str))?
        } else {
            default_port
        };
        (h, p)
    } else if let Some(colon) = authority.rfind(':') {
        let h = authority[..colon].to_string();
        let p_str = &authority[colon + 1..];
        let p = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{}'", p_str))?;
        (h, p)
    } else {
        (authority.to_string(), default_port)
    };

    Ok(ParsedUrl {
        scheme,
        host,
        port,
        path_and_query,
    })
}

pub fn http_request_json(req_json: &str) -> Result<String, String> {
    let val: Value =
        serde_json::from_str(req_json).map_err(|e| format!("http invalid request json: {}", e))?;
    let url = val
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "http: missing url".to_string())?;
    let method = val
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let timeout_ms = val
        .get("timeoutMs")
        .and_then(|v| v.as_u64())
        .unwrap_or(15_000);
    let insecure = val
        .get("insecure")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let follow_redirects = val
        .get("followRedirects")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let max_bytes = val
        .get("maxBytes")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, MAX_NET_BYTES))
        .unwrap_or(MAX_NET_BYTES);

    let mut headers: Vec<(String, String)> = Vec::new();
    if let Some(obj) = val.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(vs) = v.as_str() {
                headers.push((k.clone(), vs.to_string()));
            } else {
                headers.push((k.clone(), v.to_string()));
            }
        }
    }

    let body: Vec<u8> = if let Some(b64) = val.get("bodyB64").and_then(|v| v.as_str()) {
        if b64.is_empty() {
            Vec::new()
        } else {
            b64_decode(b64)?
        }
    } else {
        Vec::new()
    };

    let resp = http_request_impl(
        url,
        &method,
        &headers,
        &body,
        timeout_ms,
        insecure,
        follow_redirects,
        max_bytes,
    )?;

    Ok(json!({
        "status": resp.status,
        "statusText": resp.status_text,
        "url": resp.url,
        "headerPairs": resp.header_pairs,
        "ok": (200..300).contains(&resp.status),
        "headers": resp.headers,
        "bodyB64": b64_encode(&resp.body),
    })
    .to_string())
}

type ResponseHeaders = (u16, String, Vec<(String, String)>);

fn parse_response_headers(raw: &str) -> Result<ResponseHeaders, String> {
    let mut lines = raw.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut fields = status_line.splitn(3, ' ');
    fields.next();
    let status = fields.next().and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("http: invalid status line '{status_line}'"))?;
    let status_text = fields.next().unwrap_or("").to_owned();
    let headers = lines.filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned())).collect();
    Ok((status, status_text, headers))
}

struct HttpResp {
    status: u16,
    status_text: String,
    url: String,
    header_pairs: Vec<(String, String)>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn http_request_impl(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout_ms: u64,
    insecure: bool,
    follow_redirects: bool,
    max_bytes: usize,
) -> Result<HttpResp, String> {
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID,
        SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE, SECURITY_FLAG_IGNORE_UNKNOWN_CA,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
        WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_OPTION_URL, WINHTTP_QUERY_RAW_HEADERS_CRLF,
    };

    let parsed = parse_http_url(url)?;
    let is_https = parsed.scheme == "https";
    let ua_w = to_wide(&format!("DropbearWin-qjs/{}", crate::agent::SERVER_VERSION));

    unsafe {
        let mut h_session = WinHttpOpen(
            ua_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        );
        if h_session.is_null() {
            h_session = WinHttpOpen(
                ua_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            );
        }
        if h_session.is_null() {
            return Err(format!(
                "WinHttpOpen failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        let t_ms = timeout_ms.min(i32::MAX as u64) as i32;
        let _ = WinHttpSetTimeouts(h_session, t_ms, t_ms, t_ms, t_ms);

        let host_w = to_wide(&parsed.host);
        let h_connect = WinHttpConnect(h_session, host_w.as_ptr(), parsed.port, 0);
        if h_connect.is_null() {
            let err = std::io::Error::last_os_error();
            WinHttpCloseHandle(h_session);
            return Err(format!("WinHttpConnect failed: {}", err));
        }

        let verb_w = to_wide(method);
        let path_w = to_wide(&parsed.path_and_query);
        let flags = if is_https { WINHTTP_FLAG_SECURE } else { 0 };
        let h_request = WinHttpOpenRequest(
            h_connect,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        );
        if h_request.is_null() {
            let err = std::io::Error::last_os_error();
            WinHttpCloseHandle(h_connect);
            WinHttpCloseHandle(h_session);
            return Err(format!("WinHttpOpenRequest failed: {}", err));
        }

        let result = (|| -> Result<HttpResp, String> {
            if !follow_redirects {
                let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
                let _ = WinHttpSetOption(
                    h_request,
                    WINHTTP_OPTION_REDIRECT_POLICY,
                    &policy as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }

            if is_https && insecure {
                let sec_flags: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                    | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE
                    | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                    | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID;
                let _ = WinHttpSetOption(
                    h_request,
                    WINHTTP_OPTION_SECURITY_FLAGS,
                    &sec_flags as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }

            if !headers.is_empty() {
                let mut hdr_text = String::new();
                for (k, v) in headers {
                    hdr_text.push_str(k);
                    hdr_text.push_str(": ");
                    hdr_text.push_str(v);
                    hdr_text.push_str("\r\n");
                }
                let hdr_w = to_wide(&hdr_text);
                let _ = WinHttpAddRequestHeaders(
                    h_request,
                    hdr_w.as_ptr(),
                    u32::MAX,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                );
            }

            let (opt_ptr, opt_len) = if body.is_empty() {
                (std::ptr::null(), 0u32)
            } else {
                (body.as_ptr() as *const core::ffi::c_void, body.len() as u32)
            };

            if WinHttpSendRequest(
                h_request,
                std::ptr::null(),
                0,
                opt_ptr,
                opt_len,
                opt_len,
                0,
            ) == 0
            {
                return Err(format!(
                    "WinHttpSendRequest failed: {}",
                    std::io::Error::last_os_error()
                ));
            }

            if WinHttpReceiveResponse(h_request, std::ptr::null_mut()) == 0 {
                return Err(format!(
                    "WinHttpReceiveResponse failed: {}",
                    std::io::Error::last_os_error()
                ));
            }

            // WinHTTP first reports the required UTF-16 buffer sizes.
            let mut raw_len = 0;
            WinHttpQueryHeaders(h_request, WINHTTP_QUERY_RAW_HEADERS_CRLF, std::ptr::null(),
                std::ptr::null_mut(), &mut raw_len, std::ptr::null_mut());
            let mut wbuf = vec![0u16; (raw_len as usize).div_ceil(2)];
            if WinHttpQueryHeaders(h_request, WINHTTP_QUERY_RAW_HEADERS_CRLF, std::ptr::null(),
                wbuf.as_mut_ptr().cast(), &mut raw_len, std::ptr::null_mut()) == 0
            {
                return Err(format!("WinHttpQueryHeaders: {}", std::io::Error::last_os_error()));
            }
            let raw = String::from_utf16_lossy(&wbuf);
            let (status, status_text, header_pairs) = parse_response_headers(raw.trim_end_matches('\0'))?;
            let resp_headers = header_pairs.iter().cloned().collect();

            let mut url_len = 0;
            WinHttpQueryOption(h_request, WINHTTP_OPTION_URL, std::ptr::null_mut(), &mut url_len);
            let mut address = vec![0u16; (url_len as usize).div_ceil(2)];
            if WinHttpQueryOption(h_request, WINHTTP_OPTION_URL, address.as_mut_ptr().cast(), &mut url_len) == 0 {
                return Err(format!("WinHttpQueryOption(URL): {}", std::io::Error::last_os_error()));
            }
            let final_url = String::from_utf16_lossy(&address).trim_end_matches('\0').to_owned();

            // Read response body
            let mut resp_body = Vec::new();
            loop {
                let mut avail: u32 = 0;
                if WinHttpQueryDataAvailable(h_request, &mut avail) == 0 {
                    return Err(format!(
                        "WinHttpQueryDataAvailable failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                if avail == 0 {
                    break;
                }
                if resp_body.len() >= max_bytes {
                    break;
                }
                let to_read = (avail as usize).min(max_bytes - resp_body.len()).min(65536);
                let mut chunk = vec![0u8; to_read];
                let mut read_n: u32 = 0;
                if WinHttpReadData(
                    h_request,
                    chunk.as_mut_ptr() as *mut core::ffi::c_void,
                    to_read as u32,
                    &mut read_n,
                ) == 0
                {
                    return Err(format!(
                        "WinHttpReadData failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                if read_n == 0 {
                    break;
                }
                resp_body.extend_from_slice(&chunk[..read_n as usize]);
            }

            Ok(HttpResp {
                status,
                status_text,
                url: final_url,
                header_pairs,
                headers: resp_headers,
                body: resp_body,
            })
        })();

        WinHttpCloseHandle(h_request);
        WinHttpCloseHandle(h_connect);
        WinHttpCloseHandle(h_session);
        result
    }
}

#[cfg(not(windows))]
fn http_request_impl(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout_ms: u64,
    _insecure: bool,
    follow_redirects: bool,
    max_bytes: usize,
) -> Result<HttpResp, String> {
    let mut current_url = url.to_string();
    let mut current_method = method.to_string();
    let mut current_body = body.to_vec();

    for _hop in 0..6 {
        let parsed = parse_http_url(&current_url)?;
        if parsed.scheme == "https" {
            return Err("https requires Windows WinHTTP backend".to_string());
        }
        let mut stream = connect_tcp_with_timeout(&parsed.host, parsed.port, timeout_ms)?;
        let timeout = Duration::from_millis(timeout_ms.max(50));
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let host_hdr = if parsed.port == 80 {
            parsed.host.clone()
        } else {
            format!("{}:{}", parsed.host, parsed.port)
        };
        let mut req = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            current_method, parsed.path_and_query, host_hdr
        );
        let mut has_ua = false;
        let mut has_cl = false;
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("user-agent") {
                has_ua = true;
            }
            if k.eq_ignore_ascii_case("content-length") {
                has_cl = true;
            }
            req.push_str(k);
            req.push_str(": ");
            req.push_str(v);
            req.push_str("\r\n");
        }
        if !has_ua {
            req.push_str(&format!(
                "User-Agent: DropbearWin-qjs/{}\r\n",
                crate::agent::SERVER_VERSION
            ));
        }
        if !has_cl && !current_body.is_empty() {
            req.push_str(&format!("Content-Length: {}\r\n", current_body.len()));
        }
        req.push_str("\r\n");

        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("http write headers failed: {}", e))?;
        if !current_body.is_empty() {
            stream
                .write_all(&current_body)
                .map_err(|e| format!("http write body failed: {}", e))?;
        }
        let _ = stream.flush();

        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        while raw.len() < max_bytes + 65536 {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) => return Err(format!("http read failed: {}", e)),
            }
        }

        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| "http: malformed response (no header separator)".to_string())?;
        let hdr_str = String::from_utf8_lossy(&raw[..sep]);
        let (status, status_text, header_pairs) = parse_response_headers(&hdr_str)?;
        let resp_headers: HashMap<_, _> = header_pairs.iter().cloned().collect();

        let mut resp_body = raw[sep + 4..].to_vec();
        if resp_headers
            .get("transfer-encoding")
            .map(|v| v.to_ascii_lowercase().contains("chunked"))
            .unwrap_or(false)
        {
            resp_body = decode_chunked(&resp_body);
        }
        if resp_body.len() > max_bytes {
            resp_body.truncate(max_bytes);
        }

        if follow_redirects && matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp_headers.get("location") {
                current_url = if loc.starts_with("http://") || loc.starts_with("https://") {
                    loc.clone()
                } else if loc.starts_with('/') {
                    format!("{}://{}{}", parsed.scheme, host_hdr, loc)
                } else {
                    format!("{}://{}/{}", parsed.scheme, host_hdr, loc)
                };
                if status == 303 {
                    current_method = "GET".to_string();
                    current_body.clear();
                }
                continue;
            }
        }

        return Ok(HttpResp {
            status,
            status_text,
            url: current_url,
            header_pairs,
            headers: resp_headers,
            body: resp_body,
        });
    }
    Err("http: too many redirects".to_string())
}

#[cfg(not(windows))]
fn decode_chunked(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let Some(rel) = data[i..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let sz_str = String::from_utf8_lossy(&data[i..i + rel]);
        let sz_hex = sz_str.split(';').next().unwrap_or("").trim();
        let Ok(sz) = usize::from_str_radix(sz_hex, 16) else {
            break;
        };
        i += rel + 2;
        if sz == 0 || i + sz > data.len() {
            break;
        }
        out.extend_from_slice(&data[i..i + sz]);
        i += sz;
        if i + 2 <= data.len() && &data[i..i + 2] == b"\r\n" {
            i += 2;
        }
    }
    out
}
