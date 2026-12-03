use crate::account::AccountStore;
use crate::dbx::{self, DbxEvent};
use crate::exec::{self, StdinEvent};
use crate::{agent, qjs_io, sftp, wsl::WslSupervisor};
use russh::keys::ssh_key::PublicKey;
use russh::server::{Auth, Handler, Msg, Server, Session};
use russh::{Channel, ChannelId, CryptoVec};
use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct DropbearServer {
    pub accounts: AccountStore,
    pub port: u16,
}

impl Server for DropbearServer {
    type Handler = ConnectionHandler;

    fn new_client(&mut self, _peer_addr: Option<SocketAddr>) -> Self::Handler {
        ConnectionHandler {
            accounts: self.accounts.clone(),
            port: self.port,
            auth_user: String::new(),
            env_vars: HashMap::new(),
            exec_stdin: HashMap::new(),
            sftp_in: HashMap::new(),
            dbx_in: HashMap::new(),
            tcp_in: HashMap::new(),
        }
    }
}

pub struct ConnectionHandler {
    accounts: AccountStore,
    port: u16,
    auth_user: String,
    env_vars: HashMap<String, String>,
    exec_stdin: HashMap<ChannelId, mpsc::Sender<StdinEvent>>,
    sftp_in: HashMap<ChannelId, mpsc::Sender<Vec<u8>>>,
    dbx_in: HashMap<ChannelId, mpsc::Sender<DbxEvent>>,
    tcp_in: HashMap<ChannelId, mpsc::Sender<Vec<u8>>>,
}

impl Handler for ConnectionHandler {
    type Error = russh::Error;

