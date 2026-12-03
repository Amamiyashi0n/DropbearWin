use rquickjs::{CatchResultExt, Context, Function, Runtime, Value};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_MEMORY_BYTES: usize = 64 * 1024 * 1024;
const MAX_STACK_BYTES: usize = 2 * 1024 * 1024;

pub struct QjsOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: u32,
}

#[derive(Clone, Default)]
pub struct QjsStreamHooks {
    pub on_stdout: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
    pub on_stderr: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QjsSource {
    Eval { code: String, print_result: bool },
    File(String),
    Stdin,
}

#[derive(Debug, PartialEq, Eq)]
pub struct QjsParsedArgs {
    pub source: QjsSource,
    pub script_args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub read_stdin: bool,
    pub merge_stderr: bool,
    pub show_help: bool,
    pub show_version: bool,
}

pub fn is_qjs_program(prog: &str) -> bool {
    let trimmed = prog.trim().trim_matches('"').trim_matches('\'');
    let base = trimmed
        .rsplit(|c| c == '/' || c == '\\')
        .next()
        .unwrap_or(trimmed);
    base.eq_ignore_ascii_case("qjs") || base.eq_ignore_ascii_case("qjs.exe")
}

pub fn is_qjs_command(trimmed: &str) -> bool {
    let s = trimmed.trim_start();
    if s.is_empty() {
        return false;
    }
    let first = s
        .split(|c: char| c.is_ascii_whitespace())
        .next()
        .unwrap_or("");
    is_qjs_program(first)
}

pub fn parse_qjs_args(args: &[String]) -> Result<QjsParsedArgs, String> {
    let mut i = 0usize;
    let mut read_stdin = false;
    let mut cwd: Option<PathBuf> = None;
    let mut source: Option<QjsSource> = None;
    let mut script_args: Vec<String> = Vec::new();

    while i < args.len() {
        let a = args[i].as_str();
        if source.is_some() {
            script_args.push(args[i].clone());
            i += 1;
            continue;
        }
        match a {
            "-h" | "--help" => {
                return Ok(QjsParsedArgs {
                    source: QjsSource::Stdin,
                    script_args: Vec::new(),
                    cwd: None,
                    read_stdin: false,
                    merge_stderr: false,
                    show_help: true,
                    show_version: false,
                });
            }
            "-v" | "-V" | "--version" => {
                return Ok(QjsParsedArgs {
                    source: QjsSource::Stdin,
                    script_args: Vec::new(),
                    cwd: None,
                    read_stdin: false,
                    merge_stderr: false,
                    show_help: false,
                    show_version: true,
                });
            }
            "--stdin" => {
                read_stdin = true;
                i += 1;
            }
            "-C" | "--cwd" => {
                let dir = args
                    .get(i + 1)
                    .ok_or_else(|| "qjs: --cwd requires a directory argument".to_string())?;
                cwd = Some(PathBuf::from(dir));
                i += 2;
            }
            "-e" | "--eval" => {
                let code = args
                    .get(i + 1)
                    .ok_or_else(|| "qjs: -e requires a script argument".to_string())?;
                source = Some(QjsSource::Eval {
                    code: code.clone(),
                    print_result: false,
                });
                i += 2;
            }
            "-p" | "--print" => {
                let code = args
                    .get(i + 1)
                    .ok_or_else(|| "qjs: -p requires an expression argument".to_string())?;
                source = Some(QjsSource::Eval {
                    code: code.clone(),
                    print_result: true,
                });
                i += 2;
            }
            "-" => {
                source = Some(QjsSource::Stdin);
                read_stdin = true;
                i += 1;
            }
            "--" => {
                i += 1;
                if i < args.len() {
                    if args[i] == "-" {
                        source = Some(QjsSource::Stdin);
                        read_stdin = true;
                    } else {
                        source = Some(QjsSource::File(args[i].clone()));
                    }
                    i += 1;
                }
            }
            _ if a.starts_with('-') => {
                return Err(format!("qjs: unknown option '{}'", a));
            }
            _ => {
                source = Some(QjsSource::File(args[i].clone()));
                i += 1;
            }
        }
    }

    let final_source = match source {
        Some(s) => s,
        None => {
            read_stdin = true;
            QjsSource::Stdin
        }
    };

    Ok(QjsParsedArgs {
        source: final_source,
        script_args,
        cwd,
        read_stdin,
        merge_stderr: false,
        show_help: false,
        show_version: false,
    })
}

const HELP_TEXT: &str = "\
DropbearWin built-in QuickJS-NG (qjs) — in-process, no 8KB cmd.exe limit\n\
Usage:\n\
  qjs [-C|--cwd <dir>] -e \"<js>\" [args...]   Evaluate JS code\n\
  qjs [-C|--cwd <dir>] -p \"<expr>\" [args...] Evaluate JS expression and print result\n\
  qjs [-C|--cwd <dir>] <file.js> [args...]    Execute JS file\n\
  qjs [-C|--cwd <dir>] - [args...]            Read JS script from stdin (up to 16MB, zero temp files)\n\
  qjs --stdin -e \"<js>\"                      Read stdin into global STDIN string\n\
  qjs -v | -V | --version                     Print version\n\
Host globals:\n\
  print(...), console.log/info/warn/error, exit(code), ARGS, STDIN\n\
  fs:     read(p), write(p,s), append(p,s), readBytes(p), writeBytes(p,b), readJson(p), writeJson(p,v,indent), copy(s,d), rename(s,d), exists(p), ls(p), stat(p), mkdir(p), rm(p)\n\
  base64: encode(s|bytes), decode(s)->Uint8Array, decodeText(s)->string (aliases: b64encode, b64decode)\n\
  env:    get(k), all(), cwd(), temp()\n\
  hash:   sha256(s), sha256File(p)\n\
  net:    resolve(host), tcpPing(host,port,ms?), tcpRequest(host,port,data?,opts?), udpSend(host,port,data,opts?)\n\
  http:   request(url,opts?), get(url,opts?), post(url,body?,opts?), put(url,body?,opts?), delete(url,opts?)\n";

const BOOTSTRAP_JS: &str = r#"
(function () {
  const _B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const _B64_REV = new Uint8Array(128);
  _B64_REV.fill(255);
  for (let i = 0; i < 64; i++) _B64_REV[_B64.charCodeAt(i)] = i;

  function _bytesToB64(input) {
    let u;
    if (input instanceof Uint8Array) {
      u = input;
    } else if (ArrayBuffer.isView(input)) {
      u = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    } else if (input instanceof ArrayBuffer) {
      u = new Uint8Array(input);
    } else {
      u = new Uint8Array(input);
    }
    const len = u.length;
    const parts = [];
    let chunk = '';
    for (let i = 0; i < len; i += 3) {
      const a = u[i];
      const b = i + 1 < len ? u[i + 1] : 0;
      const c = i + 2 < len ? u[i + 2] : 0;
      chunk += _B64[a >> 2]
        + _B64[((a & 3) << 4) | (b >> 4)]
        + (i + 1 < len ? _B64[((b & 15) << 2) | (c >> 6)] : '=')
        + (i + 2 < len ? _B64[c & 63] : '=');
      if (chunk.length >= 16384) {
        parts.push(chunk);
        chunk = '';
      }
    }
    if (chunk.length > 0) parts.push(chunk);
    return parts.join('');
  }

  function _b64ToBytes(str) {
    const clean = String(str).replace(/\s+/g, '');
    if (clean.length === 0) return new Uint8Array(0);
    if (clean.length % 4 !== 0) throw new Error('Invalid base64 length');
    let outLen = (clean.length / 4) * 3;
    if (clean.endsWith('==')) outLen -= 2;
    else if (clean.endsWith('=')) outLen -= 1;
    const out = new Uint8Array(outLen);
    let o = 0;
    for (let i = 0; i < clean.length; i += 4) {
      const c0 = clean.charCodeAt(i);
      const c1 = clean.charCodeAt(i + 1);
      const c2 = clean.charCodeAt(i + 2);
      const c3 = clean.charCodeAt(i + 3);
      const a = c0 < 128 ? _B64_REV[c0] : 255;
      const b = c1 < 128 ? _B64_REV[c1] : 255;
      const c = c2 === 61 ? 64 : (c2 < 128 ? _B64_REV[c2] : 255);
      const d = c3 === 61 ? 64 : (c3 < 128 ? _B64_REV[c3] : 255);
      if (a > 63 || b > 63 || c > 64 || d > 64) throw new Error('Invalid base64 character');
      out[o++] = (a << 2) | (b >> 4);
      if (c < 64) out[o++] = ((b & 15) << 4) | (c >> 2);
      if (d < 64) out[o++] = ((c & 3) << 6) | d;
    }
    return out;
  }

  function fmt(v) {
    if (typeof v === 'string') return v;
    if (v === null) return 'null';
    if (v === undefined) return 'undefined';
    if (v instanceof Error) return v.stack ? String(v.stack) : String(v);
    if (typeof v === 'object') {
      try { return JSON.stringify(v); } catch (_) { return String(v); }
    }
    return String(v);
  }

  function __host_unwrap(res) {
    if (typeof res === 'string' && res.startsWith('\0ERR:')) {
      throw new Error(res.slice(5));
    }
    return res;
  }

  globalThis.print = function () {
    let out = [];
    for (let i = 0; i < arguments.length; i++) out.push(fmt(arguments[i]));
    __host_stdout(out.join(' ') + '\n');
  };
  globalThis.console = {
    log: globalThis.print,
    info: globalThis.print,
    warn: function () {
      let out = [];
      for (let i = 0; i < arguments.length; i++) out.push(fmt(arguments[i]));
      __host_stderr(out.join(' ') + '\n');
    },
    error: function () {
      let out = [];
      for (let i = 0; i < arguments.length; i++) out.push(fmt(arguments[i]));
      __host_stderr(out.join(' ') + '\n');
    },
  };
  globalThis.exit = function (code) {
    const c = (code === undefined || code === null) ? 0 : (Number(code) | 0);
    __host_exit(c < 0 ? 1 : c);
    throw new Error('__QJS_EXIT__');
  };
  globalThis.base64 = {
    encode: (input) => {
      if (typeof input === 'string') return __host_b64_encode_str(input);
      return _bytesToB64(input);
    },
    decode: (str) => _b64ToBytes(str),
    decodeText: (str) => __host_unwrap(__host_b64_decode_text(String(str))),
  };
  globalThis.b64encode = globalThis.base64.encode;
  globalThis.b64decode = globalThis.base64.decode;

  globalThis.fs = {
    read: (p) => __host_unwrap(__host_fs_read(String(p))),
    write: (p, s) => { __host_unwrap(__host_fs_write(String(p), String(s))); },
    append: (p, s) => { __host_unwrap(__host_fs_append(String(p), String(s))); },
    readBytes: (p) => _b64ToBytes(__host_unwrap(__host_fs_read_bytes(String(p)))),
    writeBytes: (p, data) => {
      const b64 = (typeof data === 'string') ? __host_b64_encode_str(data) : _bytesToB64(data);
      __host_unwrap(__host_fs_write_bytes(String(p), b64));
    },
    readJson: (p) => JSON.parse(__host_unwrap(__host_fs_read(String(p)))),
    writeJson: (p, v, indent) => {
      const ind = indent === undefined ? 2 : indent;
      __host_unwrap(__host_fs_write(String(p), JSON.stringify(v, null, ind) + '\n'));
    },
    copy: (src, dst) => { __host_unwrap(__host_fs_copy(String(src), String(dst))); },
    rename: (src, dst) => { __host_unwrap(__host_fs_rename(String(src), String(dst))); },
    exists: (p) => __host_fs_exists(String(p)),
    ls: (p) => JSON.parse(__host_unwrap(__host_fs_ls(p === undefined ? '.' : String(p)))),
    stat: (p) => JSON.parse(__host_unwrap(__host_fs_stat(String(p)))),
    mkdir: (p) => { __host_unwrap(__host_fs_mkdir(String(p))); },
    rm: (p) => { __host_unwrap(__host_fs_rm(String(p))); },
  };
  globalThis.env = {
    get: (k) => {
      const r = __host_env_get(String(k));
      return r.length === 0 ? null : r.slice(1);
    },
    all: () => JSON.parse(__host_env_all()),
    cwd: () => __host_env_cwd(),
    temp: () => __host_env_temp(),
  };
  globalThis.hash = {
    sha256: (s) => __host_hash_sha256(String(s)),
    sha256File: (p) => __host_unwrap(__host_hash_sha256_file(String(p))),
  };
  function _toB64Payload(data) {
    if (data === undefined || data === null) return "";
    if (typeof data === "string") return __host_b64_encode_str(data);
    return _bytesToB64(data);
  }
  globalThis.net = {
    resolve: (host) => JSON.parse(__host_unwrap(__host_net_resolve(String(host)))),
    tcpPing: (host, port, timeoutMs) => __host_net_tcp_ping(String(host), Number(port) | 0, timeoutMs === undefined ? 3000 : (Number(timeoutMs) | 0)),
    tcpRequest: (host, port, payload, opts) => {
      const o = opts || {};
      const timeoutMs = o.timeoutMs === undefined ? 5000 : (Number(o.timeoutMs) | 0);
      const maxBytes = o.maxBytes === undefined ? (4 * 1024 * 1024) : (Number(o.maxBytes) | 0);
      const shutdownWrite = o.shutdownWrite === undefined ? true : Boolean(o.shutdownWrite);
      const b64 = __host_unwrap(__host_net_tcp_request(String(host), Number(port) | 0, _toB64Payload(payload), timeoutMs, maxBytes, shutdownWrite));
      return o.binary ? _b64ToBytes(b64) : __host_unwrap(__host_b64_decode_text(b64));
    },
    udpSend: (host, port, payload, opts) => {
      const o = opts || {};
      const timeoutMs = o.timeoutMs === undefined ? 3000 : (Number(o.timeoutMs) | 0);
      const waitReply = o.waitReply === undefined ? true : Boolean(o.waitReply);
      const res = JSON.parse(__host_unwrap(__host_net_udp_send(String(host), Number(port) | 0, _toB64Payload(payload), timeoutMs, waitReply)));
      if (!waitReply) return { sent: res.sent, from: "", bytes: new Uint8Array(0), text: "" };
      return {
        sent: res.sent,
        from: res.from,
        bytes: _b64ToBytes(res.b64),
        text: __host_unwrap(__host_b64_decode_text(res.b64)),
      };
    },
  };
  function _httpReq(url, opts) {
    const o = opts || {};
    const headers = Object.assign({}, o.headers || {});
    let bodyB64 = "";
    if (o.json !== undefined) {
      bodyB64 = __host_b64_encode_str(JSON.stringify(o.json));
      const hasCt = Object.keys(headers).some(k => k.toLowerCase() === "content-type");
      if (!hasCt) headers["Content-Type"] = "application/json";
    } else if (o.body !== undefined && o.body !== null) {
      bodyB64 = _toB64Payload(o.body);
    }
    const req = {
      url: String(url),
      method: o.method ? String(o.method).toUpperCase() : "GET",
      headers,
      bodyB64,
      timeoutMs: o.timeoutMs === undefined ? 15000 : Number(o.timeoutMs),
      insecure: Boolean(o.insecure),
      followRedirects: o.followRedirects === undefined ? true : Boolean(o.followRedirects),
      maxBytes: o.maxBytes === undefined ? (16 * 1024 * 1024) : Number(o.maxBytes),
    };
    const raw = JSON.parse(__host_unwrap(__host_http_request(JSON.stringify(req))));
    const bytes = _b64ToBytes(raw.bodyB64);
    const text = __host_unwrap(__host_b64_decode_text(raw.bodyB64));
    return {
      status: raw.status,
      ok: raw.ok,
      headers: raw.headers,
      bytes,
      text,
      json: () => JSON.parse(text),
    };
  }
  globalThis.http = {
    request: (url, opts) => _httpReq(url, opts),
    get: (url, opts) => _httpReq(url, Object.assign({}, opts || {}, { method: "GET" })),
    post: (url, body, opts) => {
      const base = Object.assign({}, opts || {}, { method: "POST" });
      if (body !== undefined && base.body === undefined && base.json === undefined) {
        if (typeof body === "object" && body !== null && !(body instanceof Uint8Array) && !ArrayBuffer.isView(body) && !(body instanceof ArrayBuffer)) {
          base.json = body;
        } else {
          base.body = body;
        }
      }
      return _httpReq(url, base);
    },
    put: (url, body, opts) => {
      const base = Object.assign({}, opts || {}, { method: "PUT" });
      if (body !== undefined && base.body === undefined && base.json === undefined) {
        if (typeof body === "object" && body !== null && !(body instanceof Uint8Array) && !ArrayBuffer.isView(body) && !(body instanceof ArrayBuffer)) {
          base.json = body;
        } else {
          base.body = body;
        }
      }
      return _httpReq(url, base);
    },
    delete: (url, opts) => _httpReq(url, Object.assign({}, opts || {}, { method: "DELETE" })),
  };

  // === Clean-room full-equivalent CUA JavaScript SDK (pure-Rust host bridge) ===
  globalThis.__cuaObservations = [];
  function _cuaCall(req) {
    const raw = __host_unwrap(__host_cua_json(JSON.stringify(req)));
    return JSON.parse(raw);
  }
  function _emitObs(kind, payload) {
    if (Array.isArray(globalThis.__cuaObservations)) {
      globalThis.__cuaObservations.push(Object.assign({ kind }, payload));
    }
  }
  function _mapRegions(arr) {
    return (arr || []).map((r) => ({
      id: String(r.id || ""),
      zIndex: Number(r.zIndex || 0),
      bytes: r.base64_png ? _b64ToBytes(r.base64_png) : new Uint8Array(0),
      originX: r.originX,
      originY: r.originY,
      width: r.width,
      height: r.height,
      path: r.path,
    }));
  }
  function _makeApp(meta) {
    const winId = meta.windowId;
    return {
      windowId: winId,
      app: meta.app,
      title: meta.title,
      async getAXState(opts) {
        const res = _cuaCall({ action: "getAXState", windowId: winId, disableDiffing: !!(opts && opts.disableDiffing) });
        if (!opts || opts.emit !== false) _emitObs("ax", { windowId: winId, state: res.state });
        return res.state;
      },
      async getScreenshot(opts) {
        const res = _cuaCall({ action: "getScreenshot", windowId: winId, base64: true });
        const regs = _mapRegions(res.screenshots);
        if (!opts || opts.emit !== false) _emitObs("screenshot", { windowId: winId, regions: regs.map((x) => ({ id: x.id, zIndex: x.zIndex, width: x.width, height: x.height, path: x.path })) });
        return regs;
      },
      async getAXStateAndScreenshot(opts) {
        const res = _cuaCall({ action: "getAXStateAndScreenshot", windowId: winId, disableDiffing: !!(opts && opts.disableDiffing), base64: true });
        const regs = _mapRegions(res.screenshots);
        if (!opts || opts.emit !== false) _emitObs("ax_and_screenshot", { windowId: winId, state: res.state, regions: regs.map((x) => ({ id: x.id, zIndex: x.zIndex, path: x.path })) });
        return { state: res.state, screenshots: regs };
      },
      async click(target, opts) {
        if (opts && ("key" in opts || "durationMs" in opts)) {
          throw new Error("Windows native apps reject key and durationMs options");
        }
        if (typeof target === "number") {
          _cuaCall({ action: "click", windowId: winId, elementIndex: target, mouseButton: opts && opts.mouseButton, clickCount: opts && opts.clickCount });
        } else if (Array.isArray(target) && target.length === 2) {
          _cuaCall({ action: "click", windowId: winId, x: target[0], y: target[1], mouseButton: opts && opts.mouseButton, clickCount: opts && opts.clickCount, screenshotId: opts && opts.screenshotId });
        } else {
          throw new Error("click target must be elementIndex (number) or [x, y]");
        }
      },
      async drag(from, to, opts) {
        _cuaCall({ action: "drag", windowId: winId, from, to, screenshotId: opts && opts.screenshotId });
      },
      async scroll(target, direction, distance) {
        const req = { action: "scroll", windowId: winId, direction };
        if (typeof target === "number") req.elementIndex = target;
        else if (Array.isArray(target)) { req.x = target[0]; req.y = target[1]; }
        if (typeof distance === "number") req.amount = Math.max(1, Math.round(distance * 3));
        else if (distance && typeof distance === "object") {
          if (typeof distance.pixels === "number") req.pixels = distance.pixels;
          if (distance.screenshotId) req.screenshotId = distance.screenshotId;
        }
        _cuaCall(req);
      },
      async paste(text, opts) {
        _cuaCall({ action: "paste", windowId: winId, text: String(text), format: (opts && opts.format) || "text" });
      },
      async pressKey(key, opts) {
        if (opts && "durationMs" in opts) throw new Error("Windows native apps reject durationMs option");
        _cuaCall({ action: "pressKey", windowId: winId, key: String(key) });
      },
      async typeText(text, elementIndex) {
        const req = { action: "typeText", windowId: winId, text: String(text) };
        if (typeof elementIndex === "number") req.elementIndex = elementIndex;
        _cuaCall(req);
      },
      async selectText(elementIndex, text, opts) {
        _cuaCall({ action: "selectText", windowId: winId, elementIndex, text: String(text), prefix: opts && opts.prefix, suffix: opts && opts.suffix, selectionType: (opts && opts.selectionType) || "text" });
      },
      async setValue(elementIndex, value) {
        _cuaCall({ action: "setValue", windowId: winId, elementIndex, value: String(value) });
      },
      async performSecondaryAction(elementIndex, action) {
        _cuaCall({ action: "performSecondaryAction", windowId: winId, elementIndex, secondaryAction: String(action) });
      },
    };
  }
  function _makeTab(meta) {
    const tid = meta.id;
    const bid = meta.browserId;
    return {
      id: tid,
      async getAXState(opts) {
        const res = _cuaCall({ action: "tabOp", op: "ax", tabId: tid, browserId: bid });
        if (!opts || opts.emit !== false) _emitObs("tab_ax", { tabId: tid, state: res.state });
        return res.state;
      },
      async getScreenshot(opts) {
        const res = _cuaCall({ action: "tabOp", op: "screenshot", tabId: tid, browserId: bid, base64: true });
        if (!opts || opts.emit !== false) _emitObs("tab_screenshot", { tabId: tid, path: res.path });
        return res.base64_png ? _b64ToBytes(res.base64_png) : new Uint8Array(0);
      },
      async getAXStateAndScreenshot(opts) {
        const res = _cuaCall({ action: "tabOp", op: "ax_and_screenshot", tabId: tid, browserId: bid });
        if (!opts || opts.emit !== false) _emitObs("tab_ax_and_screenshot", { tabId: tid, state: res.state, path: res.path });
        return { state: res.state, screenshot: res.base64_png ? _b64ToBytes(res.base64_png) : new Uint8Array(0) };
      },
      async click(target, opts) {
        const req = { action: "tabOp", op: "click", tabId: tid, browserId: bid, button: (opts && opts.mouseButton) || "left", clickCount: (opts && opts.clickCount) || 1 };
        if (typeof target === "number") req.elementIndex = target;
        else if (Array.isArray(target)) { req.x = target[0]; req.y = target[1]; }
        _cuaCall(req);
      },
      async drag(from, to) {
        _cuaCall({ action: "tabOp", op: "drag", tabId: tid, browserId: bid, fromX: from[0], fromY: from[1], toX: to[0], toY: to[1] });
      },
      async scroll(target, direction, pages) {
        const req = { action: "tabOp", op: "scroll", tabId: tid, browserId: bid, direction, pages: pages || 1 };
        if (Array.isArray(target)) { req.x = target[0]; req.y = target[1]; }
        _cuaCall(req);
      },
      async paste(elementIndex, text, opts) {
        _cuaCall({ action: "tabOp", op: "paste", tabId: tid, browserId: bid, elementIndex, text: String(text), format: opts && opts.format });
      },
      async pressKey(elementIndex, key) {
        _cuaCall({ action: "tabOp", op: "pressKey", tabId: tid, browserId: bid, elementIndex, key: String(key) });
      },
      async typeText(elementIndex, text) {
        _cuaCall({ action: "tabOp", op: "type", tabId: tid, browserId: bid, elementIndex, text: String(text) });
      },
      async setValue(elementIndex, value) {
        _cuaCall({ action: "tabOp", op: "setValue", tabId: tid, browserId: bid, elementIndex, value: String(value) });
      },
      async selectText(elementIndex, text, opts) {
        _cuaCall({ action: "tabOp", op: "selectText", tabId: tid, browserId: bid, elementIndex, text: String(text), selectionType: opts && opts.selectionType });
      },
      async performSecondaryAction(elementIndex, action) {
        _cuaCall({ action: "tabOp", op: "secondaryAction", tabId: tid, browserId: bid, elementIndex, action: String(action) });
      },
      async goto(url) { _cuaCall({ action: "tabOp", op: "goto", tabId: tid, browserId: bid, url: String(url) }); },
      async back() { _cuaCall({ action: "tabOp", op: "back", tabId: tid, browserId: bid }); },
      async forward() { _cuaCall({ action: "tabOp", op: "forward", tabId: tid, browserId: bid }); },
      async reload() { _cuaCall({ action: "tabOp", op: "reload", tabId: tid, browserId: bid }); },
      async close() { _cuaCall({ action: "tabOp", op: "close", tabId: tid, browserId: bid }); },
      async markDeliverable() { _emitObs("deliverable", { tabId: tid }); },
      async markHandoff() { _emitObs("handoff", { tabId: tid }); },
    };
  }
  globalThis.cua = {
    computer: {
      target: "windows",
      async launch_app(input) {
        if (!input || !input.app) throw new Error("launch_app requires { app }");
        _cuaCall({ action: "launch_app", app: String(input.app) });
      },
    },
    async getState() {
      const res = _cuaCall({ action: "getState" });
      return { apps: res.apps || [], browsers: res.browsers || [] };
    },
    async listApps() {
      return (_cuaCall({ action: "listApps" })).apps || [];
    },
    async listWindows() {
      return (_cuaCall({ action: "listWindows" })).windows || [];
    },
    async getApp(target) {
      if (!target || typeof target !== "object" || typeof target.windowId !== "number") {
        throw new Error("On Windows, pass { windowId: number } to cua.getApp()");
      }
      const res = _cuaCall({ action: "getApp", windowId: target.windowId });
      _emitObs("initial_app_state", { windowId: res.windowId, title: res.title, state: res.state });
      return _makeApp(res);
    },
    async listBrowsers() {
      return (_cuaCall({ action: "listBrowsers" })).browsers || [];
    },
    async getBrowser(opts) {
      const res = _cuaCall({ action: "getBrowser", id: opts && opts.id, url: opts && opts.url });
      return {
        browserId: res.browserId,
        async documentation() { return res.documentation; },
      };
    },
    async createBrowserTab(browserId, url) {
      const res = _cuaCall({ action: "createBrowserTab", browserId: String(browserId), url: url ? String(url) : "about:blank" });
      _emitObs("initial_tab_state", { tabId: res.id, url: res.url, state: res.state });
      return _makeTab(res);
    },
    async getTab(reference, opts) {
      const res = _cuaCall({ action: "getTab", reference, browser: opts && opts.browser });
      _emitObs("initial_tab_state", { tabId: res.id, url: res.url, state: res.state });
      return _makeTab(res);
    },
    async listTabs(opts) {
      return (_cuaCall({ action: "listTabs", browser: opts && opts.browser })).tabs || [];
    },
  };
  globalThis.__dropbear_fmt = fmt;
})();
"#;

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    for chunk in input.chunks(3) {
        let a = chunk[0] as usize;
        let b = if chunk.len() > 1 { chunk[1] as usize } else { 0 };
        let c = if chunk.len() > 2 { chunk[2] as usize } else { 0 };
        out.push(B64_TABLE[a >> 2] as char);
        out.push(B64_TABLE[((a & 3) << 4) | (b >> 4)] as char);
        out.push(if chunk.len() > 1 {
            B64_TABLE[((b & 15) << 2) | (c >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_TABLE[c & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn b64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 != 0 {
        return Err("invalid base64 length".to_string());
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0]).ok_or_else(|| "invalid base64 character".to_string())?;
        let b = val(chunk[1]).ok_or_else(|| "invalid base64 character".to_string())?;
        let c = if chunk[2] == b'=' {
            64
        } else {
            val(chunk[2]).ok_or_else(|| "invalid base64 character".to_string())?
        };
        let d = if chunk[3] == b'=' {
            64
        } else {
            val(chunk[3]).ok_or_else(|| "invalid base64 character".to_string())?
        };
        out.push((a << 2) | (b >> 4));
        if c < 64 {
            out.push(((b & 15) << 4) | (c >> 2));
        }
        if d < 64 {
            out.push(((c & 3) << 6) | d);
        }
    }
    Ok(out)
}

fn rename_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_COPY_ALLOWED, MOVEFILE_REPLACE_EXISTING,
        };
        let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_COPY_ALLOWED,
            )
        };
        if ok != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(src, dst)
    }
}

