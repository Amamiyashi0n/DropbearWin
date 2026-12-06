#[path = "qjs_host.rs"]
mod qjs_host;
#[path = "qjs_modules.rs"]
mod qjs_modules;
use qjs_host::HostState;
pub(crate) use qjs_host::{ProcEnvironment, env_key_eq};
use qjs_modules::install_loader;
use rquickjs::{CatchResultExt, Context, Function, Runtime, Value};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type OutputBuffer = Arc<Mutex<Vec<u8>>>;
type OutputSink = Arc<dyn Fn(&[u8]) + Send + Sync>;
type OutputHook = Option<OutputSink>;
type ExitSlot = Arc<Mutex<Option<u32>>>;

const MAX_MEMORY_BYTES: usize = 256 * 1024 * 1024;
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
    pub options: QjsOptions,
    pub(crate) implicit_stdin: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct QjsOptions {
    pub module: Option<bool>,
    pub std: bool,
    pub includes: Vec<String>,
    pub interactive: bool,
    pub memory_limit: Option<usize>,
    pub stack_size: Option<usize>,
}

pub fn parse_limit(text: &str) -> Result<usize, String> {
    let (digits, multiplier) = match text.as_bytes().last().map(u8::to_ascii_uppercase) {
        Some(b'K') => (&text[..text.len()-1], 1024),
        Some(b'M') => (&text[..text.len()-1], 1024 * 1024),
        Some(b'G') => (&text[..text.len()-1], 1024 * 1024 * 1024),
        _ => (text, 1),
    };
    digits.parse::<usize>().ok().and_then(|n| n.checked_mul(multiplier))
        .ok_or_else(|| format!("qjs: invalid size '{text}' (expected bytes or K/M/G)"))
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
    let mut options = QjsOptions::default();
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
                    options,
                    implicit_stdin: false,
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
                    options,
                    implicit_stdin: false,
                });
            }
            "-m" | "--module" | "--script" => {
                options.module = Some(a != "--script");
                i += 1;
            }
            "--std" | "-i" | "--interactive" => {
                if a == "--std" { options.std = true; } else { options.interactive = true; }
                i += 1;
            }
            "-I" | "--include" | "--memory-limit" | "--stack-size" => {
                let value = args.get(i + 1).ok_or_else(|| format!("qjs: {a} requires an argument"))?;
                match a {
                    "--memory-limit" => options.memory_limit = Some(parse_limit(value)?),
                    "--stack-size" => options.stack_size = Some(parse_limit(value)?),
                    _ => options.includes.push(value.clone()),
                }
                i += 2;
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

    let implicit_stdin = source.is_none() && !read_stdin;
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
        options,
        implicit_stdin,
    })
}

const HELP_TEXT: &str = "\
DropbearWin embedded QuickJS-NG (qjs)
Usage: qjs [options] [-e code | -p expression | file | -] [args...]
  -m, --module       Evaluate as an ES module (default for .mjs); supports top-level await
  --script           Evaluate as a classic script
  --std              Expose std, os and bjson globals (also import/require qjs:std, qjs:os, qjs:bjson)
  -I, --include FILE Execute FILE before the entry point (repeatable)
  -i, --interactive  Start a line REPL after the entry point; automatic on a bare terminal
  -C, --cwd DIR      Set the initial working directory
  --stdin            Deliver piped input in STDIN and std.in for a file, -e or -p
  --memory-limit N   Set the QuickJS heap limit (default 256M)
  --stack-size N     Set the QuickJS stack limit (default 2M); sizes accept bytes or K/M/G
  -v, --version      Print version
Without a script, piped stdin is JavaScript. Options precede the script or expression.
Modules: local import/export/dynamic import, require (incl. JSON and node_modules),
         fs, path (posix/win32), proc, child_process, http/https, net, crypto, url, util, events
Host globals: print, console, exit, ARGS, STDIN, sleep, setTimeout/setInterval, base64
  fs    Text/JSON and raw bytes; atomic writes; open/read/write/seek/fstat/fsync/close;
        stat/lstat, realpath, symlink/readlink, chmod, walk/glob
  env   get/set/unset/all, cwd/chdir, temp (changes apply to this runtime and its children)
  proc  exec/spawn, user/session options, sessions, pid, kill
  hash  sha256/sha256File/hmacSha256
  Web   UTF-8 TextEncoder/TextDecoder, URL, URLSearchParams, Headers, Response,
        async fetch via WinHTTP, crypto random values/UUID/SHA-256/HMAC
SSH: the dropbear-qjs-v1 QJS1 JSON header accepts module, script, std, include (array),
     interactive, memory-limit and stack-size in addition to code/file/expr/args/cwd/env.
