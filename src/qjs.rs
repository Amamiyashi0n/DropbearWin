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

static CUA_REPL_TARGET: std::sync::OnceLock<Mutex<(Option<u32>, Option<String>)>> = std::sync::OnceLock::new();
fn cua_target_cell() -> &'static Mutex<(Option<u32>, Option<String>)> {
    CUA_REPL_TARGET.get_or_init(|| {
        let env_sid = env::var("CUA_SESSION").ok().and_then(|s| s.trim().parse::<u32>().ok());
        let env_user = env::var("CUA_USER").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Mutex::new((env_sid, env_user))
    })
}
pub fn set_cua_repl_target(session_id: Option<u32>, user: Option<String>) {
    if let Ok(mut guard) = cua_target_cell().lock() {
        if session_id.is_some() { guard.0 = session_id; }
        if let Some(u) = user.filter(|s| !s.trim().is_empty()) { guard.1 = Some(u); }
    }
}
pub fn get_cua_repl_target() -> (Option<u32>, Option<String>) {
    cua_target_cell().lock().map(|g| g.clone()).unwrap_or((None, None))
}
fn dispatch_cua_json_with_target(req_json: &str) -> Result<String, String> {
    let mut val: serde_json::Value = serde_json::from_str(req_json).map_err(|e| format!("invalid cua request JSON: {}", e))?;
    if let Some(obj) = val.as_object_mut() {
        if !obj.contains_key("sessionId") && !obj.contains_key("user") {
            let (def_sid, def_user) = get_cua_repl_target();
            if let Some(sid) = def_sid { obj.insert("sessionId".to_string(), json!(sid)); }
            else if let Some(u) = def_user { obj.insert("user".to_string(), json!(u)); }
        }
    }
    let out = crate::cua::dispatch_cua_value(&val)?;
    serde_json::to_string(&out).map_err(|e| format!("json serialize error: {}", e))
}
fn now_ms_f64() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

pub struct QjsOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplContentBlock {
    Text(String),
    Image { data_b64: String, mime_type: String },
}

#[derive(Debug, Clone)]
pub struct CuaReplOutcome {
    pub content: Vec<ReplContentBlock>,
    pub stdout: String,
    pub stderr: String,
    pub value: Option<String>,
    pub observations: serde_json::Value,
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
  fs:     read/readFile(p), write/writeFile(p,s|bytes), writeAtomic(p,s|bytes), append/appendFile(p,s), readBytes(p), writeBytes(p,b), readJson(p), writeJson(p,v,indent?), copy(s,d), rename(s,d), exists(p), ls/readdir(p?), stat(p), mkdir(p), rm/remove/unlink(p)\n\
  proc:   exec(file,args?,{cwd,env,stdin,user,session,active,elevated,timeoutMs,stdoutPath,stderrPath}), spawn(file,args?,opts?), sessions()\n\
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

  function _toUint8(input) {
    if (input instanceof Uint8Array) return input;
    if (ArrayBuffer.isView(input)) return new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    if (input instanceof ArrayBuffer) return new Uint8Array(input);
    return new Uint8Array(input);
  }

  function _detectImageMime(bytes, hintPath) {
    const u = _toUint8(bytes);
    if (u.length >= 4 && u[0] === 0x89 && u[1] === 0x50 && u[2] === 0x4E && u[3] === 0x47) return 'image/png';
    if (u.length >= 3 && u[0] === 0xFF && u[1] === 0xD8 && u[2] === 0xFF) return 'image/jpeg';
    if (u.length >= 12 && u[0] === 0x52 && u[1] === 0x49 && u[2] === 0x46 && u[3] === 0x46 && u[8] === 0x57 && u[9] === 0x45 && u[10] === 0x42 && u[11] === 0x50) return 'image/webp';
    if (u.length >= 4 && u[0] === 0x47 && u[1] === 0x49 && u[2] === 0x46 && u[3] === 0x38) return 'image/gif';
    if (hintPath) {
      const low = String(hintPath).toLowerCase();
      if (low.endsWith('.jpg') || low.endsWith('.jpeg')) return 'image/jpeg';
      if (low.endsWith('.webp')) return 'image/webp';
      if (low.endsWith('.gif')) return 'image/gif';
    }
    return 'image/png';
  }

