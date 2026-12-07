mod account;
mod agent;
mod cua;
mod cua_ax;
mod cua_cdp;
mod cua_overlay;
mod dbx;
mod exec;
mod hot_upgrade;
mod mcp;
mod qjs;
mod qjs_io;
mod qjs_net;
mod rdp;
mod scp;
mod screenshot;
mod server;
mod service;
mod sftp;
mod sysinfo;
mod win_runas;
mod wsl;

use account::AccountStore;
use std::env;
use std::path::PathBuf;
use std::process;

fn print_help() {
    println!(
        "{}\n\n\
Usage: dropbear-win [options]\n\n\
Options:\n\
  -p, --port <port>              Listen port (default: 22)\n\
  -b, --bind <addr>              Bind address (default: 0.0.0.0)\n\
  --data-dir <dir>               Override data directory (account.conf, authorized_keys, host key)\n\
  --setup                        Interactive first-run SSH account & password setup\n\
  --set-account <user> <pass>    Create/update PBKDF2-SHA256 account file and exit\n\
  --service [name]               Run as Windows SCM service (default name: DropbearWin)\n\
  --install-autostart            Install to Program Files, migrate data, and register AUTO_START service\n\
  --uninstall [--purge-data]     Stop and remove Windows SCM service (optionally purge data)\n\
  --hot-upgrade <exe>            Graceful zero-downtime rolling upgrade of running service\n\
  --no-sync-installed            With --hot-upgrade, switch worker without overwriting installed EXE\n\
  --hot-reload                   Graceful zero-downtime rolling reload of active worker\n\
  --hot-status                   Query supervisor, active worker, and draining workers (JSON)\n\
  --supervisor                   Run foreground server in Supervisor+Worker hot-upgrade mode\n\
  --service-name <name>          Override Windows SCM service name\n\
  --mcp                          Run embedded stdio MCP server\n\
  --cua-mcp [--user <u>|--session <id>]  Run dedicated cua_repl stdio MCP server (js / js_reset / js_add_node_module_dir / turn_ended)
  --cua-overlay-daemon           Run per-session pixel-exact CUA visual overlay daemon\n\
  --cua-repl <code>              Evaluate JS once in persistent CUA REPL\n\
  --rdp <ensure|status|...>      Headless loopback RDP desktop login & session keepalive
\
  --cua <action> [opts]          Native cross-session desktop automation (windows/focus/click/drag/scroll/type/key/launch)\n\
  --session-screenshot [opts]    Capture PNG or compact Baseline JPEG screenshot of target WTS session\n\
  --runas-user [opts] <cmd...>   Run command silently as logged-on WTS desktop user (--list / --active / --session)\n\
  --bg [opts] <cmd...>           Launch detached background process surviving SSH disconnect\n\
  --desktop-launch [opts] <cmd>  Launch program in interactive desktop user session\n\
  --wsl-bridge [args...]         Run embedded wsl-bridge (supports --extract / --install-shims)\n\
  --qjs [args...]                Run embedded QuickJS-NG script engine (-e/-p/<file>/-)\n\
  --default-user-session <mode>  Default exec token policy (system | match-ssh-user | auto | active | <user>)\n\
  --cleanup-codex-config         Idempotently unwrap recursive cua-amiya-helper notify bloat in .codex/config.toml\n\
  --dropbear-win-probe           Print Agent probe JSON and exit\n\
  --dropbear-win-guide           Print Agent guide Markdown and exit\n\
  --dropbear-win-skill           Print embedded SKILL.md and exit\n\
  --dropbear-win-manifest        Print Agent manifest JSON and exit\n\
  --dropbear-win-mcp             Print embedded mcp.json and exit\n\
  -V, --version                  Print version\n\
  -h, --help                     Print help",
        agent::SERVER_VERSION
    );
}