";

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
    if (v instanceof Error) { const h = String(v); const st = v.stack ? String(v.stack) : ''; return st ? (st.includes(h) ? st : (h + '\n' + st)) : h; }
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
    const ms = Math.min(2147483647, Math.max(0, Number(delay) || 0));
    const args = [];
    for (let i = 2; i < arguments.length; i++) args.push(arguments[i]);
    _timers.set(id, { id, due: __host_monotonic_ms() + ms, cb, args, interval: null });
    return id;
  };
  globalThis.clearTimeout = function (id) { _timers.delete(Number(id)); };
  globalThis.setInterval = function (cb, delay) {
    if (typeof cb !== 'function') throw new TypeError('setInterval callback must be a function');
    const id = _nextTimerId++;
    const ms = Math.min(2147483647, Math.max(1, Number(delay) || 1));
    const args = [];
    for (let i = 2; i < arguments.length; i++) args.push(arguments[i]);
    _timers.set(id, { id, due: __host_monotonic_ms() + ms, cb, args, interval: ms });
    return id;
  };
  globalThis.clearInterval = globalThis.clearTimeout;
  globalThis.queueMicrotask = function (cb) { Promise.resolve().then(cb); };
  globalThis.__pumpTimers = function () {
    if (_timers.size === 0) return -1;
    const now = __host_monotonic_ms();
    let earliest = null;
    for (const t of _timers.values()) { if (!earliest || t.due < earliest.due) earliest = t; }
    if (!earliest) return -1;
    if (earliest.due <= now) {
      if (earliest.interval !== null) earliest.due = now + earliest.interval;
      else _timers.delete(earliest.id);
      earliest.cb.apply(globalThis, earliest.args);
      return 0;
    }
    return Math.ceil(earliest.due - now);
  };
  globalThis.__inCuaRepl = false;
  globalThis.__cuaEmittedBlocks = [];
  globalThis.__cuaObservations = [];
  globalThis.__cuaSuppressReturnEcho = false;
  globalThis.__cuaBootstrapped = false;
  globalThis.__cuaShownDocs = [];
  globalThis.__cuaShownBrowserIds = {};
  globalThis.__cuaNodeModuleDirs = [];
  globalThis.__cuaLastShotByWin = {};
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
  const _fsReadBytes = (p) => __host_fs_read_bytes(String(p));
  const _bytes = (data) => typeof data === 'string' ? new TextEncoder().encode(data) :
    ArrayBuffer.isView(data) ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength) : new Uint8Array(data);
  const _fsWriteBytes = (p, data) => __host_fs_write_bytes(String(p), _bytes(data), false);
  const _fsWriteAtomic = (p, data) => __host_fs_write_bytes(String(p), _bytes(data), true);
  function _fsWriteFile(p, data) {
    if (data instanceof ArrayBuffer || ArrayBuffer.isView(data)) _fsWriteBytes(p, data);
    else _fsWrite(p, data);
  }
  const _fsLs = (p) => JSON.parse(__host_fs_ls(p === undefined ? '.' : String(p)));
  const _fsRm = (p) => { __host_unwrap(__host_fs_rm(String(p))); };
  globalThis.fs = {
    read: _fsRead,
    readFile: _fsRead,
    write: _fsWrite,
    writeFile: _fsWriteFile,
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
    rename: (src, dst) => __host_fs_rename(String(src), String(dst)),
    exists: (p) => __host_fs_exists(String(p)),
    ls: _fsLs,
    readdir: _fsLs,
    stat: (p) => JSON.parse(__host_fs_stat(String(p), true)),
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

  // === Native CUA + @oai/sky JavaScript SDK (Win32/UIA/CDP + cross-WTS session routing) ===
  globalThis.__cuaTarget = (() => {
    const s = globalThis.env.get('CUA_SESSION');
    const u = globalThis.env.get('CUA_USER');
    const t = {};
    if (s && /^\d+$/.test(s.trim())) t.sessionId = Number(s.trim());
    else if (u && u.trim()) t.user = u.trim();
    return t;
  })();

  function _buildHelpText() {
    return [
      '## DropbearWin CUA / @oai/sky Quick Reference',
      '- Target WTS session: `await cua.sessions()`, `cua.target()`, `cua.setTarget(...)`, `await cua.ensureSession(opts?)` (zero-arg uses DPAPI `rdp save-profile`; standard CUA/@oai/sky calls also auto-bootstrap when 0 active sessions exist).',
      '- Windows (`cua` & `@oai/sky`): `await cua.launchApp(app)`, `await cua.listWindows()`, `await cua.getApp(name | { windowId })`, `app.{getAXState,getScreenshot,getAXStateAndScreenshot,click,drag,scroll,paste,pressKey,typeText,setValue,performSecondaryAction,focus,maximize,minimize,restore,close}` (`{ emit: false }` suppresses MCP output; `format: "jpeg"|"png"`).',
      '- Browser (`CDP`): `await cua.listBrowsers()`, `await cua.listTabs()`, `await cua.createBrowserTab(id, url?)`, `await cua.getTab(id | { url } | { mention })`.',
    ].join('\n');
  }

  function _cuaCall(req) {
    const payload = Object.assign({}, req);
    if (payload.session !== undefined && payload.sessionId === undefined) {
      payload.sessionId = payload.session;
      delete payload.session;
    }
    if (payload.sessionId === undefined && payload.user === undefined && globalThis.__cuaTarget) {
      if (typeof globalThis.__cuaTarget.sessionId === 'number') payload.sessionId = globalThis.__cuaTarget.sessionId;
      else if (globalThis.__cuaTarget.user) payload.user = globalThis.__cuaTarget.user;
    }
    if (typeof globalThis.__cuaTransportOverride === 'function') {
      return globalThis.__cuaTransportOverride(payload);
    }
    const raw = __host_unwrap(__host_cua_json(JSON.stringify(payload)));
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
      const b64 = String(r.base64 || r.base64_jpeg || r.base64_png || '');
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
        _pushImageBlock(item.rawB64, item.mimeType || 'image/jpeg', true);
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
        const res = _cuaCall({ action: 'getAXState', windowId: winId, disableDiffing: true });
        if (!opts || opts.emit !== false) {
          _pushTextBlock(res.state, true);
          _emitObs('ax', { windowId: winId, state: res.state });
        }
        return res.state;
      },
      async getScreenshot(opts) {
        const req = { action: 'getScreenshot', windowId: winId, base64: true };
        if (opts && opts.format) req.format = String(opts.format);
        if (opts && typeof opts.quality === 'number') req.quality = opts.quality;
        if (opts && typeof opts.maxWidth === 'number') req.maxWidth = opts.maxWidth;
        const res = _cuaCall(req);
        const mapped = _normalizeSortedRegions(res.screenshots);
        const regs = mapped.map((m) => m.region);
        const mainShot = regs.find((r) => r.zIndex === 0) || regs[0];
        if (mainShot && mainShot.id) globalThis.__cuaLastShotByWin[winId] = mainShot.id;
        if (!opts || opts.emit !== false) {
          _emitWindowsRegions(mapped);
          _emitObs('screenshot', { windowId: winId, regions: regs.map((x) => ({ id: x.id, zIndex: x.zIndex, width: x.width, height: x.height, path: x.path })) });
        }
        return regs.length === 1 ? regs[0].bytes : regs;
      },
      async getAXStateAndScreenshot(opts) {
        const req = { action: 'getAXStateAndScreenshot', windowId: winId, disableDiffing: true, base64: true };
        if (opts && opts.format) req.format = String(opts.format);
        if (opts && typeof opts.quality === 'number') req.quality = opts.quality;
        if (opts && typeof opts.maxWidth === 'number') req.maxWidth = opts.maxWidth;
        const res = _cuaCall(req);
        const mapped = _normalizeSortedRegions(res.screenshots);
        const regs = mapped.map((m) => m.region);
        const mainCombo = regs.find((r) => r.zIndex === 0) || regs[0];
        if (mainCombo && mainCombo.id) globalThis.__cuaLastShotByWin[winId] = mainCombo.id;
        if (!opts || opts.emit !== false) {
          _pushTextBlock(res.state, true);
          _emitWindowsRegions(mapped);
          _emitObs('ax_and_screenshot', { windowId: winId, state: res.state, regions: regs.map((x) => ({ id: x.id, zIndex: x.zIndex, path: x.path })) });
        }
        return regs.length === 1
          ? { state: res.state, screenshot: regs[0].bytes }
          : { state: res.state, screenshots: regs };
      },
      async click(target, opts) {
        const req = { action: 'click', windowId: winId, mouseButton: opts && opts.mouseButton, clickCount: opts && opts.clickCount };
        if (opts && opts.key !== undefined) req.key = String(opts.key);
        if (opts && typeof opts.durationMs === 'number') req.durationMs = opts.durationMs;
        if (typeof target === 'number') {
          req.elementIndex = target;
        } else if (Array.isArray(target) && target.length === 2) {
          req.x = target[0]; req.y = target[1];
          req.screenshotId = (opts && opts.screenshotId) || globalThis.__cuaLastShotByWin[winId];
        } else { throw new Error('click target must be elementIndex (number) or [x, y]'); }
        _cuaCall(req);
      },
      async drag(from, to, opts) {
        const sid = (opts && opts.screenshotId) || globalThis.__cuaLastShotByWin[winId];
        _cuaCall({ action: 'drag', windowId: winId, from, to, screenshotId: sid });
      },
      async scroll(target, direction, distance) {
        const nd = distance === undefined ? { pixels: 120 } : (typeof distance === 'number' ? { pixels: distance } : distance);
        const px = (nd && typeof nd.pixels === 'number') ? nd.pixels : 120;
        if (!(px > 0)) throw new Error('scroll pixels must be > 0');
        const req = { action: 'scroll', windowId: winId, direction: String(direction || 'down'), pixels: px };
        if (typeof target === 'number') {
          req.elementIndex = target;
        } else if (Array.isArray(target) && target.length === 2) {
          req.x = target[0]; req.y = target[1];
          req.screenshotId = (nd && nd.screenshotId) || globalThis.__cuaLastShotByWin[winId];
        } else { throw new Error('scroll target must be elementIndex (number) or [x, y]'); }
        _cuaCall(req);
      },
      async paste(text, opts) {
        const fmt = (opts && opts.format !== undefined) ? String(opts.format) : 'text';
        if (fmt !== 'text' && fmt !== 'md' && fmt !== 'html') {
          throw new Error("paste format must be 'text', 'md', or 'html'");
        }
        _cuaCall({ action: 'paste', windowId: winId, text: String(text), format: fmt });
      },
      async pressKey(key, opts) {
        const req = { action: 'pressKey', windowId: winId, key: String(key) };
        if (opts && typeof opts.durationMs === 'number') req.durationMs = opts.durationMs;
        _cuaCall(req);
      },
      async typeText(text, elementIndex) {
        const req = { action: 'typeText', windowId: winId, text: String(text) };
        if (typeof elementIndex === 'number') req.elementIndex = elementIndex;
        _cuaCall(req);
      },
      async setValue(elementIndex, value) {
        _cuaCall({ action: 'setValue', windowId: winId, elementIndex, value: String(value) });
      },
      async performSecondaryAction(elementIndex, action) {
        _cuaCall({ action: 'performSecondaryAction', windowId: winId, elementIndex, secondaryAction: String(action) });
      },
      async focus() { return _cuaCall({ action: 'focus', windowId: winId }); },
      async activate() { return _cuaCall({ action: 'focus', windowId: winId }); },
      async maximize() { return _cuaCall({ action: 'maximize', windowId: winId }); },
      async minimize() { return _cuaCall({ action: 'minimize', windowId: winId }); },
      async restore() { return _cuaCall({ action: 'restore', windowId: winId }); },
      async close() { return _cuaCall({ action: 'close', windowId: winId }); },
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
        const res = _cuaCall({ action: 'tabOp', op: 'ax', tabId: tid, browserId: bid, disableDiffing: !!(opts && opts.disableDiffing) });
        if (!opts || opts.emit !== false) {
          _pushTextBlock(res.state, true);
          _emitObs('tab_ax', { tabId: tid, state: res.state });
        }
        return res.state;
      },
      async getScreenshot(opts) {
        const res = _cuaCall({ action: 'tabOp', op: 'screenshot', tabId: tid, browserId: bid, base64: true });
        const bytes = res.base64_png ? _b64ToBytes(res.base64_png) : new Uint8Array(0);
        if (!opts || opts.emit !== false) {
          if (res.base64_png) _pushImageBlock(res.base64_png, 'image/png', true);
          _emitObs('tab_screenshot', { tabId: tid, path: res.path });
        }
        return bytes;
      },
      async getAXStateAndScreenshot(opts) {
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
        _cuaCall({ action: 'tabOp', op: 'drag', tabId: tid, browserId: bid, fromX: from[0], fromY: from[1], toX: to[0], toY: to[1] });
      },
      async scroll(target, direction, pages) {
        const pg = pages === undefined ? 1 : Number(pages);
        if (!Number.isFinite(pg) || pg <= 0) throw new Error('tab.scroll pages must be > 0');
        const req = { action: 'tabOp', op: 'scroll', tabId: tid, browserId: bid, direction: String(direction), pages: pg };
        if (typeof target === 'number') req.elementIndex = target;
        else if (Array.isArray(target) && target.length === 2) { req.x = target[0]; req.y = target[1]; }
        _cuaCall(req);
      },
      async paste(a, b, c) {
        const hasIdx = typeof a === 'number';
        const elementIndex = hasIdx ? a : undefined;
        const text = hasIdx ? String(b ?? '') : String(a ?? '');
        const opts = hasIdx ? c : b;
        _cuaCall({ action: 'tabOp', op: 'paste', tabId: tid, browserId: bid, elementIndex, text, format: (opts && opts.format) || 'text' });
      },
      async pressKey(elementIndex, key) {
        _cuaCall({ action: 'tabOp', op: 'pressKey', tabId: tid, browserId: bid, elementIndex, key: String(key) });
      },
      async typeText(elementIndex, text) {
        _cuaCall({ action: 'tabOp', op: 'type', tabId: tid, browserId: bid, elementIndex, text: String(text) });
      },
      async setValue(elementIndex, value) {
        _cuaCall({ action: 'tabOp', op: 'setValue', tabId: tid, browserId: bid, elementIndex, value: String(value) });
      },
      async selectText(elementIndex, text, opts) {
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
        _cuaCall({ action: 'tabOp', op: 'secondaryAction', tabId: tid, browserId: bid, elementIndex, action: String(action) });
      },
      async goto(url) { _cuaCall({ action: 'tabOp', op: 'goto', tabId: tid, browserId: bid, url: String(url) }); },
      async back() { _cuaCall({ action: 'tabOp', op: 'back', tabId: tid, browserId: bid }); },
      async forward() { _cuaCall({ action: 'tabOp', op: 'forward', tabId: tid, browserId: bid }); },
      async reload() { _cuaCall({ action: 'tabOp', op: 'reload', tabId: tid, browserId: bid }); },
      async close() { _cuaCall({ action: 'tabOp', op: 'close', tabId: tid, browserId: bid }); },
      async markDeliverable() { _emitObs('deliverable', { tabId: tid }); },
      async markHandoff() { _emitObs('handoff', { tabId: tid }); },
    };
  }

  async function _launchAndBindApp(input) {
    const appStr = typeof input === 'string' ? input : (input && input.app ? String(input.app) : '');
    if (!appStr) throw new Error('launch_app requires an app string or { app }');
    const extra = (input && Array.isArray(input.args)) ? input.args.map(String) : undefined;
    const res = _cuaCall({ action: 'launch_app', app: appStr, args: extra }) || {};
    if (typeof res.windowId === 'number') {
      return Object.assign(_makeApp({ windowId: res.windowId, app: res.matchedApp || appStr, title: res.title || '' }), res);
    }
    return res;
  }
  function _setCuaTarget(input) {
    if (input === null || input === undefined || input === 'active') {
      globalThis.__cuaTarget = {};
    } else if (typeof input === 'number') {
      globalThis.__cuaTarget = { sessionId: input };
    } else if (typeof input === 'string') {
      const tr = input.trim();
      globalThis.__cuaTarget = /^\d+$/.test(tr) ? { sessionId: Number(tr) } : (tr ? { user: tr } : {});
    } else if (typeof input === 'object') {
      const next = {};
      const sid = input.sessionId !== undefined ? input.sessionId : input.session;
      if (typeof sid === 'number') next.sessionId = sid;
      if (typeof input.user === 'string' && input.user.trim()) next.user = input.user.trim();
      globalThis.__cuaTarget = next;
    }
    return { sessionId: globalThis.__cuaTarget.sessionId ?? null, user: globalThis.__cuaTarget.user ?? null };
  }
  const cuaObj = {
    computer: { target: 'windows', launch_app: _launchAndBindApp },
    launchApp: _launchAndBindApp,
    target() { return { sessionId: (globalThis.__cuaTarget && globalThis.__cuaTarget.sessionId) ?? null, user: (globalThis.__cuaTarget && globalThis.__cuaTarget.user) ?? null }; },
    setTarget: _setCuaTarget,
    async ensureSession(opts) {
      const o = (opts && typeof opts === 'object') ? opts : (typeof opts === 'string' ? { user: opts } : {});
      const res = _cuaCall(Object.assign({}, o, { action: 'ensure_session' }));
      if (res && typeof res.session_id === 'number') _setCuaTarget(res.session_id);
      return res;
    },
    async rdp(opts) {
      const act = (opts && opts.action) ? String(opts.action) : 'status';
      if (act === 'ensure') return await cuaObj.ensureSession(opts);
      return _cuaCall(Object.assign({}, opts, { action: 'rdp', rdpAction: act }));
    },
    async sessions(opts) {
      const list = (_cuaCall({ action: 'sessions' })).sessions || [];
      if (opts && opts.emit === true) _pushTextBlock(JSON.stringify(list, null, 2), true);
      return list;
    },
    async move(xy, opts) { if (!Array.isArray(xy) || xy.length !== 2) throw new Error('cua.move expects [x, y]'); return _cuaCall({ action: 'move', x: xy[0], y: xy[1], windowId: opts && opts.windowId, screenshotId: opts && opts.screenshotId }); },
    async click(xy, opts) { if (!Array.isArray(xy) || xy.length !== 2) throw new Error('cua.click expects [x, y]'); return _cuaCall({ action: 'click', x: xy[0], y: xy[1], mouseButton: opts && opts.mouseButton, clickCount: opts && opts.clickCount, key: opts && opts.key, durationMs: opts && opts.durationMs, windowId: opts && opts.windowId, screenshotId: opts && opts.screenshotId }); },
    async pressKey(combo, opts) { return _cuaCall({ action: 'pressKey', key: String(combo), durationMs: opts && opts.durationMs, windowId: opts && opts.windowId }); },
    async initialize(opts) { return await cuaObj.getState(opts); },
    async help(opts) {
      const doc = _buildHelpText();
      if (!opts || opts.emit !== false) _pushTextBlock(doc, true);
      return doc;
    },
    async rewriteDocumentation(opts) { return await cuaObj.help(opts); },
    async getState(opts) {
      const res = _cuaCall({ action: 'getState' });
      const out = { apps: res.apps || [], browsers: res.browsers || [] };
      if (!opts || opts.emit !== false) _pushTextBlock(JSON.stringify(out, null, 2), true);
      return out;
    },
    async listApps(opts) {
      const apps = (_cuaCall({ action: 'listApps' })).apps || [];
      if (!opts || opts.emit !== false) _pushTextBlock(JSON.stringify(apps, null, 2), true);
      return apps;
    },
    async listWindows(opts) {
      const wins = (_cuaCall({ action: 'listWindows' })).windows || [];
      if (!opts || opts.emit !== false) _pushTextBlock(JSON.stringify(wins, null, 2), true);
      return wins;
    },
    async getApp(target, opts) {
      let res;
      if (typeof target === 'string') res = _cuaCall({ action: 'getApp', appTarget: target });
      else if (target && typeof target === 'object' && typeof target.windowId === 'number') res = _cuaCall({ action: 'getApp', windowId: target.windowId });
      else throw new Error('Pass { windowId: number } or an app/window name string to cua.getApp()');
      if (!opts || opts.emit !== false) {
        if (res.state) _pushTextBlock(res.state, true);
        _emitObs('initial_app_state', { windowId: res.windowId, title: res.title, state: res.state });
      }
      return _makeApp(res);
    },
    async listBrowsers(opts) {
      const browsers = (_cuaCall({ action: 'listBrowsers' })).browsers || [];
      if (!opts || opts.emit !== false) _pushTextBlock(JSON.stringify(browsers, null, 2), true);
      return browsers;
    },
    async getBrowser(opts) {
      const res = _cuaCall({ action: 'getBrowser', id: opts && opts.id, url: opts && opts.url });
      return {
        browserId: res.browserId,
        name: res.name,
        family: res.family,
        type: res.type || 'cdp',
        async documentation() { return res.documentation; },
      };
    },
    async createBrowserTab(browserId, url, opts) {
      const res = _cuaCall({ action: 'createBrowserTab', browserId: String(browserId), url: url ? String(url) : 'about:blank' });
      if (!opts || opts.emit !== false) {
        if (res.state) _pushTextBlock(res.state, true);
        _emitObs('initial_tab_state', { tabId: res.id, url: res.url, state: res.state });
      }
      return _makeTab(res);
    },
    async getTab(reference, opts) {
      const res = _cuaCall({ action: 'getTab', reference, browser: opts && opts.browser });
      if (!opts || opts.emit !== false) {
        if (res.state) _pushTextBlock(res.state, true);
        _emitObs('initial_tab_state', { tabId: res.id, url: res.url, state: res.state });
      }
      return _makeTab(res);
    },
    async listTabs(opts) {
      const tabs = (_cuaCall({ action: 'listTabs', browser: opts && opts.browser })).tabs || [];
      if (!opts || opts.emit !== false) _pushTextBlock(JSON.stringify(tabs, null, 2), true);
      return tabs;
    },
  };
  cuaObj.browsers = { list: (opts) => cuaObj.listBrowsers(opts), get: (opts) => cuaObj.getBrowser(opts) };
  function _skyWinId(win) {
    if (typeof win === 'number') return win;
    if (win && typeof win === 'object') {
      if (typeof win.id === 'number') return win.id;
      if (typeof win.windowId === 'number') return win.windowId;
      if (typeof win.hwnd === 'number') return win.hwnd;
    }
    throw new Error('sky requires a Window ({ id }) or numeric window id');
  }
  function _toSkyWin(w) {
    const id = typeof w.id === 'number' ? w.id : (typeof w.windowId === 'number' ? w.windowId : Number(w.hwnd));
    const out = { id, app: String(w.app || w.app_path || '') };
    if (w.title !== undefined && w.title !== null) out.title = String(w.title);
    return out;
  }
  const skyObj = {
    target: 'windows',
    sessions: cuaObj.sessions,
    get_target: cuaObj.target,
    set_target: cuaObj.setTarget,
    ensure_session: cuaObj.ensureSession,
    async list_windows() { return ((_cuaCall({ action: 'listWindows' })).windows || []).map(_toSkyWin); },
    async get_window(input) {
      const id = _skyWinId(input);
      const found = ((_cuaCall({ action: 'listWindows' })).windows || []).find((w) => w.hwnd === id || w.id === id || w.windowId === id);
      if (found) return _toSkyWin(found);
      const r = _cuaCall({ action: 'getApp', windowId: id });
      return { id: r.windowId, app: String((input && input.app) || r.app || ''), title: r.title || '' };
    },
    async list_apps() {
      const byApp = new Map();
      for (const w of ((_cuaCall({ action: 'listWindows' })).windows || [])) {
        const k = String(w.app_path || w.app || 'unknown');
        if (!byApp.has(k)) byApp.set(k, { id: k, displayName: String(w.app || k), isRunning: true, windows: [] });
        byApp.get(k).windows.push(_toSkyWin(w));
      }
      return Array.from(byApp.values());
    },
    async launch_app(input) {
      const r = await _launchAndBindApp(input);
      if (r && typeof r.windowId === 'number') return { id: r.windowId, app: String(r.matchedApp || r.app || ''), title: r.title || '' };
    },
    async get_window_state(input) {
      if (!input || !input.window) throw new Error('get_window_state requires { window }');
      const winId = _skyWinId(input.window), wantShot = input.include_screenshot !== false, wantText = Boolean(input.include_text), emit = input.emit !== false;
      let stateText = null, rawShots = [];
      if (wantShot && wantText) { const r = _cuaCall({ action: 'getAXStateAndScreenshot', windowId: winId, disableDiffing: true, base64: true, format: input.format, quality: input.quality }); stateText = r.state || ''; rawShots = r.screenshots || []; }
      else if (wantShot) { rawShots = (_cuaCall({ action: 'getScreenshot', windowId: winId, base64: true, format: input.format, quality: input.quality })).screenshots || []; }
      else if (wantText) { stateText = (_cuaCall({ action: 'getAXState', windowId: winId, disableDiffing: true })).state || ''; }
      if (emit && wantText && stateText !== null) _pushTextBlock(stateText, true);
      const mapped = _normalizeSortedRegions(rawShots);
      if (emit && wantShot) _emitWindowsRegions(mapped);
      const m0 = mapped.find((m) => m.region.zIndex === 0) || mapped[0];
      if (m0 && m0.region.id) globalThis.__cuaLastShotByWin[winId] = m0.region.id;
      const screenshots = mapped.map((m) => ({ id: m.region.id, zIndex: m.region.zIndex, width: m.region.width, height: m.region.height, originX: m.region.originX, originY: m.region.originY, url: 'data:' + (m.mimeType || 'image/jpeg') + ';base64,' + (m.rawB64 || '') }));
      return { window: typeof input.window === 'object' ? _toSkyWin(input.window) : { id: winId, app: '' }, accessibility: wantText ? { tree: stateText || '' } : null, screenshots };
    },
    async click(i) { const w = _skyWinId(i && i.window); if (typeof i.element_index === 'number') _cuaCall({ action: 'click', windowId: w, elementIndex: i.element_index, mouseButton: i.mouse_button, clickCount: i.click_count, key: i.key, durationMs: i.duration_ms }); else if (typeof i.x === 'number' && typeof i.y === 'number') _cuaCall({ action: 'click', windowId: w, x: i.x, y: i.y, mouseButton: i.mouse_button, clickCount: i.click_count, key: i.key, durationMs: i.duration_ms, screenshotId: i.screenshotId || globalThis.__cuaLastShotByWin[w] }); else throw new Error('sky.click requires element_index or x and y'); },
    async press_key(i) { _cuaCall({ action: 'pressKey', windowId: _skyWinId(i && i.window), key: String(i.key), durationMs: i.duration_ms }); },
    async type_text(i) { const req = { action: 'typeText', windowId: _skyWinId(i && i.window), text: String(i.text ?? '') }; if (typeof i.element_index === 'number') req.elementIndex = i.element_index; _cuaCall(req); },
    async scroll(i) { const w = _skyWinId(i && i.window), sid = i.screenshotId || globalThis.__cuaLastShotByWin[w], sx = Number(i.scrollX || 0), sy = Number(i.scrollY || 0); const base = typeof i.element_index === 'number' ? { elementIndex: i.element_index } : { x: i.x, y: i.y, screenshotId: sid }; if (sy !== 0) _cuaCall(Object.assign({ action: 'scroll', windowId: w, direction: sy > 0 ? 'down' : 'up', pixels: Math.abs(sy) }, base)); if (sx !== 0) _cuaCall(Object.assign({ action: 'scroll', windowId: w, direction: sx > 0 ? 'right' : 'left', pixels: Math.abs(sx) }, base)); },
    async set_value(i) { _cuaCall({ action: 'setValue', windowId: _skyWinId(i && i.window), elementIndex: i.element_index, value: String(i.value ?? '') }); },
    async drag(i) { const w = _skyWinId(i && i.window); _cuaCall({ action: 'drag', windowId: w, from: [i.from_x, i.from_y], to: [i.to_x, i.to_y], screenshotId: i.screenshotId || globalThis.__cuaLastShotByWin[w] }); },
    async perform_secondary_action(i) { _cuaCall({ action: 'performSecondaryAction', windowId: _skyWinId(i && i.window), elementIndex: i.element_index, secondaryAction: String(i.action) }); },
    async activate_window(i) { _cuaCall({ action: 'focus', windowId: _skyWinId(i && i.window) }); },
    async maximize_window(i) { _cuaCall({ action: 'maximize', windowId: _skyWinId(i && i.window) }); },
    async minimize_window(i) { _cuaCall({ action: 'minimize', windowId: _skyWinId(i && i.window) }); },
    async restore_window(i) { _cuaCall({ action: 'restore', windowId: _skyWinId(i && i.window) }); },
    async close_window(i) { _cuaCall({ action: 'close', windowId: _skyWinId(i && i.window) }); },
  };
  globalThis.cua = cuaObj;
  globalThis.sky = skyObj;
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