fn ok_str(s: String) -> String {
    s
}

fn err_str(e: impl std::fmt::Display) -> String {
    format!("\0ERR:{}", e)
}

pub fn resolve_path(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

pub fn execute_qjs(
    parsed: &QjsParsedArgs,
    stdin_bytes: Vec<u8>,
    extra_env: &HashMap<String, String>,
) -> QjsOutput {
    execute_qjs_streaming(parsed, stdin_bytes, extra_env, None)
}

pub fn execute_qjs_streaming(
    parsed: &QjsParsedArgs,
    stdin_bytes: Vec<u8>,
    extra_env: &HashMap<String, String>,
    hooks: Option<QjsStreamHooks>,
) -> QjsOutput {
    if parsed.show_help {
        return QjsOutput {
            stdout: HELP_TEXT.as_bytes().to_vec(),
            stderr: Vec::new(),
            exit_code: 0,
        };
    }
    if parsed.show_version {
        return QjsOutput {
            stdout: format!(
                "DropbearWin qjs (QuickJS-NG / rquickjs) {}\n",
                crate::agent::SERVER_VERSION
            )
            .into_bytes(),
            stderr: Vec::new(),
            exit_code: 0,
        };
    }

    let process_cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let base_cwd = match &parsed.cwd {
        Some(dir) => {
            let resolved = if dir.is_absolute() {
                dir.clone()
            } else {
                process_cwd.join(dir)
            };
            if !resolved.is_dir() {
                let err = format!("qjs: cannot chdir '{}': directory not found\n", dir.display())
                    .into_bytes();
                return if parsed.merge_stderr {
                    QjsOutput { stdout: err, stderr: Vec::new(), exit_code: 1 }
                } else {
                    QjsOutput { stdout: Vec::new(), stderr: err, exit_code: 1 }
                };
            }
            resolved
        }
        None => process_cwd,
    };
    let cwd_arc = Arc::new(base_cwd);

    let (script_code, print_result, stdin_str) = match &parsed.source {
        QjsSource::Eval { code, print_result } => (
            code.clone(),
            *print_result,
            String::from_utf8_lossy(&stdin_bytes).into_owned(),
        ),
        QjsSource::File(path) => {
            let full_path = resolve_path(&cwd_arc, path);
            match fs::read_to_string(&full_path) {
                Ok(content) => (
                    content,
                    false,
                    String::from_utf8_lossy(&stdin_bytes).into_owned(),
                ),
                Err(e) => {
                    let err = format!("qjs: cannot read '{}': {}\n", path, e).into_bytes();
                    return if parsed.merge_stderr {
                        QjsOutput { stdout: err, stderr: Vec::new(), exit_code: 1 }
                    } else {
                        QjsOutput { stdout: Vec::new(), stderr: err, exit_code: 1 }
                    };
                }
            }
        }
        QjsSource::Stdin => (
            String::from_utf8_lossy(&stdin_bytes).into_owned(),
            false,
            String::new(),
        ),
    };

    let rt = match Runtime::new() {
        Ok(r) => r,
        Err(e) => {
            return QjsOutput {
                stdout: Vec::new(),
                stderr: format!("qjs: failed to init runtime: {}\n", e).into_bytes(),
                exit_code: 1,
            };
        }
    };
    rt.set_memory_limit(MAX_MEMORY_BYTES);
    rt.set_max_stack_size(MAX_STACK_BYTES);

    let ctx = match Context::full(&rt) {
        Ok(c) => c,
        Err(e) => {
            return QjsOutput {
                stdout: Vec::new(),
                stderr: format!("qjs: failed to init context: {}\n", e).into_bytes(),
                exit_code: 1,
            };
        }
    };

    let stdout_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf: Arc<Mutex<Vec<u8>>> = if parsed.merge_stderr {
        stdout_buf.clone()
    } else {
        Arc::new(Mutex::new(Vec::new()))
    };
    let exit_override: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));

    let mut merged_env: HashMap<String, String> = env::vars().collect();
    for (k, v) in extra_env {
        merged_env.insert(k.clone(), v.clone());
    }
    let env_map = Arc::new(merged_env);

    let exit_code: u32 = ctx.with(|ctx| {
        let globals = ctx.globals();

        let out_hook = hooks.as_ref().and_then(|h| h.on_stdout.clone());
        let err_hook = if parsed.merge_stderr {
            out_hook.clone()
        } else {
            hooks.as_ref().and_then(|h| h.on_stderr.clone())
        };

        let out_c = stdout_buf.clone();
        let out_h = out_hook.clone();
        let _ = globals.set(
            "__host_stdout",
            Function::new(ctx.clone(), move |s: String| {
                if let Some(ref cb) = out_h {
                    cb(s.as_bytes());
                } else if let Ok(mut b) = out_c.lock() {
                    b.extend_from_slice(s.as_bytes());
                }
            }),
        );

        let err_c = stderr_buf.clone();
        let err_h = err_hook.clone();
        let _ = globals.set(
            "__host_stderr",
            Function::new(ctx.clone(), move |s: String| {
                if let Some(ref cb) = err_h {
                    cb(s.as_bytes());
                } else if let Ok(mut b) = err_c.lock() {
                    b.extend_from_slice(s.as_bytes());
                }
            }),
        );

        let ex_c = exit_override.clone();
        let _ = globals.set(
            "__host_exit",
            Function::new(ctx.clone(), move |code: i32| {
                if let Ok(mut slot) = ex_c.lock() {
                    *slot = Some(if code < 0 { 1 } else { code as u32 });
                }
            }),
        );

        let _ = globals.set(
            "__host_b64_encode_str",
            Function::new(ctx.clone(), |s: String| b64_encode(s.as_bytes())),
        );
        let _ = globals.set(
            "__host_b64_decode_text",
            Function::new(ctx.clone(), |s: String| match b64_decode(&s) {
                Ok(bytes) => ok_str(String::from_utf8_lossy(&bytes).into_owned()),
                Err(e) => err_str(e),
            }),
        );

        let c_read = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_read",
            Function::new(ctx.clone(), move |p: String| {
                match fs::read_to_string(resolve_path(&c_read, &p)) {
                    Ok(s) => ok_str(s),
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_write = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_write",
            Function::new(ctx.clone(), move |p: String, s: String| {
                match fs::write(resolve_path(&c_write, &p), s.as_bytes()) {
                    Ok(()) => ok_str(String::new()),
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_append = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_append",
            Function::new(ctx.clone(), move |p: String, s: String| {
                match OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(resolve_path(&c_append, &p))
                {
                    Ok(mut f) => match f.write_all(s.as_bytes()) {
                        Ok(()) => ok_str(String::new()),
                        Err(e) => err_str(e),
                    },
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_read_b = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_read_bytes",
            Function::new(ctx.clone(), move |p: String| {
                match fs::read(resolve_path(&c_read_b, &p)) {
                    Ok(bytes) => ok_str(b64_encode(&bytes)),
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_write_b = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_write_bytes",
            Function::new(ctx.clone(), move |p: String, b64: String| {
                match b64_decode(&b64) {
                    Ok(bytes) => match fs::write(resolve_path(&c_write_b, &p), &bytes) {
                        Ok(()) => ok_str(String::new()),
                        Err(e) => err_str(e),
                    },
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_copy = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_copy",
            Function::new(ctx.clone(), move |src: String, dst: String| {
                match fs::copy(resolve_path(&c_copy, &src), resolve_path(&c_copy, &dst)) {
                    Ok(_) => ok_str(String::new()),
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_rename = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_rename",
            Function::new(ctx.clone(), move |src: String, dst: String| {
                match rename_replace(&resolve_path(&c_rename, &src), &resolve_path(&c_rename, &dst)) {
                    Ok(()) => ok_str(String::new()),
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_exists = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_exists",
            Function::new(ctx.clone(), move |p: String| resolve_path(&c_exists, &p).exists()),
        );
        let c_ls = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_ls",
            Function::new(ctx.clone(), move |p: String| {
                match fs::read_dir(resolve_path(&c_ls, &p)) {
                    Ok(rd) => {
                        let mut names: Vec<String> = rd
                            .filter_map(|e| e.ok())
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .collect();
                        names.sort();
                        ok_str(serde_json::to_string(&names).unwrap_or_else(|_| "[]".to_string()))
                    }
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_stat = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_stat",
            Function::new(ctx.clone(), move |p: String| {
                match fs::metadata(resolve_path(&c_stat, &p)) {
                    Ok(m) => ok_str(
                        json!({
                            "is_file": m.is_file(),
                            "is_dir": m.is_dir(),
                            "size": m.len(),
                            "readonly": m.permissions().readonly(),
                        })
                        .to_string(),
                    ),
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_mkdir = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_mkdir",
            Function::new(ctx.clone(), move |p: String| {
                match fs::create_dir_all(resolve_path(&c_mkdir, &p)) {
                    Ok(()) => ok_str(String::new()),
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_rm = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_rm",
            Function::new(ctx.clone(), move |p: String| {
                let path = resolve_path(&c_rm, &p);
                let res = if path.is_dir() {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
                match res {
                    Ok(()) => ok_str(String::new()),
                    Err(e) => err_str(e),
                }
            }),
        );

        let em1 = env_map.clone();
        let _ = globals.set(
            "__host_env_get",
            Function::new(ctx.clone(), move |k: String| {
                if let Some(v) = em1.get(&k) {
                    format!("1{}", v)
                } else {
                    let kl = k.to_ascii_lowercase();
                    for (ek, ev) in em1.iter() {
                        if ek.to_ascii_lowercase() == kl {
                            return format!("1{}", ev);
                        }
                    }
                    String::new()
                }
            }),
        );
        let em2 = env_map.clone();
        let _ = globals.set(
            "__host_env_all",
            Function::new(ctx.clone(), move || {
                serde_json::to_string(&*em2).unwrap_or_else(|_| "{}".to_string())
            }),
        );
        let c_cwd = cwd_arc.clone();
        let _ = globals.set(
            "__host_env_cwd",
            Function::new(ctx.clone(), move || c_cwd.to_string_lossy().into_owned()),
        );
        let _ = globals.set(
            "__host_env_temp",
            Function::new(ctx.clone(), || {
                crate::sftp::default_transfer_dir()
                    .to_string_lossy()
                    .into_owned()
            }),
        );

        let _ = globals.set(
            "__host_hash_sha256",
            Function::new(ctx.clone(), |s: String| {
                let mut h = Sha256::new();
                h.update(s.as_bytes());
                hex::encode(h.finalize())
            }),
        );
        let c_hash = cwd_arc.clone();
        let _ = globals.set(
            "__host_hash_sha256_file",
            Function::new(ctx.clone(), move |p: String| {
                match fs::read(resolve_path(&c_hash, &p)) {
                    Ok(bytes) => {
                        let mut h = Sha256::new();
                        h.update(&bytes);
                        ok_str(hex::encode(h.finalize()))
                    }
                    Err(e) => err_str(e),
                }
            }),
        );

        let _ = globals.set(
            "__host_net_resolve",
            Function::new(ctx.clone(), |host: String| match crate::qjs_net::dns_resolve(&host) {
                Ok(list) => ok_str(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())),
                Err(e) => err_str(e),
            }),
        );
        let _ = globals.set(
            "__host_net_tcp_ping",
            Function::new(ctx.clone(), |host: String, port: i32, timeout_ms: i32| {
                if !(1..=65535).contains(&port) {
                    return false;
                }
                crate::qjs_net::tcp_ping(&host, port as u16, timeout_ms.max(50) as u64)
            }),
        );
        let _ = globals.set(
            "__host_net_tcp_request",
            Function::new(
                ctx.clone(),
                |host: String, port: i32, payload_b64: String, timeout_ms: i32, max_bytes: i32, shutdown_write: bool| {
                    if !(1..=65535).contains(&port) {
                        return err_str("invalid tcp port");
                    }
                    match crate::qjs_net::tcp_request(
                        &host,
                        port as u16,
                        &payload_b64,
                        timeout_ms.max(50) as u64,
                        max_bytes.max(1) as usize,
                        shutdown_write,
                    ) {
                        Ok(b64) => ok_str(b64),
                        Err(e) => err_str(e),
                    }
                },
            ),
        );
        let _ = globals.set(
            "__host_net_udp_send",
            Function::new(
                ctx.clone(),
                |host: String, port: i32, payload_b64: String, timeout_ms: i32, wait_reply: bool| {
                    if !(1..=65535).contains(&port) {
                        return err_str("invalid udp port");
                    }
                    match crate::qjs_net::udp_send(
                        &host,
                        port as u16,
                        &payload_b64,
                        timeout_ms.max(50) as u64,
                        wait_reply,
                    ) {
                        Ok(json_str) => ok_str(json_str),
                        Err(e) => err_str(e),
                    }
                },
            ),
        );
        let _ = globals.set(
            "__host_cua_json",
            Function::new(ctx.clone(), |req_json: String| {
                match crate::cua::dispatch_cua_json(&req_json) {
                    Ok(resp_json) => ok_str(resp_json),
                    Err(e) => err_str(e),
                }
            }),
        );
        let _ = globals.set(
            "__host_http_request",
            Function::new(ctx.clone(), |req_json: String| {
                match crate::qjs_net::http_request_json(&req_json) {
                    Ok(resp_json) => ok_str(resp_json),
                    Err(e) => err_str(e),
                }
            }),
        );

        let args_json =
            serde_json::to_string(&parsed.script_args).unwrap_or_else(|_| "[]".to_string());
        let _ = globals.set("__host_args_json", args_json);
        let _ = globals.set("STDIN", stdin_str);

        if let Err(e) = ctx.eval::<(), _>(BOOTSTRAP_JS).catch(&ctx) {
            if let Ok(mut b) = stderr_buf.lock() {
                b.extend_from_slice(format!("qjs bootstrap error: {}\n", e).as_bytes());
            }
            return 1;
        }
        if let Err(e) = ctx
            .eval::<(), _>(
                "globalThis.ARGS = JSON.parse(__host_args_json); delete globalThis.__host_args_json;",
            )
            .catch(&ctx)
        {
            if let Ok(mut b) = stderr_buf.lock() {
                b.extend_from_slice(format!("qjs args init error: {}\n", e).as_bytes());
            }
            return 1;
        }

        let eval_res: Result<Value, _> = ctx.eval(script_code).catch(&ctx);
        if let Ok(slot) = exit_override.lock() {
            if let Some(code) = *slot {
                return code;
            }
        }
        match eval_res {
            Ok(val) => {
                if print_result {
                    let _ = globals.set("__dropbear_res", val);
                    let _ = ctx
                        .eval::<(), _>("print(__dropbear_fmt(__dropbear_res));")
                        .catch(&ctx);
                }
                if let Err(job_err) = ctx.drain_jobs() {
                    if let Ok(slot) = exit_override.lock() {
                        if let Some(code) = *slot {
                            return code;
                        }
                    }
                    if let Ok(mut b) = stderr_buf.lock() {
                        b.extend_from_slice(
                            format!("qjs promise error: {}\n", job_err).as_bytes(),
                        );
                    }
                    return 1;
                }
                if let Ok(slot) = exit_override.lock() {
                    if let Some(code) = *slot {
                        return code;
                    }
                }
                0
            }
            Err(caught) => {
                if let Ok(mut b) = stderr_buf.lock() {
                    b.extend_from_slice(format!("qjs error: {}\n", caught).as_bytes());
                }
                1
            }
        }
    });

    let mut stdout = stdout_buf.lock().map(|v| v.clone()).unwrap_or_default();
    let mut stderr = if parsed.merge_stderr {
        Vec::new()
    } else {
        stderr_buf.lock().map(|v| v.clone()).unwrap_or_default()
    };
    if let Some(ref h) = hooks {
        if !stdout.is_empty() {
            if let Some(ref cb) = h.on_stdout {
                cb(&stdout);
                stdout.clear();
            }
        }
        if !stderr.is_empty() {
            let cb_opt = if parsed.merge_stderr { &h.on_stdout } else { &h.on_stderr };
            if let Some(ref cb) = cb_opt {
                cb(&stderr);
                stderr.clear();
            }
        }
    }
    QjsOutput {
        stdout,
        stderr,
        exit_code,
    }
}

pub fn run_qjs_cli(cli_args: &[String]) -> i32 {
    let parsed = match parse_qjs_args(cli_args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", e);
            return 2;
        }
    };
    let mut stdin_bytes = Vec::new();
    if parsed.read_stdin {
        use std::io::Read;
        let _ = std::io::stdin().read_to_end(&mut stdin_bytes);
    }
    let out = execute_qjs(&parsed, stdin_bytes, &HashMap::new());
    let _ = std::io::stdout().write_all(&out.stdout);
    let _ = std::io::stderr().write_all(&out.stderr);
    out.exit_code as i32
}


/// Rewrite top-level `let`/`const`/`var` bindings (at depth 0) to `globalThis.<name> =`
/// and wrap in an async IIFE so `cua_repl` supports top-level `await` AND persistent variables across calls.
pub fn wrap_persistent_repl_async(code: &str) -> String {
    // Split into top-level statements on `;` or `\n` when depth == 0 and outside quotes
    let mut stmts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut depth: i32 = 0;
    let mut quote: Option<char> = None;
    let mut chars = code.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == '\\' {
                if let Some(nx) = chars.next() {
                    cur.push(nx);
                }
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '{' | '(' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            '}' | ')' | ']' => {
                depth = (depth - 1).max(0);
                cur.push(ch);
            }
            ';' | '\n' if depth == 0 => {
                let t = cur.trim();
                if !t.is_empty() {
                    stmts.push(t.to_string());
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        stmts.push(cur.trim().to_string());
    }

    for stmt in &mut stmts {
        for kw in ["let ", "const ", "var "] {
            if let Some(rest) = stmt.strip_prefix(kw) {
                let ident_len = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
                    .count();
                if ident_len > 0 {
                    let after_ident = rest[ident_len..].trim_start();
                    if after_ident.starts_with('=') && !after_ident.starts_with("==") {
                        *stmt = format!("globalThis.{}{}", &rest[..ident_len], &rest[ident_len..]);
                        break;
                    }
                }
            }
        }
    }

    if let Some(last_idx) = stmts.iter().rposition(|s| !s.trim().is_empty() && !s.trim_start().starts_with("//")) {
        let t = stmts[last_idx].trim_start();
        let is_stmt = ["return ", "throw ", "if ", "if(", "for ", "for(", "while ", "while(", "switch ", "try ", "try{", "function ", "async function ", "class ", "}"]
            .iter()
            .any(|p| t.starts_with(p));
        if !is_stmt {
            stmts[last_idx] = format!("return ({});", t.trim_end_matches(';'));
        }
    }

    format!(
        "globalThis.__cuaObservations = []; globalThis.__cuaReplDone = false; globalThis.__cuaReplErr = null; globalThis.__cuaReplVal = undefined;\n(async () => {{\n{}\n}})().then((v) => {{ globalThis.__cuaReplVal = v; globalThis.__cuaReplDone = true; }}, (e) => {{ globalThis.__cuaReplErr = (e && e.stack) ? String(e.stack) : String(e); globalThis.__cuaReplDone = true; }});",
        stmts.join(";\n")
    )
}

enum ReplMsg {
    Eval(String, std::sync::mpsc::Sender<Result<String, String>>),
    Reset(std::sync::mpsc::Sender<()>),
}

static CUA_REPL_TX: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<ReplMsg>>> = std::sync::OnceLock::new();

fn get_cua_repl_sender() -> std::sync::mpsc::Sender<ReplMsg> {
    let mtx = CUA_REPL_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<ReplMsg>();
        std::thread::spawn(move || {
            let make_rt = || -> Result<(Runtime, Context, Arc<Mutex<Vec<u8>>>, Arc<Mutex<Vec<u8>>>), String> {
                let rt = Runtime::new().map_err(|e| e.to_string())?;
                rt.set_memory_limit(256 * 1024 * 1024);
                let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
                let out_b = Arc::new(Mutex::new(Vec::<u8>::new()));
                let err_b = Arc::new(Mutex::new(Vec::<u8>::new()));
                let out_c = out_b.clone();
                let err_c = err_b.clone();
                ctx.with(|c| -> Result<(), String> {
                    let g = c.globals();
                    let o1 = out_c.clone();
                    let _ = g.set("__host_write_stdout", Function::new(c.clone(), move |s: String| {
                        if let Ok(mut b) = o1.lock() { b.extend_from_slice(s.as_bytes()); }
                    }));
                    let e1 = err_c.clone();
                    let _ = g.set("__host_write_stderr", Function::new(c.clone(), move |s: String| {
                        if let Ok(mut b) = e1.lock() { b.extend_from_slice(s.as_bytes()); }
                    }));
                    let _ = g.set("__host_exit", Function::new(c.clone(), |_code: i32| {}));
                    let _ = g.set("__host_cua_json", Function::new(c.clone(), |req_s: String| {
                        match crate::cua::dispatch_cua_json(&req_s) {
                            Ok(j) => ok_str(j),
                            Err(e) => err_str(e),
                        }
                    }));
                    let _ = g.set("__host_http_request", Function::new(c.clone(), |req_s: String| {
                        match crate::qjs_net::http_request_json(&req_s) {
                            Ok(j) => ok_str(j),
                            Err(e) => err_str(e),
                        }
                    }));
                    let _ = g.set("__host_args_json", "[]".to_string());
                    let _ = g.set("STDIN", String::new());
                    c.eval::<(), _>(BOOTSTRAP_JS).catch(&c).map_err(|e| format!("{}", e))?;
                    Ok(())
                })?;
                Ok((rt, ctx, out_b, err_b))
            };
            let mut state = make_rt().ok();
            while let Ok(msg) = rx.recv() {
                match msg {
                    ReplMsg::Reset(ack) => {
                        state = make_rt().ok();
                        let _ = ack.send(());
                    }
                    ReplMsg::Eval(code, reply) => {
                        if state.is_none() {
                            state = make_rt().ok();
                        }
                        let Some((_, ref ctx, ref out_b, ref err_b)) = state else {
                            let _ = reply.send(Err("failed to initialize persistent CUA QJS runtime".to_string()));
                            continue;
                        };
                        if let Ok(mut b) = out_b.lock() { b.clear(); }
                        if let Ok(mut b) = err_b.lock() { b.clear(); }
                        let wrapped = wrap_persistent_repl_async(&code);
                        let res = ctx.with(|c| -> Result<String, String> {
                            c.eval::<(), _>(wrapped.as_bytes()).catch(&c).map_err(|e| format!("{}", e))?;
                            let _ = c.drain_jobs();
                            let err_opt: Option<String> = c.globals().get("__cuaReplErr").ok().flatten();
                            if let Some(err_msg) = err_opt {
                                return Err(err_msg);
                            }
                            let summary: String = c.eval(
                                "JSON.stringify({ value: (globalThis.__cuaReplVal === undefined ? null : __dropbear_fmt(globalThis.__cuaReplVal)), observations: globalThis.__cuaObservations || [] })"
                            ).catch(&c).map_err(|e| format!("{}", e))?;
                            Ok(summary)
                        });
                        let stdout_str = out_b.lock().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                        let stderr_str = err_b.lock().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                        match res {
                            Ok(sum_str) => {
                                let parsed: serde_json::Value = serde_json::from_str(&sum_str).unwrap_or_else(|_| json!({}));
                                let out_json = json!({
                                    "ok": true,
                                    "stdout": stdout_str,
                                    "stderr": stderr_str,
                                    "result": parsed.get("value").cloned().unwrap_or(serde_json::Value::Null),
                                    "observations": parsed.get("observations").cloned().unwrap_or_else(|| json!([])),
                                });
                                let _ = reply.send(Ok(out_json.to_string()));
                            }
                            Err(e) => {
                                let _ = reply.send(Err(format!("{}{}", e, if stderr_str.is_empty() { String::new() } else { format!("\n{}", stderr_str) })));
                            }
                        }
                    }
                }
            }
        });
        Mutex::new(tx)
    });
    mtx.lock().unwrap().clone()
}

pub fn eval_cua_repl_persistent(code: &str, reset: bool) -> Result<String, String> {
    let tx = get_cua_repl_sender();
    if reset {
        let (atx, arx) = std::sync::mpsc::channel();
        let _ = tx.send(ReplMsg::Reset(atx));
        let _ = arx.recv();
    }
    if code.trim().is_empty() {
        return Ok(json!({ "ok": true, "reset": reset }).to_string());
    }
    let (rtx, rrx) = std::sync::mpsc::channel();
    tx.send(ReplMsg::Eval(code.to_string(), rtx))
        .map_err(|_| "CUA REPL worker thread stopped".to_string())?;
    rrx.recv()
        .map_err(|_| "CUA REPL worker thread dropped response".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_qjs_eval_and_print() {
        let args = vec!["-e".to_string(), "print('hello', 1 + 2, {ok:true});".to_string()];
        let parsed = parse_qjs_args(&args).unwrap();
        let out = execute_qjs(&parsed, Vec::new(), &HashMap::new());
        assert_eq!(out.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), r#"hello 3 {"ok":true}"#);

        let pargs = vec!["-p".to_string(), "hash.sha256('abc')".to_string()];
        let pp = parse_qjs_args(&pargs).unwrap();
        let pout = execute_qjs(&pp, Vec::new(), &HashMap::new());
        assert_eq!(pout.exit_code, 0);
        assert_eq!(
            String::from_utf8_lossy(&pout.stdout).trim(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // -v lowercase version compatibility
        let vparsed = parse_qjs_args(&["-v".to_string()]).unwrap();
        assert!(vparsed.show_version);
        let vout = execute_qjs(&vparsed, Vec::new(), &HashMap::new());
        assert_eq!(vout.exit_code, 0);
        assert!(String::from_utf8_lossy(&vout.stdout).contains("QuickJS-NG"));
    }

    #[test]
    fn test_qjs_stdin_and_fs_env() {
        let dir = env::temp_dir().join(format!("db-qjs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let script = format!(
            "const d = {d:?}; fs.mkdir(d); const f = d + '/a.txt'; fs.write(f, '中文123'); \
             const st = fs.stat(f); print(fs.read(f) + '|' + st.is_file + '|' + env.get('TEST_QJS_K') + '|' + ARGS[0]); \
             fs.rm(d);",
            d = dir.to_string_lossy()
        );
        let parsed = parse_qjs_args(&["-".to_string(), "arg0".to_string()]).unwrap();
        let mut extra = HashMap::new();
        extra.insert("TEST_QJS_K".to_string(), "val99".to_string());
        let out = execute_qjs(&parsed, script.into_bytes(), &extra);
        assert_eq!(out.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "中文123|true|val99|arg0");
    }

    #[test]
    fn test_qjs_cwd_and_large_inline_over_8kb() {
        let dir = env::temp_dir().join(format!("db-qjs-cwd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let pad = "X".repeat(16000);
        let code = format!(
            "fs.write('rel.txt', '{}'); console.error('E'); print(fs.read('rel.txt').length + '|' + env.cwd());",
            pad
        );
        let args = vec![
            "-C".to_string(),
            dir.to_string_lossy().into_owned(),
            "-e".to_string(),
            code,
        ];
        let mut parsed = parse_qjs_args(&args).unwrap();
        parsed.merge_stderr = true;
        let out = execute_qjs(&parsed, Vec::new(), &HashMap::new());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(out.exit_code, 0);
        assert!(out.stderr.is_empty());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("E\n16000|"), "unexpected output: {}", text);
    }

    #[test]
    fn test_qjs_exit_bytes_json_copy_rename_base64() {
        let dir = env::temp_dir().join(format!("db-qjs-ext-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let code = r#"
            const raw = new Uint8Array([0, 1, 2, 255, 128, 65]);
            fs.writeBytes('a.bin', raw);
            fs.copy('a.bin', 'b.bin');
            fs.writeBytes('c.bin', new Uint8Array([9]));
            fs.rename('b.bin', 'c.bin');
            const back = fs.readBytes('c.bin');
            if (back.length !== 6 || back[3] !== 255 || back[5] !== 65) exit(11);

            fs.writeJson('cfg.json', { name: '中文', arr: [1, 2] });
            const obj = fs.readJson('cfg.json');
            const b64 = base64.encode('你好世界!');
            const txt = base64.decodeText(b64);
            const rawB64 = b64encode(raw);
            const rawDec = b64decode(rawB64);
            print(obj.name + '|' + txt + '|' + rawDec.length + '|' + rawDec[3]);
            exit(42);
            print('SHOULD_NOT_PRINT');
        "#;
        let args = vec![
            "-C".to_string(),
            dir.to_string_lossy().into_owned(),
            "-e".to_string(),
            code.to_string(),
        ];
        let parsed = parse_qjs_args(&args).unwrap();
        let out = execute_qjs(&parsed, Vec::new(), &HashMap::new());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(out.exit_code, 42, "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stderr.is_empty(), "expected clean exit without stderr, got: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "中文|你好世界!|6|255");
    }

    #[test]
    fn test_qjs_promise_microtasks_drained() {
        let args = vec![
            "-e".to_string(),
            "Promise.resolve(21).then(v => v * 2).then(v => print('PROMISE=' + v));".to_string(),
        ];
        let parsed = parse_qjs_args(&args).unwrap();
        let out = execute_qjs(&parsed, Vec::new(), &HashMap::new());
        assert_eq!(out.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "PROMISE=42");
    }

    #[test]
    fn test_qjs_net_tcp_udp_and_http() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, UdpSocket};

        let loop_ip = "127.0.0.1";
        let tcp_srv = TcpListener::bind((loop_ip, 0)).unwrap();
        let tcp_port = tcp_srv.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = tcp_srv.accept() {
                    let mut buf = Vec::new();
                    let _ = stream.read_to_end(&mut buf);
                    if !buf.is_empty() {
                        let _ = stream.write_all(b"ECHO:");
                        let _ = stream.write_all(&buf);
                    }
                }
            }
        });

        let udp_srv = UdpSocket::bind((loop_ip, 0)).unwrap();
        let udp_port = udp_srv.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            if let Ok((n, from)) = udp_srv.recv_from(&mut buf) {
                let mut reply = b"UDP:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = udp_srv.send_to(&reply, from);
            }
        });

        let http_srv = TcpListener::bind((loop_ip, 0)).unwrap();
        let http_port = http_srv.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = http_srv.accept() {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.starts_with("POST ") {
                        r#"{"method":"POST","ok":true}"#
                    } else {
                        r#"{"method":"GET","msg":"你好HTTP"}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Test: qjs\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });

        let base_url = format!("{}://{}:{}", "http", loop_ip, http_port);
        let code = format!(
            r#"
            const ips = net.resolve('{ip}');
            const pingOk = net.tcpPing('{ip}', {tcp_port}, 2000);
            const tcpRes = net.tcpRequest('{ip}', {tcp_port}, 'hello_tcp');
            const udpRes = net.udpSend('{ip}', {udp_port}, 'hello_udp');
            const g = http.get('{base}/hello');
            const p = http.post('{base}/submit', {{ a: 1 }});
            print([
                ips[0],
                pingOk,
                tcpRes,
                udpRes.text,
                g.status,
                g.headers['x-test'],
                g.json().msg,
                p.status,
                p.json().method
            ].join('|'));
            "#,
            ip = loop_ip,
            tcp_port = tcp_port,
            udp_port = udp_port,
            base = base_url
        );
        let parsed = parse_qjs_args(&["-e".to_string(), code]).unwrap();
        let out = execute_qjs(&parsed, Vec::new(), &HashMap::new());
        assert_eq!(out.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "127.0.0.1|true|ECHO:hello_tcp|UDP:hello_udp|200|qjs|你好HTTP|200|POST"
        );
    }
    #[test]
    fn test_persistent_cua_repl_multiturn_await() {
        let r1 = eval_cua_repl_persistent("let counter = await Promise.resolve(40); const target = cua.computer.target; counter + 2", true).unwrap();
        let v1: serde_json::Value = serde_json::from_str(&r1).unwrap();
        assert_eq!(v1["ok"], true);
        assert_eq!(v1["result"], "42");
        let r2 = eval_cua_repl_persistent("counter += 8; `${target}:${counter}`", false).unwrap();
        let v2: serde_json::Value = serde_json::from_str(&r2).unwrap();
        assert_eq!(v2["result"], "windows:48");
    }
}