fn invoked_shim_stem() -> Option<String> {
    let argv0 = env::args().next()?;
    let trimmed = argv0.trim().trim_matches('"');
    let base = trimmed.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    match stem {
        "runas-user" | "bg" | "qjs" | "cua" | "rdp" | "cua-repl" | "screenshot" | "session-screenshot" => {
            Some(stem.to_string())
        }
        _ => None,
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(shim) = invoked_shim_stem() {
        let code = match shim.as_str() {
            "runas-user" => win_runas::run_runas_cli_entry(&args, 1),
            "bg" => win_runas::run_bg_cli_entry(&args, 1),
            "qjs" => qjs::run_qjs_cli(&args),
            "cua" => cua::run_cua_cli(&args),
            "rdp" => rdp::run_rdp_cli(&args),
            "cua-repl" => mcp::run_cua_mcp_cli(&args),
            "screenshot" | "session-screenshot" => screenshot::run_screenshot_cli(&args),
            _ => 2,
        };
        process::exit(code);
    }
    let mut port: u16 = 22;
    let mut bind_addr = "0.0.0.0".to_string();
    let mut data_dir: Option<PathBuf> = None;
    let mut set_account: Option<(String, String)> = None;
    let mut do_setup = false;
    let mut run_as_service = false;
    let mut do_install = false;
    let mut elevated_relaunch = false;
    let mut do_uninstall = false;
    let mut purge_data = false;
    let mut service_name = service::DEFAULT_SERVICE_NAME.to_string();
    let mut hot_upgrade_exe: Option<String> = None;
    let mut hot_sync_installed = true;
    let mut do_hot_reload = false;
    let mut do_hot_status = false;
    let mut run_as_supervisor = false;
    let mut run_as_worker = false;
    let mut worker_pipe: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "-V" | "--version" => {
                println!("{}", agent::SERVER_VERSION);
                return;
            }
            "--cua-mcp" | "cua-mcp" | "cua_repl" => {
                let code = mcp::run_cua_mcp_cli(&args[i + 1..]);
                process::exit(code);
            }
            "--cua-repl" => {
                let code_str = args.get(i + 1).cloned().unwrap_or_default();
                match qjs::eval_cua_repl_persistent(&code_str, false) {
                    Ok(out) => { println!("{}", out); process::exit(0); }
                    Err(e) => { eprintln!("cua-repl error: {}", e); process::exit(1); }
                }
            }
            "--cua-overlay-daemon" => {
                let code = cua_overlay::run_overlay_daemon_cli();
                process::exit(code);
            }
            "--rdp-session-daemon" => {
                process::exit(rdp::run_rdp_daemon_cli());
            }
            "--rdp" | "rdp" => {
                process::exit(rdp::run_rdp_cli(&args[i + 1..]));
            }
            "--cua" => {
                let code = cua::run_cua_cli(&args[i + 1..]);
                process::exit(code);
            }
            "--session-screenshot" => {
                let code = screenshot::run_screenshot_cli(&args[i + 1..]);
                process::exit(code);
            }
            "--runas-user" | "runas-user" => {
                let code = win_runas::run_runas_cli_entry(&args[i + 1..], i + 2);
                process::exit(code);
            }
            "--bg" | "bg" => {
                let code = win_runas::run_bg_cli_entry(&args[i + 1..], i + 2);
                process::exit(code);
            }
            "--cleanup-codex-config" => {
                let cleaned = service::sanitize_all_codex_configs_on_host();
                let ok = cleaned.iter().all(|entry| entry.get("error").is_none());
                println!("{}", serde_json::json!({ "ok": ok, "cleaned": cleaned }));
                process::exit(if ok { 0 } else { 1 });
            }
            "--default-user-session" => {
                i += 1;
                if args.get(i).is_none_or(|mode| mode.trim().is_empty()) {
                    eprintln!("missing value for --default-user-session <mode>");
                    process::exit(2);
                }
                env::set_var("DROPBEAR_DEFAULT_USER_SESSION", &args[i]);
            }
            "--desktop-launch" => {
                let code = win_runas::run_desktop_launch(&args[i + 1..]);
                process::exit(code);
            }
            "--wsl-bridge" => {
                let code = wsl::run_wsl_bridge_cli(&args[i + 1..]);
                process::exit(code);
            }
            "--qjs" => {
                let code = qjs::run_qjs_cli(&args[i + 1..]);
                process::exit(code);
            }
            "--qjs-exec-b64" => {
                let b64 = match args.get(i + 1) {
                    Some(v) => v,
                    None => {
                        eprintln!("dropbear-win: --qjs-exec-b64 requires a base64 argument");
                        process::exit(2);
                    }
                };
                let bytes = match qjs::b64_decode(b64) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("dropbear-win: invalid --qjs-exec-b64 payload: {}", e);
                        process::exit(2);
                    }
                };
                let cmd_str = String::from_utf8_lossy(&bytes).into_owned();
                let mut stdin_bytes = Vec::new();
                if qjs_io::qjs_command_needs_ssh_stdin(cmd_str.trim()) {
                    use std::io::Read;
                    let _ = std::io::stdin().read_to_end(&mut stdin_bytes);
                }
                let out = qjs_io::try_execute_qjs_chain_sync(
                    cmd_str.trim(),
                    stdin_bytes,
                    &std::collections::HashMap::new(),
                )
                .unwrap_or_else(|| qjs::QjsOutput {
                    stdout: Vec::new(),
                    stderr: b"qjs: failed to execute command\n".to_vec(),
                    exit_code: 1,
                });
                use std::io::Write;
                let _ = std::io::stdout().write_all(&out.stdout);
                let _ = std::io::stderr().write_all(&out.stderr);
                process::exit(out.exit_code as i32);
            }
            "--qjs-exec-file" => {
                let path = match args.get(i + 1) {
                    Some(v) => v,
                    None => {
                        eprintln!("dropbear-win: --qjs-exec-file requires a file path");
                        process::exit(2);
                    }
                };
                let cmd_str = match std::fs::read_to_string(path) {
                    Ok(v) => {
                        let _ = std::fs::remove_file(path);
                        v
                    }
                    Err(e) => {
                        eprintln!("dropbear-win: cannot read --qjs-exec-file '{}': {}", path, e);
                        process::exit(2);
                    }
                };
                let mut stdin_bytes = Vec::new();
                if qjs_io::qjs_command_needs_ssh_stdin(cmd_str.trim()) {
                    use std::io::Read;
                    let _ = std::io::stdin().read_to_end(&mut stdin_bytes);
                }
                let out = qjs_io::try_execute_qjs_chain_sync(
                    cmd_str.trim(),
                    stdin_bytes,
                    &std::collections::HashMap::new(),
                )
                .unwrap_or_else(|| qjs::QjsOutput {
                    stdout: Vec::new(),
                    stderr: b"qjs: failed to execute command\n".to_vec(),
                    exit_code: 1,
                });
                use std::io::Write;
                let _ = std::io::stdout().write_all(&out.stdout);
                let _ = std::io::stderr().write_all(&out.stderr);
                process::exit(out.exit_code as i32);
            }
            "--mcp" | "mcp" => {
                let code = mcp::run_mcp_cli();
                process::exit(code);
            }
            "--dropbear-win-probe" => {
                print!("{}", agent::probe_json("local", &exec::shell_backend(), port));
                return;
            }
            "--dropbear-win-guide" => {
                print!(
                    "{}",
                    agent::guide_markdown("local", &exec::shell_backend(), port)
                );
                return;
            }
            "--dropbear-win-skill" => {
                print!("{}", agent::EMBEDDED_SKILL_MD);
                return;
            }
            "--dropbear-win-manifest" => {
                print!("{}", agent::manifest_json());
                return;
            }
            "--dropbear-win-mcp" => {
                print!("{}", agent::EMBEDDED_MCP_JSON);
                return;
            }
            "--service" => {
                run_as_service = true;
                if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                    i += 1;
                    service_name = args[i].clone();
                }
            }
            "--service-name" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("missing value for --service-name");
                    process::exit(2);
                }
                service_name = args[i].clone();
            }
            "--install-autostart" => {
                do_install = true;
            }
            "--install-autostart-elevated" => {
                do_install = true;
                elevated_relaunch = true;
            }
            "--cleanup-portable" => {
                let code = service::run_cleanup_portable(&args[i + 1..]);
                process::exit(code);
            }
            "--uninstall" => {
                do_uninstall = true;
            }
            "--hot-upgrade" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("missing value for --hot-upgrade <exe_path>");
                    process::exit(2);
                }
                hot_upgrade_exe = Some(args[i].clone());
            }
            "--no-sync-installed" => {
                hot_sync_installed = false;
            }
            "--hot-reload" => {
                do_hot_reload = true;
            }
            "--hot-status" => {
                do_hot_status = true;
            }
            "--supervisor" => {
                run_as_supervisor = true;
            }
            "--worker" => {
                run_as_worker = true;
            }
            "--worker-pipe" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("missing value for --worker-pipe");
                    process::exit(2);
                }
                worker_pipe = Some(args[i].clone());
            }
            "--purge-data" => {
                purge_data = true;
            }
            "--setup" => {
                do_setup = true;
            }
            "-p" | "--port" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("missing value for --port");
                    process::exit(2);
                }
                port = args[i].parse().unwrap_or_else(|_| {
                    eprintln!("invalid port: {}", args[i]);
                    process::exit(2);
                });
            }
            "-b" | "--bind" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("missing value for --bind");
                    process::exit(2);
                }
                bind_addr = args[i].clone();
            }
            "--data-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("missing value for --data-dir");
                    process::exit(2);
                }
                data_dir = Some(PathBuf::from(&args[i]));
            }
            "--set-account" => {
                if i + 2 >= args.len() {
                    eprintln!("usage: --set-account <user> <password>");
                    process::exit(2);
                }
                set_account = Some((args[i + 1].clone(), args[i + 2].clone()));
                i += 2;
            }
            other => {
                eprintln!("unknown option: {}", other);
                process::exit(2);
            }
        }
        i += 1;
    }

    if let Some(exe_path) = hot_upgrade_exe {
        match hot_upgrade::cli_hot_upgrade(&service_name, &exe_path, hot_sync_installed) {
            Ok(json_out) => {
                println!("{}", json_out);
                return;
            }
            Err(e) => {
                eprintln!("hot-upgrade error: {}", e);
                process::exit(1);
            }
        }
    }

    if do_hot_reload {
        match hot_upgrade::cli_hot_reload(&service_name) {
            Ok(json_out) => {
                println!("{}", json_out);
                return;
            }
            Err(e) => {
                eprintln!("hot-reload error: {}", e);
                process::exit(1);
            }
        }
    }

    if do_hot_status {
        match hot_upgrade::cli_hot_status(&service_name) {
            Ok(json_out) => {
                println!("{}", json_out);
                return;
            }
            Err(e) => {
                eprintln!("hot-status error: {}", e);
                process::exit(1);
            }
        }
    }

    if run_as_worker {
        let pipe = match worker_pipe {
            Some(p) => p,
            None => {
                eprintln!("--worker requires --worker-pipe <pipe>");
                process::exit(2);
            }
        };
        let accounts = match AccountStore::new(data_dir.clone()) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("worker account init error: {}", e);
                process::exit(1);
            }
        };
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(r) => r,
            Err(e) => {
                eprintln!("failed to build worker tokio runtime: {}", e);
                process::exit(1);
            }
        };
        if let Err(e) = rt.block_on(hot_upgrade::run_worker(&pipe, port, accounts)) {
            eprintln!("worker fatal: {}", e);
            process::exit(1);
        }
        return;
    }

    if do_uninstall {
        match service::uninstall_service(&service_name, purge_data, data_dir.as_deref()) {
            Ok(()) => {
                println!("Stopped and removed Windows service '{}'", service_name);
                return;
            }
            Err(e) => {
                eprintln!("uninstall error: {}", e);
                process::exit(1);
            }
        }
    }

    if run_as_service {
        if let Err(e) = service::run_service(&service_name, &bind_addr, port, data_dir) {
            eprintln!("service error: {}", e);
            process::exit(1);
        }
        return;
    }

    // Explicit --install-autostart must read portable data beside this EXE rather than
    // inheriting DROPBEAR_WIN_DATA_DIR from a parent SSH service session.
    if do_install && data_dir.is_none() {
        env::remove_var("DROPBEAR_WIN_DATA_DIR");
    }

    let accounts = match AccountStore::new(data_dir.clone()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {}", e);
            process::exit(1);
        }
    };

    if let Some((u, p)) = set_account {
        if let Err(e) = accounts.write_account(&u, &p) {
            eprintln!("error writing account: {}", e);
            process::exit(1);
        }
        println!("Account '{}' saved to {}", u, accounts.account_path().display());
        if !do_install {
            return;
        }
    }

    if do_setup {
        if let Err(e) = accounts.prompt_first_run_setup() {
            eprintln!("setup error: {}", e);
            process::exit(1);
        }
        if !do_install {
            return;
        }
    }

    let install_opts = service::InstallOptions {
        service_name: service_name.clone(),
        port,
        bind_addr: bind_addr.clone(),
        data_dir: data_dir.clone(),
        elevated_relaunch,
    };

    if do_install {
        if !accounts.has_account() {
            if let Err(e) = accounts.prompt_first_run_setup() {
                eprintln!(
                    "setup error: {} (or run --set-account <user> <password> first)",
                    e
                );
                process::exit(1);
            }
        }
        match service::install_service(&install_opts, &accounts.data_dir, false) {
            Ok(()) => {
                println!(
                    "Installed and started Windows service '{}' on port {}",
                    service_name, port
                );
                return;
            }
            Err(e) => {
                eprintln!("install error: {}", e);
                process::exit(1);
            }
        }
    }

    if !accounts.has_account() {
        if service::is_interactive_console() {
            if let Err(e) = accounts.prompt_first_run_setup() {
                eprintln!("setup error: {}", e);
                process::exit(1);
            }
        } else if let Err(e) = accounts.load_account() {
            eprintln!(
                "error: {} (use --setup or --set-account <user> <password> to initialize)",
                e
            );
            process::exit(1);
        }
    }

    match service::prompt_register_autostart_if_interactive(&install_opts, &accounts.data_dir) {
        Ok(true) => {
            println!(
                "Installed and started Windows service '{}' on port {}",
                service_name, port
            );
            return;
        }
        Ok(false) => {}
        Err(e) => {
            eprintln!("autostart registration skipped: {}", e);
        }
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("failed to build tokio runtime: {}", e);
            process::exit(1);
        }
    };

    let run_res = if run_as_supervisor {
        rt.block_on(hot_upgrade::run_supervisor_with_shutdown(
            &service_name,
            &bind_addr,
            port,
            accounts,
            async {
                let _ = tokio::signal::ctrl_c().await;
            },
        ))
    } else {
        rt.block_on(server::run_ssh_server(&bind_addr, port, accounts))
    };
    if let Err(e) = run_res {
        eprintln!("fatal: {}", e);
        process::exit(1);
    }
}