fn register_host<'js>(ctx: &rquickjs::Ctx<'js>, state: &HostState, stdout_buf: &OutputBuffer, stderr_buf: &OutputBuffer, exit_override: &ExitSlot, out_hook: OutputHook, err_hook: OutputHook) -> rquickjs::Result<()> {
    let globals = ctx.globals();
    let cwd_arc = &state.cwd;

    let sink = |buf: &OutputBuffer, hook: OutputHook| -> OutputSink {
        if let Some(hook) = hook { return hook; }
        let buf = buf.clone();
        Arc::new(move |data| buf.lock().unwrap().extend_from_slice(data))
    };
    let outputs = [sink(stdout_buf, out_hook), sink(stderr_buf, err_hook)];
    for (text, bytes, emit) in [
        ("__host_stdout", "__host_stdout_bytes", outputs[0].clone()),
        ("__host_stderr", "__host_stderr_bytes", outputs[1].clone()),
    ] {
        let write_text = emit.clone();
        globals.set(text, Function::new(ctx.clone(), move |s: String| write_text(s.as_bytes()))?)?;
        globals.set(bytes, Function::new(ctx.clone(), move |c: rquickjs::Ctx<'js>, a: rquickjs::TypedArray<'js, u8>| {
            // Hooks synchronously consume bytes without re-entering JS.
            let data = unsafe { a.as_bytes() }.ok_or_else(|| rquickjs::Exception::throw_message(&c, "detached buffer"))?;
            emit(data);
            Ok::<_, rquickjs::Error>(data.len())
        })?)?;
    }
    let ex_c = exit_override.clone();
    globals.set(
        "__host_exit",
        Function::new(ctx.clone(), move |code: i32| {
            if let Ok(mut slot) = ex_c.lock() {
                *slot = Some(if code < 0 { 1 } else { code as u32 });
            }
        }),
    )?;

    globals.set(
        "__host_b64_encode_str",
        Function::new(ctx.clone(), |s: String| b64_encode(s.as_bytes())),
    )?;
    globals.set(
        "__host_b64_decode_text",
        Function::new(ctx.clone(), |s: String| match b64_decode(&s) {
            Ok(bytes) => ok_str(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) => err_str(e),
        }),
    )?;

    let c_read = cwd_arc.clone();
    globals.set(
        "__host_fs_read",
        Function::new(ctx.clone(), move |p: String| {
            match fs::read_to_string(resolve_path(&c_read.lock().unwrap(), &p)) {
                Ok(s) => ok_str(s),
                Err(e) => err_str(e),
            }
        }),
    )?;
    let c_write = cwd_arc.clone();
    globals.set(
        "__host_fs_write",
        Function::new(ctx.clone(), move |p: String, s: String| {
            match fs::write(resolve_path(&c_write.lock().unwrap(), &p), s.as_bytes()) {
                Ok(()) => ok_str(String::new()),
                Err(e) => err_str(e),
            }
        }),
    )?;
    let c_append = cwd_arc.clone();
    globals.set(
        "__host_fs_append",
        Function::new(ctx.clone(), move |p: String, s: String| {
            match OpenOptions::new()
                .create(true)
                .append(true)
                .open(resolve_path(&c_append.lock().unwrap(), &p))
            {
                Ok(mut f) => match f.write_all(s.as_bytes()) {
                    Ok(()) => ok_str(String::new()),
                    Err(e) => err_str(e),
                },
                Err(e) => err_str(e),
            }
        }),
    )?;
    let c_proc = cwd_arc.clone();
    let proc_env = state.env_changes.clone();
    globals.set(
        "__host_proc_run",
        Function::new(ctx.clone(), move |req_json: String| {
            match crate::win_runas::run_native_proc_json(&req_json, &c_proc.lock().unwrap(), &proc_env.lock().unwrap()) {
                Ok(resp) => ok_str(resp),
                Err(e) => err_str(e),
            }
        }),
    )?;
    globals.set(
        "__host_proc_sessions",
        Function::new(ctx.clone(), host_proc_sessions_json),
    )?;
    let c_copy = cwd_arc.clone();
    globals.set(
        "__host_fs_copy",
        Function::new(ctx.clone(), move |src: String, dst: String| {
            let cwd = c_copy.lock().unwrap();
            match fs::copy(resolve_path(&cwd, &src), resolve_path(&cwd, &dst)) {
                Ok(_) => ok_str(String::new()),
                Err(e) => err_str(e),
            }
        }),
    )?;
    let c_exists = cwd_arc.clone();
    globals.set(
        "__host_fs_exists",
        Function::new(ctx.clone(), move |p: String| resolve_path(&c_exists.lock().unwrap(), &p).exists()),
    )?;
    let c_mkdir = cwd_arc.clone();
    globals.set(
        "__host_fs_mkdir",
        Function::new(ctx.clone(), move |p: String| {
            match fs::create_dir_all(resolve_path(&c_mkdir.lock().unwrap(), &p)) {
                Ok(()) => ok_str(String::new()),
                Err(e) => err_str(e),
            }
        }),
    )?;
    let c_rm = cwd_arc.clone();
    globals.set(
        "__host_fs_rm",
        Function::new(ctx.clone(), move |p: String| {
            let path = resolve_path(&c_rm.lock().unwrap(), &p);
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
    )?;

    let c_cwd = cwd_arc.clone();
    globals.set(
        "__host_env_cwd",
        Function::new(ctx.clone(), move || c_cwd.lock().unwrap().to_string_lossy().into_owned()),
    )?;
    globals.set(
        "__host_env_temp",
        Function::new(ctx.clone(), || {
            crate::sftp::default_transfer_dir()
                .to_string_lossy()
                .into_owned()
        }),
    )?;

    let c_hash = cwd_arc.clone();
    globals.set(
        "__host_hash_sha256_file",
        Function::new(ctx.clone(), move |p: String| {
            let run = || -> std::io::Result<String> {
                let mut file = fs::File::open(resolve_path(&c_hash.lock().unwrap(), &p))?;
                let mut h = Sha256::new();
                std::io::copy(&mut file, &mut h)?;
                Ok(hex::encode(h.finalize()))
            };
            match run() { Ok(digest) => ok_str(digest), Err(e) => err_str(e) }
        }),
    )?;

    globals.set(
        "__host_net_resolve",
        Function::new(ctx.clone(), |host: String| match crate::qjs_net::dns_resolve(&host) {
            Ok(list) => ok_str(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string())),
            Err(e) => err_str(e),
        }),
    )?;
    globals.set(
        "__host_net_tcp_ping",
        Function::new(ctx.clone(), |host: String, port: i32, timeout_ms: i32| {
            if !(1..=65535).contains(&port) {
                return false;
            }
            crate::qjs_net::tcp_ping(&host, port as u16, timeout_ms.max(50) as u64)
        }),
    )?;
    globals.set(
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
    )?;
    globals.set(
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
    )?;
    globals.set(
        "__host_cua_json",
        Function::new(ctx.clone(), |req_json: String| {
            match dispatch_cua_json_with_target(&req_json) {
                Ok(resp_json) => ok_str(resp_json),
                Err(e) => err_str(e),
            }
        }),
    )?;
    globals.set(
        "__host_http_request",
        Function::new(ctx.clone(), |req_json: String| {
            match crate::qjs_net::http_request_json(&req_json) {
                Ok(resp_json) => ok_str(resp_json),
                Err(e) => err_str(e),
            }
        }),
    )?;

    qjs_host::register(ctx, state, outputs)
}

fn bootstrap(ctx: &rquickjs::Ctx<'_>, args: &[String], input: &[u8], std: bool, tty: [bool; 3]) -> Result<(), String> {
    let init = || -> rquickjs::Result<()> {
        let g = ctx.globals();
        g.set("__host_platform", if cfg!(windows) { "win32" } else { env::consts::OS })?;
        g.set("__host_tty", ctx.json_parse(serde_json::to_vec(&tty).unwrap())?)?;
        g.set("ARGS", ctx.json_parse(serde_json::to_vec(args).unwrap())?)?;
        g.set("STDIN", String::from_utf8_lossy(input).as_ref())?;
        g.set("__host_input", rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), input)?)?;
        g.set("__filename", Value::new_undefined(ctx.clone()))?;
        g.set("__dirname", Value::new_undefined(ctx.clone()))?;
        ctx.eval::<(), _>(BOOTSTRAP_JS)?;
        ctx.eval::<(), _>(include_str!("qjs_path.js"))?;
        ctx.eval::<(), _>(include_str!("qjs_web.js"))?;
        ctx.eval::<(), _>(include_str!("qjs_runtime.js"))?;
        if std {
            ctx.eval::<(), _>("Object.assign(globalThis, {std: require('std'), os: require('os'), bjson: require('bjson')})")?;
        }
        Ok(())
    };
    init().catch(ctx).map_err(|e| format!("bootstrap: {e}"))
}

