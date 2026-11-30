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

pub fn is_qjs_command(trimmed: &str) -> bool {
    trimmed == "qjs" || trimmed.starts_with("qjs ")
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
            "-V" | "--version" => {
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
Host globals:\n\
  print(...), console.log/error/warn, ARGS, STDIN\n\
  fs:   read(p), write(p,s), append(p,s), exists(p), ls(p), stat(p), mkdir(p), rm(p)\n\
  env:  get(k), all(), cwd(), temp()\n\
  hash: sha256(s), sha256File(p)\n";

const BOOTSTRAP_JS: &str = r#"
(function () {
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
  globalThis.fs = {
    read: (p) => __host_unwrap(__host_fs_read(String(p))),
    write: (p, s) => { __host_unwrap(__host_fs_write(String(p), String(s))); },
    append: (p, s) => { __host_unwrap(__host_fs_append(String(p), String(s))); },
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
  function __host_unwrap(res) {
    if (typeof res === 'string' && res.startsWith('\0ERR:')) {
      throw new Error(res.slice(5));
    }
    return res;
  }
  globalThis.__dropbear_fmt = fmt;
})();
"#;

fn ok_str(s: String) -> String {
    s
}

fn err_str(e: impl std::fmt::Display) -> String {
    format!("\0ERR:{}", e)
}

fn resolve_path(base: &Path, raw: &str) -> PathBuf {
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

    let mut merged_env: HashMap<String, String> = env::vars().collect();
    for (k, v) in extra_env {
        merged_env.insert(k.clone(), v.clone());
    }
    let env_map = Arc::new(merged_env);

    let exit_code: u32 = ctx.with(|ctx| {
        let globals = ctx.globals();

        let out_c = stdout_buf.clone();
        let _ = globals.set(
            "__host_stdout",
            Function::new(ctx.clone(), move |s: String| {
                if let Ok(mut b) = out_c.lock() {
                    b.extend_from_slice(s.as_bytes());
                }
            }),
        );

        let err_c = stderr_buf.clone();
        let _ = globals.set(
            "__host_stderr",
            Function::new(ctx.clone(), move |s: String| {
                if let Ok(mut b) = err_c.lock() {
                    b.extend_from_slice(s.as_bytes());
                }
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
        match eval_res {
            Ok(val) => {
                if print_result {
                    let _ = globals.set("__dropbear_res", val);
                    let _ = ctx
                        .eval::<(), _>("print(__dropbear_fmt(__dropbear_res));")
                        .catch(&ctx);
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

    let stdout = stdout_buf.lock().map(|v| v.clone()).unwrap_or_default();
    let stderr = if parsed.merge_stderr {
        Vec::new()
    } else {
        stderr_buf.lock().map(|v| v.clone()).unwrap_or_default()
    };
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
}