    async fn authentication_banner(&mut self) -> Result<Option<String>, Self::Error> {
        Ok(Some(agent::agent_banner()))
    }

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if self.accounts.verify_password(user, password).await {
            self.auth_user = user.to_string();
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        public_key: &PublicKey,
    ) -> Result<Auth, Self::Error> {
        if self.accounts.verify_publickey(user, public_key) {
            self.auth_user = user.to_string();
            Ok(Auth::Accept)
        } else {
            Ok(Auth::Reject {
                proceed_with_methods: None,
                partial_success: false,
            })
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn env_request(
        &mut self,
        _channel: ChannelId,
        variable_name: &str,
        variable_value: &str,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.env_vars
            .insert(variable_name.to_string(), variable_value.to_string());
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        let (tx, rx) = mpsc::channel::<StdinEvent>(64);
        self.exec_stdin.insert(channel, tx);
        session.channel_success(channel)?;

        let handle = session.handle();
        let user = if self.auth_user.is_empty() {
            "unknown".to_string()
        } else {
            self.auth_user.clone()
        };
        let env_map = self.env_vars.clone();
        let port = self.port;
        if qjs_io::command_contains_qjs(command.trim()) {
            tokio::spawn(async move {
                qjs_io::run_qjs_exec(channel, handle, user, command, env_map, rx).await;
            });
        } else {
            tokio::spawn(async move {
                exec::run_exec(channel, handle, user, port, command, env_map, rx).await;
            });
        }
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let (tx, rx) = mpsc::channel::<StdinEvent>(64);
        self.exec_stdin.insert(channel, tx);
        session.channel_success(channel)?;

        let handle = session.handle();
        let user = if self.auth_user.is_empty() {
            "unknown".to_string()
        } else {
            self.auth_user.clone()
        };
        let env_map = self.env_vars.clone();
        let port = self.port;
        let cmd = if exec::shell_backend() == "powershell" {
            "powershell.exe -NoLogo".to_string()
        } else {
            "cmd.exe".to_string()
        };
        tokio::spawn(async move {
            exec::run_exec(channel, handle, user, port, cmd, env_map, rx).await;
        });
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" {
            let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
            self.sftp_in.insert(channel, tx);
            session.channel_success(channel)?;
            let handle = session.handle();
            tokio::spawn(async move {
                sftp::run_sftp_session(channel, handle, rx).await;
            });
        } else if name == "dropbear-exec-v1" {
            let (tx, rx) = mpsc::channel::<DbxEvent>(64);
            self.dbx_in.insert(channel, tx);
            session.channel_success(channel)?;
            let handle = session.handle();
            let user = if self.auth_user.is_empty() {
                "unknown".to_string()
            } else {
                self.auth_user.clone()
            };
            let env_map = self.env_vars.clone();
            tokio::spawn(async move {
                dbx::run_dbx_session(channel, handle, user, env_map, rx).await;
            });
        } else if name == "qjs" || name == "dropbear-qjs-v1" {
            let (tx, rx) = mpsc::channel::<StdinEvent>(64);
            self.exec_stdin.insert(channel, tx);
            session.channel_success(channel)?;
            let handle = session.handle();
            let user = if self.auth_user.is_empty() {
                "unknown".to_string()
            } else {
                self.auth_user.clone()
            };
            let env_map = self.env_vars.clone();
            tokio::spawn(async move {
                qjs_io::run_qjs_subsystem(channel, handle, user, env_map, rx).await;
            });
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        session: &mut Session,
    ) -> Result<bool, Self::Error> {
        let target = format!("{}:{}", host_to_connect, port_to_connect);
        let stream = match TcpStream::connect(&target).await {
            Ok(s) => s,
            Err(_) => return Ok(false),
        };
        let cid = channel.id();
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
        self.tcp_in.insert(cid, tx);
        let handle = session.handle();
        tokio::spawn(async move {
            let (mut rd, mut wr) = stream.into_split();
            let write_task = tokio::spawn(async move {
                while let Some(chunk) = rx.recv().await {
                    if wr.write_all(&chunk).await.is_err() {
                        break;
                    }
                }
            });
            let mut buf = vec![0u8; 32768];
            loop {
                match rd.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        if handle
                            .data(cid, CryptoVec::from_slice(&buf[..n]))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            write_task.abort();
            let _ = handle.eof(cid).await;
            let _ = handle.close(cid).await;
        });
        Ok(true)
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(tx) = self.exec_stdin.get(&channel) {
            let _ = tx.send(StdinEvent::Data(data.to_vec())).await;
        } else if let Some(tx) = self.sftp_in.get(&channel) {
            let _ = tx.send(data.to_vec()).await;
        } else if let Some(tx) = self.dbx_in.get(&channel) {
            let _ = tx.send(DbxEvent::Data(data.to_vec())).await;
        } else if let Some(tx) = self.tcp_in.get(&channel) {
            let _ = tx.send(data.to_vec()).await;
        }
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(tx) = self.exec_stdin.remove(&channel) {
            let _ = tx.send(StdinEvent::Eof).await;
        }
        if let Some(tx) = self.dbx_in.remove(&channel) {
            let _ = tx.send(DbxEvent::Eof).await;
        }
        self.sftp_in.remove(&channel);
        self.tcp_in.remove(&channel);
        Ok(())
    }

    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.exec_stdin.remove(&channel);
        self.sftp_in.remove(&channel);
        self.dbx_in.remove(&channel);
        self.tcp_in.remove(&channel);
        Ok(())
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn build_ssh_config(accounts: &AccountStore) -> Result<Arc<russh::server::Config>, String> {
    let host_key = accounts.load_or_create_hostkey()?;
    let config = russh::server::Config {
        server_id: russh::SshId::Standard(format!("SSH-2.0-{}", agent::SERVER_VERSION)),
        auth_rejection_time: std::time::Duration::from_millis(200),
        auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
        keys: vec![host_key],
        keepalive_interval: Some(std::time::Duration::from_secs(30)),
        keepalive_max: 3,
        ..Default::default()
    };
    Ok(Arc::new(config))
}

#[cfg_attr(not(windows), allow(dead_code))]
pub async fn run_single_connection(
    config: Arc<russh::server::Config>,
    accounts: AccountStore,
    port: u16,
    stream: TcpStream,
    peer_addr: Option<SocketAddr>,
) -> Result<(), String> {
    let mut server = DropbearServer { accounts, port };
    let handler = server.new_client(peer_addr);
    let session = russh::server::run_stream(config, stream, handler)
        .await
        .map_err(|e| format!("ssh handshake error: {}", e))?;
    session
        .await
        .map_err(|e| format!("ssh session error: {}", e))
}
pub async fn run_ssh_server_with_shutdown<F>(
    bind_addr: &str,
    port: u16,
    accounts: AccountStore,
    shutdown: F,
) -> Result<(), String>
where
    F: Future<Output = ()> + Send,
{
    let host_key = accounts.load_or_create_hostkey()?;
    let config = russh::server::Config {
        server_id: russh::SshId::Standard(format!("SSH-2.0-{}", agent::SERVER_VERSION)),
        auth_rejection_time: std::time::Duration::from_millis(200),
        auth_rejection_time_initial: Some(std::time::Duration::from_millis(0)),
        keys: vec![host_key],
        keepalive_interval: Some(std::time::Duration::from_secs(30)),
        keepalive_max: 3,
        ..Default::default()
    };
    let config = Arc::new(config);
    let addr = format!("{}:{}", bind_addr, port);
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("failed to bind {}: {}", addr, e))?;
    eprintln!(
        "[{}] listening on {} (data_dir={})",
        agent::SERVER_VERSION,
        addr,
        accounts.data_dir.display()
    );
    sftp::cleanup_ephemeral_temp_dir();
    let wsl_supervisor = WslSupervisor::start();
    let mut server = DropbearServer { accounts, port };
    let running = server.run_on_socket(config, &listener);
    let shutdown_handle = running.handle();
    let result = tokio::select! {
        res = running => {
            res.map_err(|e| format!("ssh server error: {}", e))
        }
        _ = shutdown => {
            shutdown_handle.shutdown("service stop requested".to_string());
            Ok(())
        }
    };
    wsl_supervisor.stop();
    sftp::cleanup_ephemeral_temp_dir();
    result
}

pub async fn run_ssh_server(
    bind_addr: &str,
    port: u16,
    accounts: AccountStore,
) -> Result<(), String> {
    run_ssh_server_with_shutdown(bind_addr, port, accounts, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}
