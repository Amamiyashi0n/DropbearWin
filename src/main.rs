mod account;
mod agent;
mod dbx;
mod exec;
mod mcp;
mod qjs;
mod qjs_io;
mod qjs_net;
mod scp;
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
  --data-dir <dir>               Override data directory (account, authorized_keys, hostkey)\n\
  --set-account <user> <pass>    Create/update PBKDF2-SHA256 account file and exit\n\
  --service [name]               Run as Windows SCM service (default name: DropbearWin)\n\
  --install-autostart            Install and start Windows SCM service\n\
  --uninstall                    Stop and remove Windows SCM service\n\
  --service-name <name>          Override Windows SCM service name\n\
  --desktop-launch [opts] <cmd>  Launch program in interactive desktop user session\n\
  --wsl-bridge [args...]         Run embedded wsl-bridge (supports --extract / --install-shims)\n\
  --qjs [args...]                Run embedded QuickJS-NG script engine (-e/-p/<file>/-)\n\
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

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut port: u16 = 22;
    let mut bind_addr = "0.0.0.0".to_string();
    let mut data_dir: Option<PathBuf> = None;
    let mut set_account: Option<(String, String)> = None;
    let mut run_as_service = false;
    let mut do_install = false;
    let mut do_uninstall = false;
    let mut service_name = service::DEFAULT_SERVICE_NAME.to_string();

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
            "--uninstall" => {
                do_uninstall = true;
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

    if do_install {
        match service::install_service(&service_name, port) {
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

    if do_uninstall {
        match service::uninstall_service(&service_name) {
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

    let accounts = match AccountStore::new(data_dir) {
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
        return;
    }

    if let Err(e) = accounts.load_account() {
        eprintln!(
            "error: {} (use --set-account <user> <password> to initialize)",
            e
        );
        process::exit(1);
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

    if let Err(e) = rt.block_on(server::run_ssh_server(&bind_addr, port, accounts)) {
        eprintln!("fatal: {}", e);
        process::exit(1);
    }
}