fn pump_events(
    ctx: &rquickjs::Ctx<'_>,
    quit: impl Fn() -> bool,
) -> Result<(), String> {
    while !quit() {
        ctx.drain_jobs().map_err(|e| e.to_string())?;
        if quit() { break; }
        let network = ctx.eval::<i32, _>("__qjs_poll_fetch()").catch(ctx).map_err(|e| e.to_string())?;
        if network < 0 { continue; } // Fetch settlement queued JS jobs.
        let wait = ctx.eval::<i32, _>("__pumpTimers()").catch(ctx).map_err(|e| e.to_string())?;
        if wait < 0 && network == 0 { break; }
        if wait != 0 {
            let sleep: Function = ctx.globals().get("__host_wait").map_err(|e| e.to_string())?;
            sleep.call::<_, ()>((wait,)).catch(ctx).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn evaluate(
    ctx: &rquickjs::Ctx<'_>, state: &HostState, exit: &ExitSlot,
    source: &QjsSource, input: &[u8], module: Option<bool>,
) -> Result<(), String> {
    let (code, name, print) = match source {
        QjsSource::Stdin => (input.to_vec(), None, false),
        QjsSource::Eval { code, print_result } => (code.as_bytes().to_vec(), None, *print_result),
        QjsSource::File(raw) => {
            let path = resolve_path(&state.cwd.lock().unwrap(), raw);
            let code = fs::read(&path).map_err(|e| format!("cannot read '{}': {e}", path.display()))?;
            let path = qjs_host::canonical(&path).map_err(|e| format!("cannot resolve '{}': {e}", path.display()))?;
            (code, Some(path.to_string_lossy().into_owned()), false)
        }
    };
    let _file = name.clone().map(|name| state.script(name));
    let g = ctx.globals();
    let is_module = module.unwrap_or_else(|| name.as_ref().is_some_and(|name| name.ends_with(".mjs")));
    let eval = || -> rquickjs::Result<_> {
        g.set("__filename", name.as_deref())?;
        let dirname = name.as_deref().and_then(|n| Path::new(n).parent()).map(Path::to_string_lossy);
        g.set("__dirname", dirname.as_deref())?;
        if is_module {
            let promise = qjs_modules::evaluate_module(ctx, name.as_deref(), code)?;
            return Ok(Some(promise));
        }
        let mut opts = rquickjs::context::EvalOptions::default();
        opts.filename = name;
        let result: Value = ctx.eval_with_options(code, opts)?;
        if print {
            let fmt: Function = g.get("__dropbear_fmt")?;
            let text: String = fmt.call((result.clone(),))?;
            let out: Function = g.get("print")?;
            out.call::<_, ()>((text,))?;
        }
        Ok(result.into_promise())
    };
    let promise: Option<rquickjs::Promise> = eval().catch(ctx).map_err(|e| e.to_string())?;
    pump_events(ctx, || exit.lock().unwrap().is_some())?;
    if let Some(promise) = promise {
        promise.result::<Value>().ok_or("unsettled promise with no pending jobs or timers")?
            .catch(ctx).map_err(|e| e.to_string())?;
    }
    Ok(())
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
    execute_inner(parsed, stdin_bytes, extra_env, hooks, None, [false; 3])
}

fn execute_inner(
    parsed: &QjsParsedArgs,
    stdin_bytes: Vec<u8>,
    extra_env: &HashMap<String, String>,
    hooks: Option<QjsStreamHooks>,
    repl: Option<&mut dyn std::io::BufRead>,
    tty: [bool; 3],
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
    let state = HostState::new(base_cwd, extra_env, tty[0]);

    let exit_override: ExitSlot = Arc::default();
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
    rt.set_memory_limit(parsed.options.memory_limit.unwrap_or(MAX_MEMORY_BYTES));
    rt.set_max_stack_size(parsed.options.stack_size.unwrap_or(MAX_STACK_BYTES));
    install_loader(&rt, &state);
    let exiting = exit_override.clone();
    rt.set_interrupt_handler(Some(Box::new(move || exiting.lock().unwrap().is_some())));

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
    let exit_code: u32 = ctx.with(|ctx| {
        let out_hook = hooks.as_ref().and_then(|h| h.on_stdout.clone());
        let err_hook = if parsed.merge_stderr { out_hook.clone() } else { hooks.as_ref().and_then(|h| h.on_stderr.clone()) };
        if let Err(e) = register_host(&ctx, &state, &stdout_buf, &stderr_buf, &exit_override, out_hook.clone(), err_hook.clone()).catch(&ctx) {
            stderr_buf.lock().unwrap().extend_from_slice(format!("qjs host setup: {e}\n").as_bytes());
            return 1;
        }

        let exiting = || *exit_override.lock().unwrap();
        let has_repl = repl.is_some() || parsed.options.interactive;
        let stdin_is_code = matches!(parsed.source, QjsSource::Stdin);
        let input = if stdin_is_code { &[][..] } else { &stdin_bytes };
        let run = || -> Result<(), String> {
            bootstrap(&ctx, &parsed.script_args, input, parsed.options.std, tty)?;
            for file in &parsed.options.includes {
                evaluate(&ctx, &state, &exit_override, &QjsSource::File(file.clone()), &[], None)?;
                if exiting().is_some() { return Ok(()); }
            }
            if !stdin_is_code || !has_repl {
                evaluate(&ctx, &state, &exit_override, &parsed.source, &stdin_bytes, parsed.options.module)?;
            }
            Ok(())
        };
        let report = |e: String| {
            let line = format!("qjs: {e}\n");
            if let Some(hook) = &err_hook { hook(line.as_bytes()); }
            else { stderr_buf.lock().unwrap().extend_from_slice(line.as_bytes()); }
        };
        if let Err(e) = run() {
            if let Some(code) = exiting() { return code; }
            report(e);
            if !has_repl { return 1; }
        }
        if has_repl && exiting().is_none() {
            let mut buffered = std::io::Cursor::new(stdin_bytes.as_slice());
            let reader: &mut dyn std::io::BufRead = match repl { Some(r) => r, None => &mut buffered };
            let mut line = String::new();
            while exiting().is_none() {
                if tty[0] {
                    if let Some(hook) = &out_hook { hook(b"qjs> "); }
                }
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) if line.trim().is_empty() => continue,
                    Ok(_) => (),
                    Err(e) => { report(e.to_string()); return 1; }
                }
                let cmd = QjsSource::Eval { code: line.clone(), print_result: true };
                if let Err(e) = evaluate(&ctx, &state, &exit_override, &cmd, &[], Some(false)) {
                    if exiting().is_none() { report(e); }
                }
            }
        }
        exiting().unwrap_or(0)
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
    use std::io::{IsTerminal, Read};
    let parsed = match parse_qjs_args(cli_args) {
        Ok(p) => p,
        Err(e) => { eprintln!("{}", e); return 2; }
    };
    let tty = [std::io::stdin().is_terminal(), std::io::stdout().is_terminal(), std::io::stderr().is_terminal()];
    let interactive = parsed.options.interactive || (parsed.implicit_stdin && tty[0]);
    let mut stdin_bytes = Vec::new();
    let mut stdin = std::io::stdin().lock();
    if parsed.read_stdin && !(interactive && matches!(parsed.source, QjsSource::Stdin)) {
        if let Err(e) = stdin.read_to_end(&mut stdin_bytes) {
            eprintln!("qjs: stdin: {e}");
            return 1;
        }
    }
    let hooks = interactive.then(|| QjsStreamHooks {
        on_stdout: Some(Arc::new(|bytes| {
            let mut stdout = std::io::stdout().lock();
            let _ = stdout.write_all(bytes).and_then(|_| stdout.flush());
        })),
        on_stderr: Some(Arc::new(|bytes| { let _ = std::io::stderr().write_all(bytes); })),
    });
    let repl = interactive.then_some(&mut stdin as &mut dyn std::io::BufRead);
    let out = execute_inner(&parsed, stdin_bytes, &HashMap::new(), hooks, repl, tty);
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
fn skip_js_string_or_comment(bytes: &[u8], mut i: usize) -> Option<usize> {
    let len = bytes.len();
    if i >= len { return None; }
    let b = bytes[i];
    if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
        i += 2;
        while i < len && bytes[i] != b'\n' { i += 1; }
        return Some(i);
    }
    if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
        i += 2;
        while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') { i += 1; }
        return Some((i + 2).min(len));
    }
    if b == 0x27 || b == 0x22 || b == 0x60 {
        let q = b;
        i += 1;
        while i < len {
            if bytes[i] == b'\\' { i = (i + 2).min(len); continue; }
            if bytes[i] == q { return Some(i + 1); }
            i += 1;
        }
        return Some(len);
    }
    None
}

fn split_top_level_js(s: &str, sep: u8) -> Vec<&str> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth: i32 = 0;
    while i < len {
        if let Some(next) = skip_js_string_or_comment(bytes, i) { i = next; continue; }
        let b = bytes[i];
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            _ if b == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

fn split_first_top_level_assign(s: &str) -> (&str, Option<&str>) {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth: i32 = 0;
    while i < len {
        if let Some(next) = skip_js_string_or_comment(bytes, i) { i = next; continue; }
        let b = bytes[i];
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b'=' if depth == 0 => {
                let prev = if i > 0 { bytes[i - 1] } else { 0 };
                let next = if i + 1 < len { bytes[i + 1] } else { 0 };
                if !matches!(prev, b'=' | b'!' | b'<' | b'>') && next != b'=' && next != b'>' {
                    return (&s[..i], Some(&s[i + 1..]));
                }
            }
            _ => {}
        }
        i += 1;
    }
    (s, None)
}

fn is_plain_js_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && is_ident_start(b[0]) && b[1..].iter().all(|&c| is_ident_cont(c))
}

fn collect_destructure_idents(pat: &str, out: &mut Vec<String>) {
    let (lhs_raw, _) = split_first_top_level_assign(pat.trim());
    let lhs = lhs_raw.trim().strip_prefix("...").unwrap_or(lhs_raw.trim()).trim();
    if lhs.is_empty() { return; }
    if is_plain_js_ident(lhs) {
        if !out.iter().any(|x| x == lhs) { out.push(lhs.to_string()); }
        return;
    }
    if lhs.starts_with('{') && lhs.ends_with('}') {
        let inner = &lhs[1..lhs.len() - 1];
        for prop in split_top_level_js(inner, b',') {
            let pt = prop.trim();
            if pt.is_empty() { continue; }
            if let Some(rest) = pt.strip_prefix("...") {
                collect_destructure_idents(rest, out);
                continue;
            }
            let cols = split_top_level_js(pt, b':');
            if cols.len() >= 2 {
                let rhs_pat = pt[cols[0].len() + 1..].trim();
                collect_destructure_idents(rhs_pat, out);
            } else {
                collect_destructure_idents(pt, out);
            }
        }
    } else if lhs.starts_with('[') && lhs.ends_with(']') {
        let inner = &lhs[1..lhs.len() - 1];
        for elem in split_top_level_js(inner, b',') {
            let et = elem.trim();
            if !et.is_empty() {
                collect_destructure_idents(et, out);
            }
        }
    }
}

fn try_rewrite_top_level_decl(code: &str, start: usize, kw_len: usize) -> Option<(usize, String)> {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let after_kw = start + kw_len;
    if after_kw >= len || !bytes[after_kw].is_ascii_whitespace() { return None; }
    let mut p = after_kw;
    while p < len && bytes[p].is_ascii_whitespace() { p += 1; }
    if p >= len || (!is_ident_start(bytes[p]) && bytes[p] != b'{' && bytes[p] != b'[') { return None; }

    let body_start = p;
    let mut j = p;
    let mut sub_depth: i32 = 0;
    let mut last_sig: u8 = 0;
    while j < len {
        if let Some(next) = skip_js_string_or_comment(bytes, j) { last_sig = b'"'; j = next; continue; }
        let b = bytes[j];
        if sub_depth == 0 && b == b';' { break; }
        if sub_depth == 0 && b == b'\n' {
            let line_continues = matches!(last_sig, b',' | b'=' | b'+' | b'-' | b'*' | b'|' | b'&' | b'?' | b':');
            if !line_continues {
                let mut k = j + 1;
                while k < len && matches!(bytes[k], b' ' | b'\t' | b'\r') { k += 1; }
                if k >= len || !matches!(bytes[k], b'.' | b'?' | b':' | b'|' | b'&' | b'+' | b'-' | b'*' | b'=' | b',') {
                    break;
                }
            }
        }
        match b {
            b'(' | b'[' | b'{' => { sub_depth += 1; last_sig = b; }
            b')' | b']' | b'}' => { sub_depth = (sub_depth - 1).max(0); last_sig = b; }
            _ if !b.is_ascii_whitespace() => { last_sig = b; }
            _ => {}
        }
        j += 1;
    }
    let decl_slice = code[body_start..j].trim();
    if decl_slice.is_empty() { return None; }
    let items = split_top_level_js(decl_slice, b',');
    let all_plain = items.iter().all(|it| {
        let (lhs, _) = split_first_top_level_assign(it.trim());
        is_plain_js_ident(lhs.trim())
    });
    if all_plain {
        if items.len() == 1 {
            let (lhs, rhs_opt) = split_first_top_level_assign(items[0].trim());
            let id = lhs.trim();
            let rep = match rhs_opt {
                Some(rhs) => format!("globalThis.{} = {}", id, rhs.trim()),
                None => format!("globalThis.{} = undefined", id),
            };
            return Some((j, rep));
        }
        let mut assigns = Vec::with_capacity(items.len());
        for it in items {
            let (lhs, rhs_opt) = split_first_top_level_assign(it.trim());
            let id = lhs.trim();
            match rhs_opt {
                Some(rhs) => assigns.push(format!("globalThis.{} = {}", id, rhs.trim())),
                None => assigns.push(format!("globalThis.{} = undefined", id)),
            }
        }
        return Some((j, format!("({})", assigns.join(", "))));
    }

    let mut bound = Vec::new();
    for it in items {
        collect_destructure_idents(it, &mut bound);
    }
    if bound.is_empty() { return None; }
    let hoist: Vec<String> = bound.iter().map(|id| format!("globalThis.{0} = {0}", id)).collect();
    let end_with_semi = if j < len && bytes[j] == b';' { j + 1 } else { j };
    Some((end_with_semi, format!("{}; {};", code[start..j].trim_end(), hoist.join("; "))))
}

pub fn rewrite_repl_code_candidates(code: &str) -> (String, Option<String>) {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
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
            let mut handled_decl = false;
            for kw in ["const", "let", "var"] {
                if code[i..].starts_with(kw) {
                    if let Some((end_idx, rep)) = try_rewrite_top_level_decl(code, i, kw.len()) {
                        edits.push((i, end_idx, rep));
                        i = end_idx;
                        if i < len && bytes[i] == b';' {
                            at_stmt_start = true;
                            prev_can_start_regex = true;
                            i += 1;
                        }
                        handled_decl = true;
                    }
                    break;
                }
            }
            if handled_decl { continue; }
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
    let mut rewritten = String::with_capacity(code.len() + edits.len() * 16);
    let mut cursor = 0usize;
    let mut mapped_last_start: Option<usize> = None;
    for (s, e, rep) in &edits {
        let s = *s; let e = *e;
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
    rt.set_memory_limit(MAX_MEMORY_BYTES);
    rt.set_max_stack_size(MAX_STACK_BYTES);
    let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
    let out_b = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_b = Arc::new(Mutex::new(Vec::<u8>::new()));
    let state = HostState::new(env::current_dir().map_err(|e| e.to_string())?, &HashMap::new(), false);
    install_loader(&rt, &state);
    ctx.with(|c| -> Result<(), String> {
        register_host(&c, &state, &out_b, &err_b, &Arc::default(), None, None).catch(&c).map_err(|e| e.to_string())?;
        bootstrap(&c, &[], b"", false, [false; 3])?;
        c.globals().set("__inCuaRepl", true).map_err(|e| e.to_string())?;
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
        c.eval::<(), _>("globalThis.__inCuaRepl = true; globalThis.__cuaEmittedBlocks = []; globalThis.__cuaObservations = []; globalThis.__cuaSuppressReturnEcho = false; globalThis.__cuaReplDone = false; globalThis.__cuaReplErr = null; globalThis.__cuaReplVal = undefined;").catch(&c).map_err(|e| format!("{}", e))?;
        let runner_fn: Function = if let Some(ref with_ret) = return_cand {
            match c.eval::<Function, _>(build_async_runner_script(with_ret).as_bytes()).catch(&c) {
                Ok(f) => f,
                Err(_) => c.eval::<Function, _>(build_async_runner_script(&rewritten).as_bytes()).catch(&c).map_err(|e| format!("{}", e))?,
            }
        } else {
            c.eval::<Function, _>(build_async_runner_script(&rewritten).as_bytes()).catch(&c).map_err(|e| format!("{}", e))?
        };
        let _ = c.globals().set("__cuaActiveRunner", runner_fn);
        c.eval::<(), _>("(globalThis.__cuaActiveRunner)().then((v) => { globalThis.__cuaReplVal = v; globalThis.__cuaReplDone = true; }, (e) => { globalThis.__cuaReplErr = __dropbear_fmt(e); globalThis.__cuaReplDone = true; }); delete globalThis.__cuaActiveRunner;").catch(&c).map_err(|e| format!("{}", e))?;
        let done = || c.globals().get::<_, bool>("__cuaReplDone").expect("REPL completion flag");
        pump_events(&c, done)?;
        if !done() { return Err("unsettled REPL promise with no pending jobs or timers".to_string()); }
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
    fn qjs_modules_and_host_state() {
        let dir = env::temp_dir().join(format!("db-qjs-modules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("node_modules/fixture")).unwrap();
        for (file, source) in [
            ("sub/a.cjs", "exports.a = 40; exports.b = require('./b').b;"),
            ("sub/b.js", "exports.b = require('./a').a + require('./data').plus;"),
            ("sub/data.json", r#"{"plus":2}"#),
            ("sub/index.mjs", "export const answer = 42;"),
            ("node_modules/fixture/package.json", r#"{"main":"entry"}"#),
            ("node_modules/fixture/entry.js", "module.exports = require('../../sub/a').b;"),
            ("include.js", "globalThis.markers = []; markers.push('a');"),
            ("continue.js", "markers.push('b');"),
            ("main.mjs", r#"
                import path, {posix, win32} from 'node:path';
                import {sleepAsync} from 'qjs:os';
                import {sprintf} from 'std';
                if (path !== require('path') || win32.normalize('C:/a/../b') !== 'C:\\b' ||
                    posix.relative('/a/b', '/a/c') !== '../c' || require('fixture') !== 42) throw Error('module resolution');
                const {answer} = await import('./sub');
                if (!import.meta.url.endsWith('/main.mjs')) throw Error('module URL');
                await sleepAsync(2);
                print(markers.join('') + '|' + sprintf('%d', answer));
                setTimeout(() => { print('done'); exit(7); }, 1);
                setTimeout(() => print('late'), 1000);
            "#),
        ] {
            fs::write(dir.join(file), source).unwrap();
        }
        let args = ["-C", dir.to_str().unwrap(), "-I", "include.js", "-I", "continue.js",
                    "--std", "--memory-limit", "64M", "--stack-size", "2M", "main.mjs"].map(str::to_string);
        let out = execute_qjs(&parse_qjs_args(&args).unwrap(), vec![], &HashMap::new());
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(out.exit_code, 7, "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.stdout, b"ab|42\ndone\n");
    }

    #[test]
    fn qjs_descriptor_offsets_and_web_primitives() {
        let dir = env::temp_dir().join(format!("db-qjs-fds-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("nested")).unwrap();
        let args = ["-C", dir.to_str().unwrap(), "-e", r#"
            const check = (yes, label) => { if (!yes) throw Error(label); };
            env.chdir('nested');
            env.set('DBQJS_INNER','on');
            check(env.all().DBQJS_INNER === 'on', 'env state');
            const std = require('qjs:std'), os = require('qjs:os');
            const err = {};
            check(std.open('not-found', 'r', err) === null && err.errno === std.Error.ENOENT, 'std errno');
            const [current, osError] = os.getcwd();
            check(current === env.cwd() && osError === 0, 'os getcwd');
            const pipe = std.popen('echo pipe-data', 'r');
            check(pipe.getline() === 'pipe-data' && pipe.close() === 0, 'popen');
            const fd = fs.open('file.bin','w+');
            const buf = new Uint8Array([255, 1, 2, 3, 0]);
            check(fs.write(fd, buf, 1, 3) === 3, 'write view');
            check(fs.read(fd, buf, 0, 2, 1) === 2 && String(buf) === '2,3,2,3,0', 'positional read');
            check(fs.seek(fd, 0, 1) === 3, 'offset unchanged');
            check(fs.fstat(fd).size === 3, 'fd stat');
            fs.fsync(fd); fs.close(fd);
            let bad = false;
            try { fs.read(fd, 1); } catch (e) { bad = e.message.includes('descriptor'); }
            check(bad && String(fs.readBytes('file.bin')) === '1,2,3', 'closed fd and bytes');
            check(fs.glob('**/*.bin').length === 1 && fs.lstat('file.bin').is_file, 'pattern');
            const url = new URL('../a?x=a+b&x=c', 'https://example.org:443/p/q/');
            url.searchParams.set('y', '雪');
            check(url.href === 'https://example.org/p/a?x=a+b&x=c&y=%E9%9B%AA', 'url');
            check([...url.searchParams].length === 3 && url.searchParams.get('x') === 'a b', 'query');
            const e = new TextEncoder(), d = new TextDecoder();
            const u = e.encode('雪');
            check(d.decode(u.subarray(0, 2), {stream:true}) === '' && d.decode(u.subarray(2)) === '雪', 'UTF-8 streaming');
            check(e.encodeInto('雪', new Uint8Array(2)).read === 0, 'partial UTF-8');
            check(crypto.getRandomValues(new Uint32Array(3)).length === 3 && crypto.randomUUID()[14] === '4', 'crypto');
            const obj = {}; obj.self = obj;
            const bjson = require('qjs:bjson');
            const roundtrip = bjson.read(bjson.write(obj));
            check(roundtrip.self === roundtrip, 'bjson references');
            print('ok');
        "#].map(str::to_string);
        let out = execute_qjs(&parse_qjs_args(&args).unwrap(), vec![], &HashMap::new());
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(out.exit_code, 0, "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(out.stdout, b"ok\n");
    }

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
    fn test_cua_repl_native_contracts() {
        let (_rt, ctx, out_b, err_b) = init_persistent_repl_runtime().unwrap();

        // Turn 1 emits zero unrequested boilerplate documentation
        let t1 = eval_on_repl_context(
            &ctx,
            &out_b,
            &err_b,
            "let counter = await Promise.resolve(40); counter + 2",
        )
        .unwrap();
        assert_eq!(t1.value.as_deref(), Some("42"));
        assert_eq!(t1.content, vec![ReplContentBlock::Text("42".to_string())]);

        let t2 = eval_on_repl_context(&ctx, &out_b, &err_b, "counter += 8; counter").unwrap();
        eval_on_repl_context(&ctx, &out_b, &err_b, "let mA = [1, 2], mB, mC = 9; mB = 5;").unwrap();
        eval_on_repl_context(&ctx, &out_b, &err_b, "const { dx, dy: [dz = 7, ...drest] } = { dx: 10, dy: [20, 30, 40] };").unwrap();
        let t_hoist = eval_on_repl_context(&ctx, &out_b, &err_b, "JSON.stringify([mA.length, mB, mC, dx, dz, drest])").unwrap();
        assert_eq!(t_hoist.value.as_deref(), Some("[2,5,9,10,20,[30,40]]")); // Multi-declarator let/var
        assert_eq!(t2.content, vec![ReplContentBlock::Text("48".to_string())]);

        let t_help = eval_on_repl_context(&ctx, &out_b, &err_b, "await cua.help()").unwrap();
        let ReplContentBlock::Text(ref help_txt) = t_help.content[0] else {
            panic!("expected help text");
        };
        assert!(help_txt.contains("DropbearWin CUA / @oai/sky Quick Reference"));

        let setup_mock = r#"
            const fakeJpg = base64.encode(new Uint8Array([0xFF, 0xD8, 0xFF, 0xE0]));
            const fakePng = base64.encode(new Uint8Array([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]));
            const calls = [];
            globalThis.__cuaTransportOverride = (req) => {
                calls.push(req);
                if (req.action === 'ensure_session') { return { ok: true, created: true, session_id: 9, user: req.user, state: 'Active' }; }
                if (req.action === 'sessions') {
                    return { ok: true, sessions: [{ session_id: 2, username: 'zcode', state: 'Active' }] };
                }
                if (req.action === 'getApp') {
                    return { windowId: 777, app: req.appTarget || 'Calc', title: 'Calculator', state: 'Window hwnd=777 "Calculator"\n  [1] Button "Seven" actions=["Invoke"] (0,0,40x40)\n' };
                }
                if (req.action === 'getTab') {
                    return { id: '9222:t2', browserId: 'cdp:9222', title: 'Docs', url: 'https://example.com/docs/b', state: 'Page "Docs"\n' };
                }
                if (req.action === 'getScreenshot') {
                    if (globalThis.__multiRegionMode) {
                        return {
                            screenshots: [
                                { id: 'popup-888', zIndex: 1, base64_jpeg: fakeJpg, mime_type: 'image/jpeg', width: 120, height: 200 },
                                { id: 'win-777', zIndex: 0, base64_jpeg: fakeJpg, mime_type: 'image/jpeg', width: 400, height: 500 }
                            ]
                        };
                    }
                    return { screenshots: [{ id: 'win-777', zIndex: 0, base64_jpeg: fakeJpg, mime_type: 'image/jpeg', width: 400, height: 500 }] };
                }
                if (req.action === 'getAXStateAndScreenshot') {
                    if (globalThis.__multiRegionMode) {
                        return {
                            state: 'Window hwnd=777\n',
                            screenshots: [
                                { id: 'win-777', zIndex: 0, base64_jpeg: fakeJpg, mime_type: 'image/jpeg', width: 400, height: 500 },
                                { id: 'popup-888', zIndex: 1, base64_jpeg: fakeJpg, mime_type: 'image/jpeg', width: 120, height: 200 }
                            ]
                        };
                    }
                    return { state: 'Window hwnd=777\n', screenshots: [{ id: 'win-777', zIndex: 0, base64_png: fakePng, mime_type: 'image/png', width: 400, height: 500 }] };
                }
                return { ok: true };
            };
            cua.setTarget(2);
            const sessList = await cua.sessions();
            const app = await cua.getApp("Calculator");
            globalThis.__multiRegionMode = false;
            const singleShot = await app.getScreenshot();
            const silentShot = await app.getScreenshot({ emit: false });
            const singleCombo = await app.getAXStateAndScreenshot({ format: 'png' });
            globalThis.__multiRegionMode = true;
            const multiShot = await app.getScreenshot();
            const multiCombo = await app.getAXStateAndScreenshot();

            await app.scroll(1, "down", 180);
            await app.paste("<b>x</b>", { format: "html" });
            await app.click(1, { key: "ctrl", durationMs: 60 });
            const tab = await cua.getTab({ url: "docs/b" }, { emit: false });
            const ens = await cua.ensureSession({ user: 'yunchuan', password: 'pw' }); const ensSid = cua.target().sessionId; const ensZero = await cua.ensureSession(); cua.setTarget(null); if (ensZero.session_id !== 9) throw new Error('zero-arg ensureSession failed');

            nodeRepl.write("checks=" + [
                sessList.length === 1 && sessList[0].session_id === 2,
                singleShot instanceof Uint8Array && silentShot instanceof Uint8Array,
                singleCombo.screenshot instanceof Uint8Array,
                Array.isArray(multiShot) && multiShot.length === 2 && multiShot[0].id === 'win-777' && multiShot[1].id === 'popup-888',
                Array.isArray(multiCombo.screenshots) && multiCombo.screenshots.length === 2,
                calls.some(c => c.action === 'getApp' && c.sessionId === 2),
                calls.some(c => c.action === 'scroll' && c.elementIndex === 1 && c.pixels === 180),
                calls.some(c => c.action === 'paste' && c.format === 'html'),
                calls.some(c => c.action === 'click' && c.elementIndex === 1 && c.key === 'ctrl' && c.durationMs === 60),
                tab.id === '9222:t2' && ens.created === true && ensSid === 9 && cua.target().sessionId === null,
                typeof nodeRepl.env === 'object' && Object.isFrozen(nodeRepl.env)
            ].join(','));

            await nodeRepl.emitImage(new Uint8Array([0xFF, 0xD8, 0xFF, 0xE0]));
        "#;
        let t3 = eval_on_repl_context(&ctx, &out_b, &err_b, setup_mock).unwrap();
        let t_ifelse = eval_on_repl_context(&ctx, &out_b, &err_b, "const wins = [1];
const w = wins.find(x => /1/.test(String(x)));
if (!w) nodeRepl.write('NO');
else {
  await new Promise(r => setTimeout(r, 10));
  nodeRepl.write('YES_IF_ELSE');
}").unwrap();
        assert!(t_ifelse.content.iter().any(|b| matches!(b, ReplContentBlock::Text(s) if s.contains("YES_IF_ELSE"))));
        let all_text: String = t3.content.iter().filter_map(|b| match b { ReplContentBlock::Text(s) => Some(s.as_str()), _ => None }).collect::<Vec<_>>().join("
");
        assert!(all_text.contains("checks=true,true,true,true,true,true,true,true,true,true,true"), "unexpected native checks: {}", all_text);
        let images: Vec<(&str, &str)> = t3.content.iter().filter_map(|b| match b { ReplContentBlock::Image { data_b64, mime_type } => Some((data_b64.as_str(), mime_type.as_str())), _ => None }).collect();
        // 1 (singleShot) + 0 (silentShot emit:false) + 1 (singleCombo) + 2 (multiShot) + 2 (multiCombo) + 1 (emitImage) = 7
        assert_eq!(images.len(), 7);
        assert_eq!(images[0].1, "image/jpeg");
        assert_eq!(images[1].1, "image/png");
        assert_eq!(images[6].1, "image/jpeg");
    }

    #[test]
    fn test_sky_module_and_ergonomic_cua_helpers() {
        let (_rt, ctx, out_b, err_b) = init_persistent_repl_runtime().unwrap();
        let code = r#"
            const { sky } = await import("@oai/sky");
            const cjsSky = require("@oai/sky").sky;
            const calls = [];
            const fakePng = base64.encode(new Uint8Array([0x89, 0x50, 0x4E, 0x47]));
            globalThis.__cuaTransportOverride = (req) => {
                calls.push(req);
                if (req.action === "launch_app") return { ok: true, windowId: 901, title: "Untitled - Paint", matchedApp: "mspaint.exe", resolved: "mspaint.exe" };
                if (req.action === "listWindows") return { windows: [{ hwnd: 901, app: "mspaint.exe", app_path: "C:/Windows/System32/mspaint.exe", title: "Untitled - Paint" }] };
                if (req.action === "getAXStateAndScreenshot" || req.action === "getScreenshot") {
                    return { state: "Window hwnd=901\n  1 button Save", screenshots: [{ id: "win-901", zIndex: 0, base64_png: fakePng, width: 800, height: 600 }] };
                }
                return { ok: true };
            };
            const app = await cua.launchApp("mspaint.exe");
            await app.maximize();
            await app.getScreenshot();
            await app.click([120, 140]);
            await app.scroll([120, 140], "down");
            await app.close();
            const apps = await sky.list_apps();
            const st = await sky.get_window_state({ window: apps[0].windows[0], include_screenshot: true, include_text: true });
            await sky.click({ window: st.window, x: 50, y: 60 });
            await sky.drag({ window: st.window, from_x: 10, from_y: 20, to_x: 30, to_y: 40 });
            await sky.scroll({ window: st.window, x: 50, y: 60, scrollX: 0, scrollY: 120 });
            nodeRepl.write("sky_ok=" + [
                sky === cjsSky, sky.target === "windows", app.windowId === 901,
                st.accessibility.tree.includes("button Save"), st.screenshots.length === 1 && st.screenshots[0].id === "win-901",
                calls.some(c => c.action === "maximize" && c.windowId === 901), calls.some(c => c.action === "close" && c.windowId === 901),
                calls.some(c => c.action === "click" && c.x === 120 && c.screenshotId === "win-901"),
                calls.some(c => c.action === "click" && c.x === 50 && c.screenshotId === "win-901"),
                calls.some(c => c.action === "drag" && c.screenshotId === "win-901"),
            ].join(","));
        "#;
        let res = eval_on_repl_context(&ctx, &out_b, &err_b, code).unwrap();
        let txt = res.content.iter().filter_map(|b| match b { ReplContentBlock::Text(s) => Some(s.as_str()), _ => None }).collect::<Vec<_>>().join("
");
        assert!(txt.contains("sky_ok=true,true,true,true,true,true,true,true,true,true"), "sky checks failed: {}", txt);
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