  function fmt(v) {
    if (typeof v === 'string') return v;
    if (v === null) return 'null';
    if (v === undefined) return 'undefined';
    if (v instanceof Uint8Array) return 'Uint8Array(' + v.length + ')';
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

  let _nextTimerId = 1;
  const _timers = new Map();
  globalThis.setTimeout = function (cb, delay) {
    if (typeof cb !== 'function') throw new TypeError('setTimeout callback must be a function');
    const id = _nextTimerId++;
    const ms = Math.max(0, Number(delay) || 0);
    const args = [];
    for (let i = 2; i < arguments.length; i++) args.push(arguments[i]);
    _timers.set(id, { id, due: __host_now_ms() + ms, cb, args, interval: null });
    return id;
  };
  globalThis.clearTimeout = function (id) { _timers.delete(Number(id)); };
  globalThis.setInterval = function (cb, delay) {
    if (typeof cb !== 'function') throw new TypeError('setInterval callback must be a function');
    const id = _nextTimerId++;
    const ms = Math.max(1, Number(delay) || 1);
    const args = [];
    for (let i = 2; i < arguments.length; i++) args.push(arguments[i]);
    _timers.set(id, { id, due: __host_now_ms() + ms, cb, args, interval: ms });
    return id;
  };
  globalThis.clearInterval = globalThis.clearTimeout;
  globalThis.queueMicrotask = function (cb) { Promise.resolve().then(cb); };
  globalThis.__pumpTimers = function () {
    if (_timers.size === 0) return -1;
    const now = __host_now_ms();
    let earliest = null;
    for (const t of _timers.values()) { if (!earliest || t.due < earliest.due) earliest = t; }
    if (!earliest) return -1;
    if (earliest.due <= now) {
      if (earliest.interval !== null) earliest.due = now + earliest.interval;
      else _timers.delete(earliest.id);
      earliest.cb.apply(globalThis, earliest.args);
      return 0;
    }
    return Math.min(50, Math.ceil(earliest.due - now));
  };
  globalThis.__inCuaRepl = false;
  globalThis.__cuaEmittedBlocks = [];
  globalThis.__cuaObservations = [];
  globalThis.__cuaSuppressReturnEcho = false;
  globalThis.__cuaBootstrapped = false;
  globalThis.__cuaShownDocs = [];
  globalThis.__cuaShownBrowserIds = {};
  globalThis.__cuaNodeModuleDirs = [];
  globalThis.__cuaModuleCache = {};
  globalThis.require = function (spec) {
    const id = String(spec || '');
    const clean = id.startsWith('node:') ? id.slice(5) : id;
    if (clean === 'fs') return globalThis.fs;
    if (clean === 'proc') return globalThis.proc;
    if (clean === 'path') return globalThis.path;
    if (clean === 'http' || clean === 'https') return globalThis.http;
    const bs = String.fromCharCode(92);
    const dirs = Array.isArray(globalThis.__cuaNodeModuleDirs) ? globalThis.__cuaNodeModuleDirs : [];
    for (let i = 0; i < dirs.length; i++) {
      let base = String(dirs[i]).split(bs).join('/');
      while (base.endsWith('/')) base = base.slice(0, -1);
      const candidates = [base + '/' + id, base + '/' + id + '.js', base + '/' + id + '/index.js'];
      const pkgJson = base + '/' + id + '/package.json';
      if (globalThis.fs.exists(pkgJson)) {
        try {
          const pj = globalThis.fs.readJson(pkgJson);
          if (pj && typeof pj.main === 'string') candidates.unshift(base + '/' + id + '/' + pj.main);
        } catch (_) {}
      }
      for (let j = 0; j < candidates.length; j++) {
        const fp = candidates[j];
        if (globalThis.fs.exists(fp) && globalThis.fs.stat(fp).is_file) {
          if (globalThis.__cuaModuleCache[fp]) return globalThis.__cuaModuleCache[fp].exports;
          const mod = { exports: {} };
          globalThis.__cuaModuleCache[fp] = mod;
          const code = globalThis.fs.read(fp);
          const fn = new Function('exports', 'require', 'module', '__filename', '__dirname', code);
          const norm = fp.split(bs).join('/');
          const slash = norm.lastIndexOf('/');
          fn(mod.exports, globalThis.require, mod, fp, slash >= 0 ? norm.slice(0, slash) : base);
          return mod.exports;
        }
      }
    }
    throw new Error("Cannot find module '" + id + "'");
  };

  function _pushTextBlock(text, isAutoObs) {
    if (Array.isArray(globalThis.__cuaEmittedBlocks)) {
      globalThis.__cuaEmittedBlocks.push({ type: 'text', text: String(text) });
    }
    if (isAutoObs) globalThis.__cuaSuppressReturnEcho = true;
  }

  function _pushImageBlock(b64Data, mimeType, isAutoObs) {
    const clean = String(b64Data || '').replace(/\s+/g, '');
    if (clean.length > 0 && Array.isArray(globalThis.__cuaEmittedBlocks)) {
      globalThis.__cuaEmittedBlocks.push({
        type: 'image',
        data: clean,
        mimeType: mimeType || 'image/png',
      });
    }
    if (isAutoObs) globalThis.__cuaSuppressReturnEcho = true;
  }

  globalThis.print = function () {
    let out = [];
    for (let i = 0; i < arguments.length; i++) out.push(fmt(arguments[i]));
    const line = out.join(' ');
    if (globalThis.__inCuaRepl) _pushTextBlock(line, false);
    __host_stdout(line + '\n');
  };
  globalThis.console = {
    log: globalThis.print,
    info: globalThis.print,
    warn: function () {
      let out = [];
      for (let i = 0; i < arguments.length; i++) out.push(fmt(arguments[i]));
      const line = out.join(' ');
      if (globalThis.__inCuaRepl) _pushTextBlock('[warn] ' + line, false);
      __host_stderr(line + '\n');
    },
    error: function () {
      let out = [];
      for (let i = 0; i < arguments.length; i++) out.push(fmt(arguments[i]));
      const line = out.join(' ');
      if (globalThis.__inCuaRepl) _pushTextBlock('[error] ' + line, false);
      __host_stderr(line + '\n');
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

  const _fsRead = (p) => __host_unwrap(__host_fs_read(String(p)));
  const _fsWrite = (p, s) => { __host_unwrap(__host_fs_write(String(p), String(s))); };
  const _fsAppend = (p, s) => { __host_unwrap(__host_fs_append(String(p), String(s))); };
  const _fsReadBytes = (p) => _b64ToBytes(__host_unwrap(__host_fs_read_bytes(String(p))));
  const _fsWriteBytes = (p, data) => {
    const b64 = (typeof data === 'string') ? __host_b64_encode_str(data) : _bytesToB64(data);
    __host_unwrap(__host_fs_write_bytes(String(p), b64));
  };
  const _fsWriteAtomic = (p, data) => {
    const b64 = (typeof data === 'string') ? __host_b64_encode_str(data) : _bytesToB64(data);
    __host_unwrap(__host_fs_write_atomic(String(p), b64));
  };
  const _fsWriteAny = (p, data) => {
    if (data instanceof Uint8Array || ArrayBuffer.isView(data) || data instanceof ArrayBuffer) {
      _fsWriteBytes(p, data);
    } else {
      _fsWrite(p, data);
    }
  };
  const _fsLs = (p) => JSON.parse(__host_unwrap(__host_fs_ls(p === undefined ? '.' : String(p))));
  const _fsRm = (p) => { __host_unwrap(__host_fs_rm(String(p))); };
  globalThis.fs = {
    read: _fsRead,
    readFile: _fsRead,
    write: _fsWrite,
    writeFile: _fsWriteAny,
    writeAtomic: _fsWriteAtomic,
    append: _fsAppend,
    appendFile: _fsAppend,
    readBytes: _fsReadBytes,
    writeBytes: _fsWriteBytes,
    readJson: (p) => JSON.parse(_fsRead(p)),
    writeJson: (p, v, indent) => {
      const ind = indent === undefined ? 2 : indent;
      _fsWrite(p, JSON.stringify(v, null, ind) + '\n');
    },
    copy: (src, dst) => { __host_unwrap(__host_fs_copy(String(src), String(dst))); },
    rename: (src, dst) => { __host_unwrap(__host_fs_rename(String(src), String(dst))); },
    exists: (p) => __host_fs_exists(String(p)),
    ls: _fsLs,
    readdir: _fsLs,
    stat: (p) => JSON.parse(__host_unwrap(__host_fs_stat(String(p)))),
    mkdir: (p) => { __host_unwrap(__host_fs_mkdir(String(p))); },
    rm: _fsRm,
    remove: _fsRm,
    unlink: _fsRm,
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
  function _runProc(file, args = [], o = {}, defaultBg) {
    if (typeof file !== 'string' || !Array.isArray(args)) {
      throw new TypeError('proc requires a file string and an args array');
    }
    const req = {
      file,
      args: args.map(String),
      cwd: o.cwd ?? null,
      env: o.env ?? {},
      stdinB64: o.stdin == null ? "" : _toB64Payload(o.stdin),
      user: o.user ?? null,
      session: o.session ?? null,
      active: o.active ?? false,
      elevated: o.elevated ?? false,
      inSession: o.inSession ?? false,
      bg: o.bg ?? defaultBg,
      timeoutMs: o.timeoutMs ?? null,
      stdoutPath: o.stdoutPath ?? null,
      stderrPath: o.stderrPath ?? null,
    };
    const raw = JSON.parse(__host_unwrap(__host_proc_run(JSON.stringify(req))));
    return {
      ok: raw.ok,
      detached: raw.detached,
      pid: raw.pid,
      exitCode: raw.exit_code,
      exit_code: raw.exit_code,
      timedOut: raw.timedOut,
      stdout: raw.stdout,
      stderr: raw.stderr,
      stdoutBytes: _b64ToBytes(raw.stdoutB64),
      stderrBytes: _b64ToBytes(raw.stderrB64),
    };
  }
  globalThis.proc = {
    exec: (file, args, opts) => _runProc(file, args, opts, false),
    spawn: (file, args, opts) => _runProc(file, args, opts, true),
    sessions: () => JSON.parse(__host_unwrap(__host_proc_sessions())),
  };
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

  // === Full-Equivalent nodeRepl API (nodeRepl.env, nodeRepl.write, nodeRepl.emitImage) ===
  const _envSnapshot = Object.freeze(globalThis.env.all());
  globalThis.nodeRepl = {
    env: _envSnapshot,
    write: function () {
      const parts = [];
      for (let i = 0; i < arguments.length; i++) parts.push(fmt(arguments[i]));
      const txt = parts.join(' ');
      _pushTextBlock(txt, false);
      __host_stdout(txt + '\n');
    },
    async emitImage(img) {
      if (img === undefined || img === null) {
        throw new Error('nodeRepl.emitImage requires an image input');
      }
      if (typeof img === 'string') {
        const m = /^data:(image\/[a-zA-Z0-9.+-]+);base64,([\s\S]+)$/.exec(img.trim());
        if (m) {
          _pushImageBlock(m[2], m[1], true);
          return;
        }
        let filePath = img.trim();
        if (filePath.startsWith('file:///')) {
          filePath = filePath.slice(8);
          if (!/^[a-zA-Z]:/.test(filePath)) filePath = '/' + filePath;
        } else if (filePath.startsWith('file://')) {
          filePath = filePath.slice(7);
        }
        const bytes = globalThis.fs.readBytes(filePath);
        const mime = _detectImageMime(bytes, filePath);
        _pushImageBlock(_bytesToB64(bytes), mime, true);
        return;
      }
      if (img instanceof Uint8Array || ArrayBuffer.isView(img) || img instanceof ArrayBuffer) {
        const u = _toUint8(img);
        _pushImageBlock(_bytesToB64(u), _detectImageMime(u), true);
        return;
      }
      if (typeof img === 'object') {
        if (typeof img.data === 'string') {
          _pushImageBlock(img.data, img.mimeType || 'image/png', true);
          return;
        }
        if (img.bytes) {
          const u = _toUint8(img.bytes);
          _pushImageBlock(_bytesToB64(u), img.mimeType || _detectImageMime(u), true);
          return;
        }
      }
      throw new Error('Unsupported nodeRepl.emitImage input (expected Uint8Array, data URL, file path, or { bytes, mimeType })');
    },
  };

  // === Clean-room Full-Equivalent CUA JavaScript SDK (pure-Rust host bridge) ===
  function _enabledSurfaces() {
    const raw = (typeof globalThis.__cuaSurfacesOverride === 'string')
      ? globalThis.__cuaSurfacesOverride
      : (globalThis.env.get('CUA_REPL_ENABLED_SURFACES') || 'browser,computer');
    const set = {};
    for (const part of String(raw).split(',')) {
      const k = part.trim().toLowerCase();
      if (k) set[k] = true;
    }
    return set;
  }
  function _requireComputer() {
    if (!_enabledSurfaces().computer) {
      throw new Error('computer surface is disabled by CUA_REPL_ENABLED_SURFACES');
    }
  }
  function _requireBrowser() {
    if (!_enabledSurfaces().browser) {
      throw new Error('browser surface is disabled by CUA_REPL_ENABLED_SURFACES');
    }
  }
  function _buildInitialDocs() {
    const s = _enabledSurfaces();
    const sections = [];
    const banner = globalThis.env.get('NODE_REPL_JS_BANNER');
    if (banner) sections.push(banner);
    sections.push('## CUA Persistent JavaScript REPL (Windows Pure-Rust)');
    if (s.computer) {
      sections.push(
        '### Windows Desktop (`computer`)\n' +
        '- Inventory & binding: `await cua.getState()`, `await cua.listApps()`, `await cua.listWindows()`, `await cua.getApp({ windowId })` or `await cua.getApp("App Name")`, `await cua.computer.launch_app({ app })`.\n' +
        '- Observation: Windows always returns full AX trees via `await app.getAXState()`. `await app.getScreenshot()` returns `Uint8Array` for 1 region or `ScreenshotRegion[]` (`{ id, zIndex, bytes }`) when popups/menus are open (never pass `{ emit: false }` on Windows screenshots). `await app.getAXStateAndScreenshot()` returns `{ state, screenshot }` (1 region) or `{ state, screenshots }` (>1 regions).\n' +
        '- Actions: `await app.click(idx | [x, y], { mouseButton?, clickCount?, screenshotId? })` (pass `screenshotId` when >1 screenshot regions are active), `await app.drag([x0, y0], [x1, y1], { screenshotId? })`, `await app.scroll([x, y], dir, { pixels, screenshotId? })`, `await app.paste(text, { format?: "text" })`, `await app.pressKey(xdotoolCombo)`, `await app.typeText(text, idx?)`, `await app.setValue(idx, value)`, `await app.performSecondaryAction(idx, exposedAction)` (`selectText` is unavailable on Windows native apps).'
      );
    }
    if (s.browser) {
      sections.push(
        '### Browser (`browser`)\n' +
        '- Discovery: `await cua.listBrowsers()`, `await cua.getBrowser({ id?, url? })` (aliases: `"cdp"`, `"chrome"`, `"edge"`, `"brave"`, `"iab"`, `"dot"`), `await cua.listTabs({ browser? })`, `await cua.createBrowserTab(browserId, url?)`, `await cua.getTab(tabId | { url } | { mention }, { browser })` (`{ url }` requires `browser` and exact 1 match).'
      );
    }
    sections.push('- Utilities: `nodeRepl.env`, `nodeRepl.write(...)`, `await nodeRepl.emitImage(img)`, `await cua.rewriteDocumentation()`.');
    return sections.join('\n\n');
  }

  globalThis.__ensureCuaReplBootstrap = function () {
    if (!globalThis.__cuaBootstrapped) {
      globalThis.__cuaBootstrapped = true;
      const doc = _buildInitialDocs();
      globalThis.__cuaShownDocs.push(doc);
      _pushTextBlock(doc, false);
    }
  };

  function _cuaCall(req) {
    if (typeof globalThis.__cuaTransportOverride === 'function') {
      return globalThis.__cuaTransportOverride(req);
    }
    const raw = __host_unwrap(__host_cua_json(JSON.stringify(req)));
    return JSON.parse(raw);
  }

  function _emitObs(kind, payload) {
    if (Array.isArray(globalThis.__cuaObservations)) {
      globalThis.__cuaObservations.push(Object.assign({ kind }, payload));
    }
  }

  function _normalizeSortedRegions(arr) {
    const copy = (arr || []).slice().sort((a, b) => Number(a.zIndex || 0) - Number(b.zIndex || 0));
    return copy.map((r) => {
      const b64 = String(r.base64 || r.base64_png || r.base64_jpeg || '');
      const mime = String(r.mime_type || (r.base64_jpeg ? 'image/jpeg' : 'image/png'));
      return {
        rawB64: b64,
        mimeType: mime,
        region: {
          id: String(r.id || ''),
          zIndex: Number(r.zIndex || 0),
          bytes: b64 ? _b64ToBytes(b64) : new Uint8Array(0),
          originX: r.originX,
          originY: r.originY,
          width: r.width,
          height: r.height,
          path: r.path,
        },
      };
    });
  }

  function _emitWindowsRegions(mapped) {
    for (const item of mapped) {
      if (item.rawB64) {
        _pushImageBlock(item.rawB64, item.mimeType || 'image/png', true);
      }
      _pushTextBlock(
        'screenshotId: ' + item.region.id + ' (zIndex=' + item.region.zIndex +
        (item.region.width ? ', ' + item.region.width + 'x' + item.region.height : '') + ')',
        true
      );
    }
  }

  function _makeApp(meta) {
    const winId = meta.windowId;
    return {
      windowId: winId,
      app: meta.app,
      title: meta.title,
      async getAXState(opts) {
        _requireComputer();
        const res = _cuaCall({ action: 'getAXState', windowId: winId, disableDiffing: true });
        if (!opts || opts.emit !== false) {
          _pushTextBlock(res.state, true);
          _emitObs('ax', { windowId: winId, state: res.state });
        }
        return res.state;
      },
      async getScreenshot(opts) {
        _requireComputer();
        if (opts && opts.emit === false) {
          throw new Error('Windows screenshot methods always display images and reject emit: false before capture');
        }
        const res = _cuaCall({ action: 'getScreenshot', windowId: winId, base64: true });
        const mapped = _normalizeSortedRegions(res.screenshots);
        _emitWindowsRegions(mapped);
        const regs = mapped.map((m) => m.region);
        _emitObs('screenshot', { windowId: winId, regions: regs.map((x) => ({ id: x.id, zIndex: x.zIndex, width: x.width, height: x.height, path: x.path })) });
        return regs.length === 1 ? regs[0].bytes : regs;
      },
      async getAXStateAndScreenshot(opts) {
        _requireComputer();
        if (opts && opts.emit === false) {
          throw new Error('Windows screenshot methods always display images and reject emit: false before capture');
        }
        const res = _cuaCall({ action: 'getAXStateAndScreenshot', windowId: winId, disableDiffing: true, base64: true });
        _pushTextBlock(res.state, true);
        const mapped = _normalizeSortedRegions(res.screenshots);
        _emitWindowsRegions(mapped);
        const regs = mapped.map((m) => m.region);
        _emitObs('ax_and_screenshot', { windowId: winId, state: res.state, regions: regs.map((x) => ({ id: x.id, zIndex: x.zIndex, path: x.path })) });
        return regs.length === 1
          ? { state: res.state, screenshot: regs[0].bytes }
          : { state: res.state, screenshots: regs };
      },
      async click(target, opts) {
        _requireComputer();
        if (opts && ('key' in opts || 'durationMs' in opts)) {
          throw new Error('Windows native apps reject key and durationMs options');
        }
        if (typeof target === 'number') {
          _cuaCall({ action: 'click', windowId: winId, elementIndex: target, mouseButton: opts && opts.mouseButton, clickCount: opts && opts.clickCount });
        } else if (Array.isArray(target) && target.length === 2) {
          _cuaCall({ action: 'click', windowId: winId, x: target[0], y: target[1], mouseButton: opts && opts.mouseButton, clickCount: opts && opts.clickCount, screenshotId: opts && opts.screenshotId });
        } else {
          throw new Error('click target must be elementIndex (number) or [x, y]');
        }
      },
      async drag(from, to, opts) {
        _requireComputer();
        _cuaCall({ action: 'drag', windowId: winId, from, to, screenshotId: opts && opts.screenshotId });
      },
      async scroll(target, direction, distance) {
        _requireComputer();
        if (!Array.isArray(target) || target.length !== 2 || typeof target[0] !== 'number' || typeof target[1] !== 'number') {
          throw new Error('Windows native app.scroll requires [x, y] coordinate target, not elementIndex');
        }
        if (!distance || typeof distance !== 'object' || typeof distance.pixels !== 'number' || !(distance.pixels > 0)) {
          throw new Error('Windows native app.scroll requires { pixels: number } with pixels > 0');
        }
        _cuaCall({
          action: 'scroll',
          windowId: winId,
          x: target[0],
          y: target[1],
          direction: String(direction),
          pixels: distance.pixels,
          screenshotId: distance.screenshotId,
        });
      },
      async paste(text, opts) {
        _requireComputer();
        const fmtOpt = (opts && opts.format !== undefined) ? String(opts.format) : 'text';
        if (fmtOpt !== 'text') {
          throw new Error("Windows native app.paste supports only format: 'text'");
        }
        _cuaCall({ action: 'paste', windowId: winId, text: String(text), format: 'text' });
      },
      async pressKey(key, opts) {
        _requireComputer();
        if (opts && 'durationMs' in opts) {
          throw new Error('Windows native apps reject durationMs option on pressKey');
        }
        _cuaCall({ action: 'pressKey', windowId: winId, key: String(key) });
      },
      async typeText(text, elementIndex) {
        _requireComputer();
        const req = { action: 'typeText', windowId: winId, text: String(text) };
        if (typeof elementIndex === 'number') req.elementIndex = elementIndex;
        _cuaCall(req);
      },
      async selectText() {
        throw new Error('selectText is unavailable on Windows native apps');
      },
      async setValue(elementIndex, value) {
        _requireComputer();
        _cuaCall({ action: 'setValue', windowId: winId, elementIndex, value: String(value) });
      },
      async performSecondaryAction(elementIndex, action) {
        _requireComputer();
        _cuaCall({ action: 'performSecondaryAction', windowId: winId, elementIndex, secondaryAction: String(action) });
      },
    };
  }

  function _makeTab(meta) {
    const tid = meta.id;
    const bid = meta.browserId;
    return {
      id: tid,
      browserId: bid,
      title: meta.title || '',
      url: meta.url || '',
      async getAXState(opts) {
        _requireBrowser();
        const res = _cuaCall({ action: 'tabOp', op: 'ax', tabId: tid, browserId: bid, disableDiffing: !!(opts && opts.disableDiffing) });
        if (!opts || opts.emit !== false) {
          _pushTextBlock(res.state, true);
          _emitObs('tab_ax', { tabId: tid, state: res.state });
        }
        return res.state;
      },
      async getScreenshot(opts) {
        _requireBrowser();
        const res = _cuaCall({ action: 'tabOp', op: 'screenshot', tabId: tid, browserId: bid, base64: true });
        const bytes = res.base64_png ? _b64ToBytes(res.base64_png) : new Uint8Array(0);
        if (!opts || opts.emit !== false) {
          if (res.base64_png) _pushImageBlock(res.base64_png, 'image/png', true);
          _emitObs('tab_screenshot', { tabId: tid, path: res.path });
        }
        return bytes;
      },
      async getAXStateAndScreenshot(opts) {
        _requireBrowser();
        const res = _cuaCall({ action: 'tabOp', op: 'ax_and_screenshot', tabId: tid, browserId: bid, disableDiffing: !!(opts && opts.disableDiffing) });
        const bytes = res.base64_png ? _b64ToBytes(res.base64_png) : new Uint8Array(0);
        if (!opts || opts.emit !== false) {
          _pushTextBlock(res.state, true);
          if (res.base64_png) _pushImageBlock(res.base64_png, 'image/png', true);
          _emitObs('tab_ax_and_screenshot', { tabId: tid, state: res.state, path: res.path });
        }
        return { state: res.state, screenshot: bytes };
      },
      async click(target, opts) {
        _requireBrowser();
        if (opts && opts.durationMs !== undefined) {
          const d = Number(opts.durationMs);
          if (!Number.isFinite(d) || d < 0 || d > 30000) {
            throw new Error('tab.click durationMs must be between 0 and 30000');
          }
        }
        const req = {
          action: 'tabOp',
          op: 'click',
          tabId: tid,
          browserId: bid,
          button: (opts && opts.mouseButton) || 'left',
          clickCount: (opts && opts.clickCount) || 1,
        };
        if (opts && opts.key !== undefined) req.key = String(opts.key);
        if (opts && opts.durationMs !== undefined) req.durationMs = Number(opts.durationMs);
        if (typeof target === 'number') req.elementIndex = target;
        else if (Array.isArray(target) && target.length === 2) { req.x = target[0]; req.y = target[1]; }
        else throw new Error('tab.click target must be elementIndex or [x, y]');
        _cuaCall(req);
      },
      async drag(from, to) {
        _requireBrowser();
        _cuaCall({ action: 'tabOp', op: 'drag', tabId: tid, browserId: bid, fromX: from[0], fromY: from[1], toX: to[0], toY: to[1] });
      },
      async scroll(target, direction, pages) {
        _requireBrowser();
        const pg = pages === undefined ? 1 : Number(pages);
        if (!Number.isFinite(pg) || pg <= 0) throw new Error('tab.scroll pages must be > 0');
        const req = { action: 'tabOp', op: 'scroll', tabId: tid, browserId: bid, direction: String(direction), pages: pg };
        if (typeof target === 'number') req.elementIndex = target;
        else if (Array.isArray(target) && target.length === 2) { req.x = target[0]; req.y = target[1]; }
        _cuaCall(req);
      },
      async paste(elementIndex, text, opts) {
        _requireBrowser();
        _cuaCall({ action: 'tabOp', op: 'paste', tabId: tid, browserId: bid, elementIndex, text: String(text), format: (opts && opts.format) || 'text' });
      },
      async pressKey(elementIndex, key) {
        _requireBrowser();
        _cuaCall({ action: 'tabOp', op: 'pressKey', tabId: tid, browserId: bid, elementIndex, key: String(key) });
      },
      async typeText(elementIndex, text) {
        _requireBrowser();
        _cuaCall({ action: 'tabOp', op: 'type', tabId: tid, browserId: bid, elementIndex, text: String(text) });
      },
      async setValue(elementIndex, value) {
        _requireBrowser();
        _cuaCall({ action: 'tabOp', op: 'setValue', tabId: tid, browserId: bid, elementIndex, value: String(value) });
      },
      async selectText(elementIndex, text, opts) {
        _requireBrowser();
        _cuaCall({
          action: 'tabOp',
          op: 'selectText',
          tabId: tid,
          browserId: bid,
          elementIndex,
          text: String(text),
          prefix: opts && opts.prefix,
          suffix: opts && opts.suffix,
          selectionType: (opts && opts.selectionType) || 'text',
        });
      },
      async performSecondaryAction(elementIndex, action) {
        _requireBrowser();
        _cuaCall({ action: 'tabOp', op: 'secondaryAction', tabId: tid, browserId: bid, elementIndex, action: String(action) });
      },
      async goto(url) { _requireBrowser(); _cuaCall({ action: 'tabOp', op: 'goto', tabId: tid, browserId: bid, url: String(url) }); },
      async back() { _requireBrowser(); _cuaCall({ action: 'tabOp', op: 'back', tabId: tid, browserId: bid }); },
      async forward() { _requireBrowser(); _cuaCall({ action: 'tabOp', op: 'forward', tabId: tid, browserId: bid }); },
      async reload() { _requireBrowser(); _cuaCall({ action: 'tabOp', op: 'reload', tabId: tid, browserId: bid }); },
      async close() { _requireBrowser(); _cuaCall({ action: 'tabOp', op: 'close', tabId: tid, browserId: bid }); },
      async markDeliverable() { _emitObs('deliverable', { tabId: tid }); },
      async markHandoff() { _emitObs('handoff', { tabId: tid }); },
    };
  }

  const cuaObj = {
    computer: {
      target: 'windows',
      async launch_app(input) {
        _requireComputer();
        if (!input || !input.app) throw new Error('launch_app requires { app }');
        _cuaCall({ action: 'launch_app', app: String(input.app) });
      },
    },
    async initialize(opts) {
      return await cuaObj.getState(opts);
    },
    async rewriteDocumentation() {
      if (globalThis.__cuaShownDocs.length === 0) {
        const doc = _buildInitialDocs();
        globalThis.__cuaBootstrapped = true;
        globalThis.__cuaShownDocs.push(doc);
      }
      for (const d of globalThis.__cuaShownDocs) {
        _pushTextBlock(d, true);
      }
      return globalThis.__cuaShownDocs.join('\n\n');
    },
    async getState(opts) {
      const s = _enabledSurfaces();
      const res = _cuaCall({ action: 'getState' });
      const out = {
        apps: s.computer ? (res.apps || []) : [],
        browsers: s.browser ? (res.browsers || []) : [],
      };
      if (!opts || opts.emit !== false) {
        _pushTextBlock(JSON.stringify(out, null, 2), true);
      }
      return out;
    },
    async listApps(opts) {
      _requireComputer();
      const apps = (_cuaCall({ action: 'listApps' })).apps || [];
      if (!opts || opts.emit !== false) {
        _pushTextBlock(JSON.stringify(apps, null, 2), true);
      }
      return apps;
    },
    async listWindows(opts) {
      _requireComputer();
      const wins = (_cuaCall({ action: 'listWindows' })).windows || [];
      if (!opts || opts.emit !== false) {
        _pushTextBlock(JSON.stringify(wins, null, 2), true);
      }
      return wins;
    },
    async getApp(target, opts) {
      _requireComputer();
      let res;
      if (typeof target === 'string') {
        res = _cuaCall({ action: 'getApp', appTarget: target });
      } else if (target && typeof target === 'object' && typeof target.windowId === 'number') {
        res = _cuaCall({ action: 'getApp', windowId: target.windowId });
      } else {
        throw new Error('Pass { windowId: number } or an app/window name string to cua.getApp()');
      }
      if (!opts || opts.emit !== false) {
        if (res.state) _pushTextBlock(res.state, true);
        _emitObs('initial_app_state', { windowId: res.windowId, title: res.title, state: res.state });
      }
      return _makeApp(res);
    },
    async listBrowsers(opts) {
      _requireBrowser();
      const browsers = (_cuaCall({ action: 'listBrowsers' })).browsers || [];
      if (!opts || opts.emit !== false) {
        _pushTextBlock(JSON.stringify(browsers, null, 2), true);
      }
      return browsers;
    },
    async getBrowser(opts) {
      _requireBrowser();
      const res = _cuaCall({ action: 'getBrowser', id: opts && opts.id, url: opts && opts.url });
      if (res.documentation && !globalThis.__cuaShownBrowserIds[res.browserId] && (!opts || opts.emit !== false)) {
        globalThis.__cuaShownBrowserIds[res.browserId] = true;
        globalThis.__cuaShownDocs.push(res.documentation);
        _pushTextBlock(res.documentation, true);
      }
      return {
        browserId: res.browserId,
        name: res.name,
        family: res.family,
        type: res.type || 'cdp',
        async documentation() { return res.documentation; },
      };
    },
    async createBrowserTab(browserId, url, opts) {
      _requireBrowser();
      const res = _cuaCall({ action: 'createBrowserTab', browserId: String(browserId), url: url ? String(url) : 'about:blank' });
      if (!opts || opts.emit !== false) {
        if (res.state) _pushTextBlock(res.state, true);
        _emitObs('initial_tab_state', { tabId: res.id, url: res.url, state: res.state });
      }
      return _makeTab(res);
    },
    async getTab(reference, opts) {
      _requireBrowser();
      if (reference && typeof reference === 'object' && 'url' in reference && (!opts || !opts.browser)) {
        throw new Error('cua.getTab({ url }, opts) requires opts.browser to be provided');
      }
      const res = _cuaCall({ action: 'getTab', reference, browser: opts && opts.browser });
      if (!opts || opts.emit !== false) {
        if (res.state) _pushTextBlock(res.state, true);
        _emitObs('initial_tab_state', { tabId: res.id, url: res.url, state: res.state });
      }
      return _makeTab(res);
    },
    async listTabs(opts) {
      _requireBrowser();
      const tabs = (_cuaCall({ action: 'listTabs', browser: opts && opts.browser })).tabs || [];
      if (!opts || opts.emit !== false) {
        _pushTextBlock(JSON.stringify(tabs, null, 2), true);
      }
      return tabs;
    },
  };
  cuaObj.browsers = {
    list: (opts) => cuaObj.listBrowsers(opts),
    get: (opts) => cuaObj.getBrowser(opts),
  };
  globalThis.cua = cuaObj;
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


fn write_atomic_preserve_existing(dst: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = dst.with_extension(format!("dbw-tmp.{}.{:016x}", std::process::id(), rand::random::<u64>()));
    let metadata = match fs::metadata(dst) {
        Ok(meta) => Some(meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        file.write_all(bytes)?;
        #[cfg(not(windows))]
        if let Some(ref meta) = metadata {
            file.set_permissions(meta.permissions())?;
        }
        file.sync_all()?;
        drop(file);

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Foundation::ERROR_UNABLE_TO_MOVE_REPLACEMENT_2;
            use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, ReplaceFileW};
            let wide = |path: &Path| path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
            let dst_w = wide(dst);
            let tmp_w = wide(&tmp);
            if metadata.is_none() {
                // A concurrently created file must not be replaced without preserving its ACL.
                return if unsafe { MoveFileExW(tmp_w.as_ptr(), dst_w.as_ptr(), 0) } != 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                };
            }
            let backup = tmp.with_extension(format!("dbw-prev.{:016x}", rand::random::<u64>()));
            let backup_w = wide(&backup);
            if unsafe { ReplaceFileW(dst_w.as_ptr(), tmp_w.as_ptr(), backup_w.as_ptr(), 0, std::ptr::null(), std::ptr::null()) } != 0 {
                return fs::remove_file(&backup).map_err(|e| {
                    std::io::Error::other(format!("file replaced, but could not remove backup '{}': {}", backup.display(), e))
                });
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 as i32) {
                if unsafe { MoveFileExW(backup_w.as_ptr(), dst_w.as_ptr(), 0) } == 0 {
                    return Err(std::io::Error::other(format!("{}; could not restore '{}': {}", err, backup.display(), std::io::Error::last_os_error())));
                }
            }
            Err(err)
        }
        #[cfg(not(windows))]
        fs::rename(&tmp, dst)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn host_proc_sessions_json() -> String {
    match crate::win_runas::list_sessions() {
        Ok(list) => {
            let arr: Vec<serde_json::Value> = list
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
            ok_str(serde_json::Value::Array(arr).to_string())
        }
        #[cfg(not(windows))]
        Err(_) => ok_str("[]".to_string()),
        #[cfg(windows)]
        Err(e) => err_str(e),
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
        let _ = globals.set("__host_now_ms", Function::new(ctx.clone(), now_ms_f64));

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
        let c_write_at = cwd_arc.clone();
        let _ = globals.set(
            "__host_fs_write_atomic",
            Function::new(ctx.clone(), move |p: String, b64: String| {
                match b64_decode(&b64) {
                    Ok(bytes) => match write_atomic_preserve_existing(&resolve_path(&c_write_at, &p), &bytes) {
                        Ok(()) => ok_str(String::new()),
                        Err(e) => err_str(e),
                    },
                    Err(e) => err_str(e),
                }
            }),
        );
        let c_proc = cwd_arc.clone();
        let _ = globals.set(
            "__host_proc_run",
            Function::new(ctx.clone(), move |req_json: String| {
                match crate::win_runas::run_native_proc_json(&req_json, &c_proc) {
                    Ok(resp) => ok_str(resp),
                    Err(e) => err_str(e),
                }
            }),
        );
        let _ = globals.set(
            "__host_proc_sessions",
            Function::new(ctx.clone(), host_proc_sessions_json),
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
                match dispatch_cua_json_with_target(&req_json) {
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
fn is_ident_start(b: u8) -> bool { b.is_ascii_alphabetic() || b == b'_' || b == b'$' || b >= 0x80 }
fn is_ident_cont(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80 }
#[allow(dead_code)]
pub fn wrap_persistent_repl_async(code: &str) -> String { rewrite_repl_code_candidates(code).0 }
pub fn rewrite_repl_code_candidates(code: &str) -> (String, Option<String>) {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut edits: Vec<(usize, usize, &'static str)> = Vec::new();
    let mut stmt_starts: Vec<usize> = Vec::new();
    let mut i = 0usize;
    let mut depth: i32 = 0;
    let mut at_stmt_start = true;
    let mut prev_can_start_regex = true;
    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            if b == b'\n' && depth == 0 {
                let mut k = i + 1;
                while k < len && matches!(bytes[k], b' ' | b'\t' | b'\r') { k += 1; }
                if k < len {
                    let nb = bytes[k];
                    let rest = &code[k..];
                    let is_cont = matches!(nb, b'.' | b'?' | b':' | b'|' | b'&' | b'+' | b'-' | b'*' | b'=' | b',' | b')' | b']' | b'}')
                        || rest.starts_with("else ") || rest.starts_with("else{") || rest.starts_with("else\n") || rest.starts_with("else\r")
                        || rest.starts_with("catch ") || rest.starts_with("catch(") || rest.starts_with("finally ") || rest.starts_with("finally{");
                    if is_cont { at_stmt_start = false; } else { at_stmt_start = true; prev_can_start_regex = true; }
                }
            }
            i += 1; continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' { i += 2; while i < len && bytes[i] != b'\n' { i += 1; } continue; }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' { i += 2; while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') { i += 1; } i = (i + 2).min(len); continue; }
        if depth == 0 && at_stmt_start {
            let rest_kw = &code[i..];
            let is_else_or_catch = rest_kw.starts_with("else ") || rest_kw.starts_with("else{") || rest_kw.starts_with("else\n") || rest_kw.starts_with("else\r")
                || rest_kw.starts_with("catch ") || rest_kw.starts_with("catch(") || rest_kw.starts_with("finally ") || rest_kw.starts_with("finally{");
            if !is_else_or_catch { stmt_starts.push(i); }
            at_stmt_start = false;
            for kw in ["const", "let", "var"] {
                if code[i..].starts_with(kw) {
                    let after_kw = i + kw.len();
                    if after_kw < len && bytes[after_kw].is_ascii_whitespace() {
                        let mut p = after_kw;
                        while p < len && bytes[p].is_ascii_whitespace() { p += 1; }
                        if p < len && is_ident_start(bytes[p]) {
                            let id_start = p;
                            while p < len && is_ident_cont(bytes[p]) { p += 1; }
                            let id_end = p;
                            while p < len && bytes[p].is_ascii_whitespace() { p += 1; }
                            if id_end > id_start && p < len && bytes[p] == b'=' && (p + 1 >= len || bytes[p + 1] != b'=') {
                                edits.push((i, id_start, "globalThis."));
                            }
                        }
                    }
                    break;
                }
            }
        }
        if b == 0x27 || b == 0x22 || b == 0x60 {
            let quote = b; i += 1;
            while i < len { if bytes[i] == b'\\' { i = (i + 2).min(len); continue; } if bytes[i] == quote { i += 1; break; } i += 1; }
            prev_can_start_regex = false; continue;
        }
        if b == b'/' && prev_can_start_regex {
            i += 1; let mut in_char_class = false;
            while i < len {
                if bytes[i] == b'\\' { i = (i + 2).min(len); continue; }
                if bytes[i] == b'[' { in_char_class = true; } else if bytes[i] == b']' { in_char_class = false; }
                else if bytes[i] == b'/' && !in_char_class { i += 1; while i < len && bytes[i].is_ascii_alphabetic() { i += 1; } break; }
                else if bytes[i] == b'\n' { break; }
                i += 1;
            }
            prev_can_start_regex = false; continue;
        }
        match b {
            b'{' | b'(' | b'[' => { depth += 1; prev_can_start_regex = true; i += 1; }
            b'}' => { depth = (depth - 1).max(0); prev_can_start_regex = false; if depth == 0 { at_stmt_start = true; } i += 1; }
            b')' | b']' => { depth = (depth - 1).max(0); prev_can_start_regex = false; i += 1; }
            b';' => { prev_can_start_regex = true; if depth == 0 { at_stmt_start = true; } i += 1; }
            _ if is_ident_start(b) => {
                let start = i; i += 1; while i < len && is_ident_cont(bytes[i]) { i += 1; }
                let word = &code[start..i];
                prev_can_start_regex = matches!(word, "return" | "throw" | "case" | "delete" | "void" | "typeof" | "instanceof" | "in" | "of" | "new" | "await" | "yield" | "else" | "do");
            }
            _ if b.is_ascii_digit() => { i += 1; while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_') { i += 1; } prev_can_start_regex = false; }
            _ => { prev_can_start_regex = matches!(b, b'=' | b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'%' | b'&' | b'|' | b'^' | b'~' | b'?' | b':' | b','); i += 1; }
        }
    }
    let orig_last_start = stmt_starts.last().copied();
    let mut rewritten = String::with_capacity(code.len() + edits.len() * 8);
    let mut cursor = 0usize;
    let mut mapped_last_start: Option<usize> = None;
    for &(s, e, rep) in &edits {
        if let Some(ls) = orig_last_start { if mapped_last_start.is_none() && ls <= s { mapped_last_start = Some(rewritten.len() + (ls - cursor)); } }
        rewritten.push_str(&code[cursor..s]);
        if orig_last_start == Some(s) { mapped_last_start = Some(rewritten.len()); }
        rewritten.push_str(rep);
        cursor = e;
    }
    if let Some(ls) = orig_last_start { if mapped_last_start.is_none() && ls >= cursor { mapped_last_start = Some(rewritten.len() + (ls - cursor)); } }
    rewritten.push_str(&code[cursor..]);
    let return_candidate = mapped_last_start.and_then(|ls| {
        let tail = rewritten[ls..].trim();
        if tail.is_empty() { return None; }
        let non_expr = ["return ", "return;", "throw ", "if ", "if(", "else ", "else{", "for ", "for(", "while ", "while(", "do ", "do{", "switch ", "switch(", "try ", "try{", "function ", "async function ", "class ", "const ", "let ", "var ", "{", "}"].iter().any(|p| tail.starts_with(p));
        if non_expr { return None; }
        let expr_body = tail.trim_end_matches(';').trim();
        if expr_body.is_empty() { return None; }
        let prefix = &rewritten[..ls];
        Some(format!("{}return (\n{}\n);", prefix, expr_body))
    });
    (rewritten, return_candidate)
}
fn coalesce_repl_blocks(raw_blocks: Vec<ReplContentBlock>) -> Vec<ReplContentBlock> {
    let mut out: Vec<ReplContentBlock> = Vec::new();
    for blk in raw_blocks {
        match blk {
            ReplContentBlock::Text(t) => {
                if t.is_empty() {
                    continue;
                }
                if let Some(ReplContentBlock::Text(prev)) = out.last_mut() {
                    prev.push('\n');
                    prev.push_str(&t);
                } else {
                    out.push(ReplContentBlock::Text(t));
                }
            }
            ReplContentBlock::Image { data_b64, mime_type } => {
                out.push(ReplContentBlock::Image { data_b64, mime_type });
            }
        }
    }
    if out.is_empty() {
        out.push(ReplContentBlock::Text("ok".to_string()));
    }
    out
}

enum ReplMsg {
    Eval(String, std::sync::mpsc::Sender<Result<CuaReplOutcome, String>>),
    Reset(std::sync::mpsc::Sender<()>),
    AddModuleDir(String, std::sync::mpsc::Sender<()>),
}

static CUA_REPL_TX: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<ReplMsg>>> = std::sync::OnceLock::new();

fn init_persistent_repl_runtime() -> Result<(Runtime, Context, Arc<Mutex<Vec<u8>>>, Arc<Mutex<Vec<u8>>>), String> {
    let rt = Runtime::new().map_err(|e| e.to_string())?;
    rt.set_memory_limit(256 * 1024 * 1024);
    rt.set_max_stack_size(MAX_STACK_BYTES);
    let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
    let out_b = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_b = Arc::new(Mutex::new(Vec::<u8>::new()));
    let cwd_arc = Arc::new(env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let env_map = Arc::new(env::vars().collect::<HashMap<String, String>>());

    let out_c = out_b.clone();
    let err_c = err_b.clone();
    ctx.with(|c| -> Result<(), String> {
        let g = c.globals();
        let _ = g.set("__host_now_ms", Function::new(c.clone(), now_ms_f64));
        let o1 = out_c.clone();
        let _ = g.set("__host_stdout", Function::new(c.clone(), move |s: String| {
            if let Ok(mut b) = o1.lock() { b.extend_from_slice(s.as_bytes()); }
        }));
        let e1 = err_c.clone();
        let _ = g.set("__host_stderr", Function::new(c.clone(), move |s: String| {
            if let Ok(mut b) = e1.lock() { b.extend_from_slice(s.as_bytes()); }
        }));
        let _ = g.set("__host_exit", Function::new(c.clone(), |_code: i32| {}));
        let _ = g.set("__host_b64_encode_str", Function::new(c.clone(), |s: String| b64_encode(s.as_bytes())));
        let _ = g.set("__host_b64_decode_text", Function::new(c.clone(), |s: String| match b64_decode(&s) {
            Ok(bytes) => ok_str(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) => err_str(e),
        }));
        let cr = cwd_arc.clone();
        let _ = g.set("__host_fs_read", Function::new(c.clone(), move |p: String| match fs::read_to_string(resolve_path(&cr, &p)) {
            Ok(s) => ok_str(s),
            Err(e) => err_str(e),
        }));
        let cw = cwd_arc.clone();
        let _ = g.set("__host_fs_write", Function::new(c.clone(), move |p: String, s: String| match fs::write(resolve_path(&cw, &p), s.as_bytes()) {
            Ok(()) => ok_str(String::new()),
            Err(e) => err_str(e),
        }));
        let ca = cwd_arc.clone();
        let _ = g.set("__host_fs_append", Function::new(c.clone(), move |p: String, s: String| match OpenOptions::new().create(true).append(true).open(resolve_path(&ca, &p)) {
            Ok(mut f) => match f.write_all(s.as_bytes()) { Ok(()) => ok_str(String::new()), Err(e) => err_str(e) },
            Err(e) => err_str(e),
        }));
        let crb = cwd_arc.clone();
        let _ = g.set("__host_fs_read_bytes", Function::new(c.clone(), move |p: String| match fs::read(resolve_path(&crb, &p)) {
            Ok(bytes) => ok_str(b64_encode(&bytes)),
            Err(e) => err_str(e),
        }));
        let cwb = cwd_arc.clone();
        let _ = g.set("__host_fs_write_bytes", Function::new(c.clone(), move |p: String, b64: String| match b64_decode(&b64) {
            Ok(bytes) => match fs::write(resolve_path(&cwb, &p), &bytes) { Ok(()) => ok_str(String::new()), Err(e) => err_str(e) },
            Err(e) => err_str(e),
        }));
        let cwat = cwd_arc.clone();
        let _ = g.set("__host_fs_write_atomic", Function::new(c.clone(), move |p: String, b64: String| match b64_decode(&b64) {
            Ok(bytes) => match write_atomic_preserve_existing(&resolve_path(&cwat, &p), &bytes) { Ok(()) => ok_str(String::new()), Err(e) => err_str(e) },
            Err(e) => err_str(e),
        }));
        let cprc = cwd_arc.clone();
        let _ = g.set("__host_proc_run", Function::new(c.clone(), move |req_json: String| match crate::win_runas::run_native_proc_json(&req_json, &cprc) {
            Ok(resp) => ok_str(resp),
            Err(e) => err_str(e),
        }));
        let _ = g.set("__host_proc_sessions", Function::new(c.clone(), host_proc_sessions_json));
        let ccp = cwd_arc.clone();
        let _ = g.set("__host_fs_copy", Function::new(c.clone(), move |src: String, dst: String| match fs::copy(resolve_path(&ccp, &src), resolve_path(&ccp, &dst)) {
            Ok(_) => ok_str(String::new()),
            Err(e) => err_str(e),
        }));
        let crn = cwd_arc.clone();
        let _ = g.set("__host_fs_rename", Function::new(c.clone(), move |src: String, dst: String| match rename_replace(&resolve_path(&crn, &src), &resolve_path(&crn, &dst)) {
            Ok(()) => ok_str(String::new()),
            Err(e) => err_str(e),
        }));
        let cex = cwd_arc.clone();
        let _ = g.set("__host_fs_exists", Function::new(c.clone(), move |p: String| resolve_path(&cex, &p).exists()));
        let cls = cwd_arc.clone();
        let _ = g.set("__host_fs_ls", Function::new(c.clone(), move |p: String| match fs::read_dir(resolve_path(&cls, &p)) {
            Ok(rd) => {
                let mut names: Vec<String> = rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                names.sort();
                ok_str(serde_json::to_string(&names).unwrap_or_else(|_| "[]".to_string()))
            }
            Err(e) => err_str(e),
        }));
        let cst = cwd_arc.clone();
        let _ = g.set("__host_fs_stat", Function::new(c.clone(), move |p: String| match fs::metadata(resolve_path(&cst, &p)) {
            Ok(m) => ok_str(json!({ "is_file": m.is_file(), "is_dir": m.is_dir(), "size": m.len(), "readonly": m.permissions().readonly() }).to_string()),
            Err(e) => err_str(e),
        }));
        let cmk = cwd_arc.clone();
        let _ = g.set("__host_fs_mkdir", Function::new(c.clone(), move |p: String| match fs::create_dir_all(resolve_path(&cmk, &p)) {
            Ok(()) => ok_str(String::new()),
            Err(e) => err_str(e),
        }));
        let crm = cwd_arc.clone();
        let _ = g.set("__host_fs_rm", Function::new(c.clone(), move |p: String| {
            let path = resolve_path(&crm, &p);
            let r = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
            match r { Ok(()) => ok_str(String::new()), Err(e) => err_str(e) }
        }));

        let em1 = env_map.clone();
        let _ = g.set("__host_env_get", Function::new(c.clone(), move |k: String| {
            if let Some(v) = em1.get(&k) { return format!("1{}", v); }
            let kl = k.to_ascii_lowercase();
            for (ek, ev) in em1.iter() {
                if ek.to_ascii_lowercase() == kl { return format!("1{}", ev); }
            }
            String::new()
        }));
        let em2 = env_map.clone();
        let _ = g.set("__host_env_all", Function::new(c.clone(), move || serde_json::to_string(&*em2).unwrap_or_else(|_| "{}".to_string())));
        let ccwd = cwd_arc.clone();
        let _ = g.set("__host_env_cwd", Function::new(c.clone(), move || ccwd.to_string_lossy().into_owned()));
        let _ = g.set("__host_env_temp", Function::new(c.clone(), || crate::sftp::default_transfer_dir().to_string_lossy().into_owned()));
        let _ = g.set("__host_hash_sha256", Function::new(c.clone(), |s: String| {
            let mut h = Sha256::new();
            h.update(s.as_bytes());
            hex::encode(h.finalize())
        }));
        let chs = cwd_arc.clone();
        let _ = g.set("__host_hash_sha256_file", Function::new(c.clone(), move |p: String| match fs::read(resolve_path(&chs, &p)) {
            Ok(bytes) => { let mut h = Sha256::new(); h.update(&bytes); ok_str(hex::encode(h.finalize())) }
            Err(e) => err_str(e),
        }));
        let _ = g.set("__host_net_resolve", Function::new(c.clone(), |host: String| match crate::qjs_net::dns_resolve(&host) {
            Ok(list) => ok_str(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())),
            Err(e) => err_str(e),
        }));
        let _ = g.set("__host_net_tcp_ping", Function::new(c.clone(), |host: String, port: i32, timeout_ms: i32| {
            if !(1..=65535).contains(&port) { return false; }
            crate::qjs_net::tcp_ping(&host, port as u16, timeout_ms.max(50) as u64)
        }));
        let _ = g.set("__host_net_tcp_request", Function::new(c.clone(), |host: String, port: i32, payload_b64: String, timeout_ms: i32, max_bytes: i32, shutdown_write: bool| {
            if !(1..=65535).contains(&port) { return err_str("invalid tcp port"); }
            match crate::qjs_net::tcp_request(&host, port as u16, &payload_b64, timeout_ms.max(50) as u64, max_bytes.max(1) as usize, shutdown_write) {
                Ok(b64) => ok_str(b64),
                Err(e) => err_str(e),
            }
        }));
        let _ = g.set("__host_net_udp_send", Function::new(c.clone(), |host: String, port: i32, payload_b64: String, timeout_ms: i32, wait_reply: bool| {
            if !(1..=65535).contains(&port) { return err_str("invalid udp port"); }
            match crate::qjs_net::udp_send(&host, port as u16, &payload_b64, timeout_ms.max(50) as u64, wait_reply) {
                Ok(j) => ok_str(j),
                Err(e) => err_str(e),
            }
        }));
        let _ = g.set("__host_cua_json", Function::new(c.clone(), |req_s: String| match dispatch_cua_json_with_target(&req_s) {
            Ok(j) => ok_str(j),
            Err(e) => err_str(e),
        }));
        let _ = g.set("__host_http_request", Function::new(c.clone(), |req_s: String| match crate::qjs_net::http_request_json(&req_s) {
            Ok(j) => ok_str(j),
            Err(e) => err_str(e),
        }));
        let _ = g.set("__host_args_json", "[]".to_string());
        let _ = g.set("STDIN", String::new());
        c.eval::<(), _>(BOOTSTRAP_JS).catch(&c).map_err(|e| format!("{}", e))?;
        c.eval::<(), _>("globalThis.ARGS = []; delete globalThis.__host_args_json; globalThis.__inCuaRepl = true;")
            .catch(&c)
            .map_err(|e| format!("{}", e))?;
        Ok(())
    })?;
    Ok((rt, ctx, out_b, err_b))
}

fn build_async_runner_script(body: &str) -> String { format!("(async () => {{\n{}\n}})", body) }
fn eval_on_repl_context(ctx: &Context, out_b: &Arc<Mutex<Vec<u8>>>, err_b: &Arc<Mutex<Vec<u8>>>, code: &str) -> Result<CuaReplOutcome, String> {
    if let Ok(mut b) = out_b.lock() { b.clear(); }
    if let Ok(mut b) = err_b.lock() { b.clear(); }
    let (rewritten, return_cand) = rewrite_repl_code_candidates(code);
    let raw_res = ctx.with(|c| -> Result<String, String> {
        c.eval::<(), _>("globalThis.__inCuaRepl = true; globalThis.__cuaEmittedBlocks = []; globalThis.__cuaObservations = []; globalThis.__cuaSuppressReturnEcho = false; globalThis.__cuaReplDone = false; globalThis.__cuaReplErr = null; globalThis.__cuaReplVal = undefined; __ensureCuaReplBootstrap();").catch(&c).map_err(|e| format!("{}", e))?;
        let runner_fn: Function = if let Some(ref with_ret) = return_cand {
            match c.eval::<Function, _>(build_async_runner_script(with_ret).as_bytes()).catch(&c) {
                Ok(f) => f,
                Err(_) => c.eval::<Function, _>(build_async_runner_script(&rewritten).as_bytes()).catch(&c).map_err(|e| format!("{}", e))?,
            }
        } else {
            c.eval::<Function, _>(build_async_runner_script(&rewritten).as_bytes()).catch(&c).map_err(|e| format!("{}", e))?
        };
        let _ = c.globals().set("__cuaActiveRunner", runner_fn);
        c.eval::<(), _>("(globalThis.__cuaActiveRunner)().then((v) => { globalThis.__cuaReplVal = v; globalThis.__cuaReplDone = true; }, (e) => { globalThis.__cuaReplErr = (e && e.stack) ? String(e.stack) : String(e); globalThis.__cuaReplDone = true; }); delete globalThis.__cuaActiveRunner;").catch(&c).map_err(|e| format!("{}", e))?;
        loop {
            let _ = c.drain_jobs();
            let done: bool = c.globals().get("__cuaReplDone").unwrap_or(true);
            if done { break; }
            match c.eval::<i32, _>("__pumpTimers()").catch(&c) {
                Ok(wait_ms) if wait_ms < 0 => break,
                Ok(0) => continue,
                Ok(wait_ms) => std::thread::sleep(std::time::Duration::from_millis(wait_ms as u64)),
                Err(e) => return Err(format!("{}", e)),
            }
        }
        let _ = c.drain_jobs();
        let err_opt: Option<String> = c.globals().get("__cuaReplErr").ok().flatten();
        if let Some(err_msg) = err_opt { return Err(err_msg); }
        let summary: String = c.eval("JSON.stringify({ hasVal: globalThis.__cuaReplVal !== undefined, suppressEcho: !!globalThis.__cuaSuppressReturnEcho, value: (globalThis.__cuaReplVal === undefined ? null : __dropbear_fmt(globalThis.__cuaReplVal)), blocks: globalThis.__cuaEmittedBlocks || [], observations: globalThis.__cuaObservations || [] })").catch(&c).map_err(|e| format!("{}", e))?;
        Ok(summary)
    });
    let stdout_str = out_b.lock().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    let stderr_str = err_b.lock().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    match raw_res {
        Ok(sum_str) => {
            let parsed: serde_json::Value = serde_json::from_str(&sum_str).unwrap_or_else(|_| json!({}));
            let has_val = parsed.get("hasVal").and_then(|b| b.as_bool()).unwrap_or(false);
            let suppress_echo = parsed.get("suppressEcho").and_then(|b| b.as_bool()).unwrap_or(false);
            let val_opt = parsed.get("value").and_then(|v| v.as_str()).map(|s| s.to_string());
            let mut blocks: Vec<ReplContentBlock> = Vec::new();
            if let Some(arr) = parsed.get("blocks").and_then(|a| a.as_array()) {
                for item in arr {
                    match item.get("type").and_then(|t| t.as_str()) {
                        Some("image") => {
                            let d = item.get("data").and_then(|s| s.as_str()).unwrap_or("");
                            let m = item.get("mimeType").and_then(|s| s.as_str()).unwrap_or("image/png");
                            if !d.is_empty() { blocks.push(ReplContentBlock::Image { data_b64: d.to_string(), mime_type: m.to_string() }); }
                        }
                        Some("text") => { if let Some(t) = item.get("text").and_then(|s| s.as_str()) { blocks.push(ReplContentBlock::Text(t.to_string())); } }
                        _ => {}
                    }
                }
            }
            if has_val && !suppress_echo { if let Some(ref v_str) = val_opt { blocks.push(ReplContentBlock::Text(v_str.clone())); } }
            Ok(CuaReplOutcome { content: coalesce_repl_blocks(blocks), stdout: stdout_str, stderr: stderr_str, value: val_opt, observations: parsed.get("observations").cloned().unwrap_or_else(|| json!([])) })
        }
        Err(e) => Err(format!("{}{}", e, if stderr_str.is_empty() { String::new() } else { format!("\n{}", stderr_str) })),
    }
}
fn get_cua_repl_sender() -> std::sync::mpsc::Sender<ReplMsg> {
    let mtx = CUA_REPL_TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<ReplMsg>();
        std::thread::spawn(move || {
            let mut state = init_persistent_repl_runtime().ok();
            let mut module_dirs: Vec<String> = Vec::new();
            while let Ok(msg) = rx.recv() {
                match msg {
                    ReplMsg::Reset(ack) => {
                        crate::cua_cdp::reset_tab_obs_cache();
                        let _ = crate::cua::dispatch_cua_value(&json!({ "action": "resetTabCache" }));
                        state = init_persistent_repl_runtime().ok();
                        if let Some((_, ref ctx, _, _)) = state {
                            let dirs_json = serde_json::to_string(&module_dirs).unwrap_or_else(|_| "[]".to_string());
                            ctx.with(|c| { let _ = c.globals().set("__tmpDirs", dirs_json); let _ = c.eval::<(), _>("globalThis.__cuaNodeModuleDirs = JSON.parse(__tmpDirs); delete globalThis.__tmpDirs;").catch(&c); });
                        }
                        let _ = ack.send(());
                    }
                    ReplMsg::AddModuleDir(dir, ack) => {
                        if !dir.trim().is_empty() && !module_dirs.contains(&dir) { module_dirs.push(dir); }
                        if let Some((_, ref ctx, _, _)) = state {
                            let dirs_json = serde_json::to_string(&module_dirs).unwrap_or_else(|_| "[]".to_string());
                            ctx.with(|c| { let _ = c.globals().set("__tmpDirs", dirs_json); let _ = c.eval::<(), _>("globalThis.__cuaNodeModuleDirs = JSON.parse(__tmpDirs); delete globalThis.__tmpDirs;").catch(&c); });
                        }
                        let _ = ack.send(());
                    }
                    ReplMsg::Eval(code, reply) => {
                        if state.is_none() {
                            state = init_persistent_repl_runtime().ok();
                        }
                        let Some((_, ref ctx, ref out_b, ref err_b)) = state else {
                            let _ = reply.send(Err("failed to initialize persistent CUA QJS runtime".to_string()));
                            continue;
                        };
                        let _ = reply.send(eval_on_repl_context(ctx, out_b, err_b, &code));
                    }
                }
            }
        });
        Mutex::new(tx)
    });
    mtx.lock().unwrap().clone()
}

pub fn add_cua_node_module_dir(dir: &str) {
    let tx = get_cua_repl_sender();
    let (atx, arx) = std::sync::mpsc::channel();
    let _ = tx.send(ReplMsg::AddModuleDir(dir.to_string(), atx));
    let _ = arx.recv();
}
pub fn reset_cua_repl_persistent() {
    let tx = get_cua_repl_sender();
    let (atx, arx) = std::sync::mpsc::channel();
    let _ = tx.send(ReplMsg::Reset(atx));
    let _ = arx.recv();
}

pub fn eval_cua_repl_rich(code: &str, reset: bool) -> Result<CuaReplOutcome, String> {
    let tx = get_cua_repl_sender();
    if reset {
        let (atx, arx) = std::sync::mpsc::channel();
        let _ = tx.send(ReplMsg::Reset(atx));
        let _ = arx.recv();
    }
    if code.trim().is_empty() {
        return Ok(CuaReplOutcome {
            content: vec![ReplContentBlock::Text("ok".to_string())],
            stdout: String::new(),
            stderr: String::new(),
            value: None,
            observations: json!([]),
        });
    }
    let (rtx, rrx) = std::sync::mpsc::channel();
    tx.send(ReplMsg::Eval(code.to_string(), rtx))
        .map_err(|_| "CUA REPL worker thread stopped".to_string())?;
    rrx.recv()
        .map_err(|_| "CUA REPL worker thread dropped response".to_string())?
}

pub fn eval_cua_repl_persistent(code: &str, reset: bool) -> Result<String, String> {
    if reset && code.trim().is_empty() {
        reset_cua_repl_persistent();
        return Ok(json!({ "ok": true, "reset": true }).to_string());
    }
    let outcome = eval_cua_repl_rich(code, reset)?;
    let image_count = outcome
        .content
        .iter()
        .filter(|b| matches!(b, ReplContentBlock::Image { .. }))
        .count();
    Ok(json!({
        "ok": true,
        "stdout": outcome.stdout,
        "stderr": outcome.stderr,
        "result": outcome.value,
        "image_blocks": image_count,
        "observations": outcome.observations,
    })
    .to_string())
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
    fn test_cua_repl_full_parity_contracts() {
        let (_rt, ctx, out_b, err_b) = init_persistent_repl_runtime().unwrap();

        let t1 = eval_on_repl_context(
            &ctx,
            &out_b,
            &err_b,
            "let counter = await Promise.resolve(40); counter + 2",
        )
        .unwrap();
        assert_eq!(t1.value.as_deref(), Some("42"));
        let ReplContentBlock::Text(ref first_txt) = t1.content[0] else {
            panic!("expected initial text block");
        };
        assert!(first_txt.contains("CUA Persistent JavaScript REPL"), "missing first-use docs: {}", first_txt);

        let t2 = eval_on_repl_context(&ctx, &out_b, &err_b, "counter += 8; counter").unwrap();
        let ReplContentBlock::Text(ref second_txt) = t2.content[0] else {
            panic!("expected text");
        };
        assert_eq!(second_txt, "48");

        let t_rewrite = eval_on_repl_context(&ctx, &out_b, &err_b, "await cua.rewriteDocumentation()").unwrap();
        let ReplContentBlock::Text(ref rw_txt) = t_rewrite.content[0] else {
            panic!("expected rewritten docs");
        };
        assert!(rw_txt.contains("CUA Persistent JavaScript REPL"));

        let setup_mock = r#"
            const fakePng = base64.encode(new Uint8Array([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]));
            globalThis.__cuaTransportOverride = (req) => {
                if (req.action === 'getApp') {
                    return { windowId: 777, app: req.appTarget || 'Calc', title: 'Calculator', state: 'Window hwnd=777 "Calculator"\n  [1] Button "Seven" actions=["Invoke"] (0,0,40x40)\n' };
                }
                if (req.action === 'getScreenshot') {
                    if (globalThis.__multiRegionMode) {
                        return {
                            screenshots: [
                                { id: 'popup-888', zIndex: 1, base64_png: fakePng, width: 120, height: 200 },
                                { id: 'win-777', zIndex: 0, base64_png: fakePng, width: 400, height: 500 }
                            ]
                        };
                    }
                    return { screenshots: [{ id: 'win-777', zIndex: 0, base64_png: fakePng, width: 400, height: 500 }] };
                }
                if (req.action === 'getAXStateAndScreenshot') {
                    if (globalThis.__multiRegionMode) {
                        return {
                            state: 'Window hwnd=777\n',
                            screenshots: [
                                { id: 'win-777', zIndex: 0, base64_png: fakePng, width: 400, height: 500 },
                                { id: 'popup-888', zIndex: 1, base64_png: fakePng, width: 120, height: 200 }
                            ]
                        };
                    }
                    return { state: 'Window hwnd=777\n', screenshots: [{ id: 'win-777', zIndex: 0, base64_png: fakePng, width: 400, height: 500 }] };
                }
                return { ok: true };
            };
            const app = await cua.getApp("Calculator");
            globalThis.__multiRegionMode = false;
            const singleShot = await app.getScreenshot();
            const singleCombo = await app.getAXStateAndScreenshot();
            globalThis.__multiRegionMode = true;
            const multiShot = await app.getScreenshot();
            const multiCombo = await app.getAXStateAndScreenshot();

            let emitRejected = false;
            try { await app.getScreenshot({ emit: false }); } catch (_) { emitRejected = true; }
            let selectRejected = false;
            try { await app.selectText(1, "Seven"); } catch (_) { selectRejected = true; }
            let scrollElemRejected = false;
            try { await app.scroll(1, "down", { pixels: 100 }); } catch (_) { scrollElemRejected = true; }
            let pasteHtmlRejected = false;
            try { await app.paste("<b>x</b>", { format: "html" }); } catch (_) { pasteHtmlRejected = true; }

            nodeRepl.write("checks=" + [
                singleShot instanceof Uint8Array,
                singleCombo.screenshot instanceof Uint8Array,
                Array.isArray(multiShot) && multiShot.length === 2 && multiShot[0].id === 'win-777' && multiShot[1].id === 'popup-888',
                Array.isArray(multiCombo.screenshots) && multiCombo.screenshots.length === 2,
                emitRejected,
                selectRejected,
                scrollElemRejected,
                pasteHtmlRejected,
                typeof nodeRepl.env === 'object' && Object.isFrozen(nodeRepl.env)
            ].join(','));

            await nodeRepl.emitImage(new Uint8Array([0xFF, 0xD8, 0xFF, 0xE0]));
        "#;
        let t3 = eval_on_repl_context(&ctx, &out_b, &err_b, setup_mock).unwrap();
        let t_ifelse = eval_on_repl_context(&ctx, &out_b, &err_b, "const wins = [1];\nconst w = wins.find(x => /1/.test(String(x)));\nif (!w) nodeRepl.write('NO');\nelse {\n  await new Promise(r => setTimeout(r, 10));\n  nodeRepl.write('YES_IF_ELSE');\n}").unwrap();
        assert!(t_ifelse.content.iter().any(|b| matches!(b, ReplContentBlock::Text(s) if s.contains("YES_IF_ELSE"))));
        let all_text: String = t3
            .content
            .iter()
            .filter_map(|b| match b {
                ReplContentBlock::Text(s) => Some(s.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            all_text.contains("checks=true,true,true,true,true,true,true,true,true"),
            "unexpected parity checks: {}",
            all_text
        );
        let images: Vec<(&str, &str)> = t3
            .content
            .iter()
            .filter_map(|b| match b {
                ReplContentBlock::Image { data_b64, mime_type } => Some((data_b64.as_str(), mime_type.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(images.len(), 7);
        assert_eq!(images[0].1, "image/png");
        assert_eq!(images[6].1, "image/jpeg");

        let t_surf = eval_on_repl_context(
            &ctx,
            &out_b,
            &err_b,
            r#"
            globalThis.__cuaSurfacesOverride = 'browser';
            let blocked = false;
            try { await cua.listWindows(); } catch (_) { blocked = true; }
            globalThis.__cuaSurfacesOverride = undefined;
            blocked
            "#,
        )
        .unwrap();
        assert_eq!(t_surf.value.as_deref(), Some("true"));
    }

    #[test]
    fn test_qjs_fs_aliases_write_atomic_and_proc_exec_spawn() {
        let dir = env::temp_dir().join(format!("db-qjs-tier1-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let code = r#"
            fs.mkdir('sub');
            fs.writeFile('sub/hello.txt', 'line1\n');
            fs.appendFile('sub/hello.txt', 'line2\n');
            fs.writeAtomic('sub/atomic.txt', 'old');
            fs.writeAtomic('sub/atomic.txt', 'ATOMIC_OK');
            fs.writeFile('sub/bin.dat', new Uint8Array([10, 20, 30]));
            const list = fs.readdir('sub');
            const content = fs.readFile('sub/hello.txt').trim() + '|' + fs.readFile('sub/atomic.txt') + '|' + fs.readBytes('sub/bin.dat')[1];
            fs.remove('sub/bin.dat');
            const afterList = fs.readdir('sub');
            print(list.length + '|' + afterList.length + '|' + content);
        "#;
        let args = vec![
            "-C".to_string(),
            dir.to_string_lossy().into_owned(),
            "-e".to_string(),
            code.to_string(),
        ];
        let parsed = parse_qjs_args(&args).unwrap();
        let out = execute_qjs(&parsed, Vec::new(), &HashMap::new());
        assert_eq!(out.exit_code, 0, "stderr={}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "3|2|line1\nline2|ATOMIC_OK|20"
        );

        let bad_target = dir.join("sub");
        assert!(write_atomic_preserve_existing(&bad_target, b"not a directory").is_err());
        assert!(bad_target.is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        #[cfg(not(windows))]
        {
            let proc_code = r#"
                const r = proc.exec('/bin/sh', ['-c', 'printf "%s|%s|" "$1" "$MY_K"; cat', 'sh', 'ARG_ONE'], {
                    env: { MY_K: 'ENV_V' },
                    stdin: 'STDIN_PAYLOAD',
                    stdoutPath: 'captured.txt'
                });
                for (const [run, key] of [
                    [proc.exec, 'stdoutPath'],
                    [proc.exec, 'stderrPath'],
                    [proc.spawn, 'stdoutPath'],
                    [proc.spawn, 'stderrPath'],
                ]) {
                    let reported = false;
                    try { run('/bin/true', [], { [key]: 'sub' }); }
                    catch (e) { reported = String(e).includes(key); }
                    if (!reported) throw new Error('expected output path failure for ' + key);
                }
                const r2 = proc.exec('/bin/echo', ['arg with spaces & "quotes"']);
                const bgRes = proc.spawn('/bin/sh', ['-c', 'printf "BG_DONE"'], { stdoutPath: 'bg.log' });
                print([r.ok, r.exitCode, r.stdout, fs.readFile('captured.txt'), r2.stdout.trim(), bgRes.detached, bgRes.pid > 0].join('#'));
            "#;
            let pargs = vec![
                "-C".to_string(),
                dir.to_string_lossy().into_owned(),
                "-e".to_string(),
                proc_code.to_string(),
            ];
            let pp = parse_qjs_args(&pargs).unwrap();
            let pout = execute_qjs(&pp, Vec::new(), &HashMap::new());
            assert_eq!(pout.exit_code, 0, "stderr={}", String::from_utf8_lossy(&pout.stderr));
            assert_eq!(
                String::from_utf8_lossy(&pout.stdout).trim(),
                r##"true#0#ARG_ONE|ENV_V|STDIN_PAYLOAD#ARG_ONE|ENV_V|STDIN_PAYLOAD#arg with spaces & "quotes"#true#true"##
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
