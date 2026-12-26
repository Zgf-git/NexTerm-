use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender as StdSender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::Config;
use alacritty_terminal::vte::ansi::Processor;
use eframe::egui;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use russh::client;
use russh::keys::{
    HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, check_known_hosts, load_secret_key,
};
use russh::{ChannelMsg, Disconnect};

use crate::profiles::{self, AuthKind, PortForward};

const SCROLLBACK_LINES: usize = 50_000;

fn term_config(scrollback_lines: usize) -> Config {
    Config {
        scrolling_history: scrollback_lines.clamp(1_000, SCROLLBACK_LINES),
        ..Config::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKeyDecision {
    TrustAndSave,
    TrustOnce,
    Reject,
}

pub struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    pub responder: tokio::sync::oneshot::Sender<HostKeyDecision>,
}

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

fn box_err(e: impl std::fmt::Display) -> BoxError {
    Box::new(std::io::Error::other(e.to_string()))
}

pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to build tokio runtime")
    })
}

#[derive(Clone)]
pub struct EventProxy {
    ctx: egui::Context,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup
            | Event::Bell
            | Event::MouseCursorDirty
            | Event::CursorBlinkingChange => {
                self.ctx.request_repaint();
            }
            Event::Title(title) => {
                self.ctx
                    .send_viewport_cmd(egui::ViewportCommand::Title(title));
                self.ctx.request_repaint();
            }
            Event::ResetTitle => {
                self.ctx
                    .send_viewport_cmd(egui::ViewportCommand::Title("NexTerm".to_owned()));
                self.ctx.request_repaint();
            }
            Event::PtyWrite(text) => {
                if let Ok(mut writer) = self.writer.lock() {
                    let _ = writer.write_all(text.as_bytes());
                    let _ = writer.flush();
                }
            }
            Event::ClipboardStore(_kind, text) => {
                self.ctx
                    .output_mut(|o| o.commands.push(egui::OutputCommand::CopyText(text)));
            }
            Event::Exit => {
                self.ctx.request_repaint();
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TermDimensions {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for TermDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct SshHandler {
    host: String,
    port: u16,
    error: Arc<Mutex<Option<String>>>,
    host_key_tx: StdSender<HostKeyPrompt>,
    ctx: egui::Context,
}

impl client::Handler for SshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = server_public_key.public_key();
        match check_known_hosts(&self.host, self.port, &key) {
            Ok(true) => Ok(true),
            Ok(false) => {
                let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
                let prompt = HostKeyPrompt {
                    host: self.host.clone(),
                    port: self.port,
                    algorithm: key.algorithm().to_string(),
                    fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
                    responder: resp_tx,
                };
                if self.host_key_tx.send(prompt).is_err() {
                    if let Ok(mut slot) = self.error.lock() {
                        *slot = Some("无法弹出主机密钥确认窗口".to_owned());
                    }
                    return Ok(false);
                }
                self.ctx.request_repaint();

                match resp_rx.await {
                    Ok(HostKeyDecision::TrustAndSave) => {
                        if let Err(err) =
                            russh::keys::known_hosts::learn_known_hosts(&self.host, self.port, &key)
                            && let Ok(mut slot) = self.error.lock() {
                                *slot = Some(format!("无法写入 known_hosts: {err}"));
                            }
                        Ok(true)
                    }
                    Ok(HostKeyDecision::TrustOnce) => Ok(true),
                    Ok(HostKeyDecision::Reject) | Err(_) => {
                        if let Ok(mut slot) = self.error.lock() {
                            *slot = Some("已取消：未信任未知主机密钥".to_owned());
                        }
                        Ok(false)
                    }
                }
            }
            Err(err) => {
                if let Ok(mut slot) = self.error.lock() {
                    *slot = Some(format!(
                        "主机密钥校验失败（可能存在中间人攻击或服务器重装）: {err}"
                    ));
                }
                Ok(false)
            }
        }
    }
}

enum BackendMsg {
    Data(Vec<u8>),
    Resize {
        cols: u32,
        rows: u32,
        pixel_width: u32,
        pixel_height: u32,
    },
}

struct ChannelWriter {
    tx: tokio::sync::mpsc::UnboundedSender<BackendMsg>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tx
            .send(BackendMsg::Data(buf.to_vec()))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "ssh channel closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

enum Backend {
    Local {
        master: Box<dyn MasterPty + Send>,
        killer: Box<dyn ChildKiller + Send + Sync>,
    },
    Ssh {
        handle: Arc<client::Handle<SshHandler>>,
        tx: tokio::sync::mpsc::UnboundedSender<BackendMsg>,
        forward_shutdown: tokio::sync::watch::Sender<bool>,
    },
}

pub struct Session {
    pub term: Arc<Mutex<Term<EventProxy>>>,
    pub writer: Arc<Mutex<Box<dyn Write + Send>>>,
    backend: Backend,
    pub exited: Arc<AtomicBool>,
    /// True when the remote shell exited normally (e.g. user typed `exit`), as opposed to a
    /// dropped connection. Used to decide whether auto-reconnect should kick in.
    pub exited_cleanly: Arc<AtomicBool>,
    pub forward_notes: Vec<String>,
}

impl Session {
    pub fn spawn_local(
        ctx: &egui::Context,
        cols: usize,
        rows: usize,
        scrollback_lines: usize,
        shell: Option<&str>,
    ) -> Result<Self, BoxError> {
        let pty_system = native_pty_system();
        let size = PtySize {
            rows: rows as u16,
            cols: cols as u16,
            pixel_width: 0,
            pixel_height: 0,
        };

        let pair = pty_system.openpty(size).map_err(|e| box_err(e))?;

        let (program, args) = match shell.map(str::trim).filter(|s| !s.is_empty()) {
            Some(shell) => (shell.to_owned(), Vec::new()),
            None => default_shell(),
        };
        let mut cmd = CommandBuilder::new(&program);
        for arg in &args {
            cmd.arg(arg);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let mut child = pair.slave.spawn_command(cmd).map_err(|e| box_err(e))?;
        let killer = child.clone_killer();
        drop(pair.slave);

        let master = pair.master;
        let mut reader = master.try_clone_reader().map_err(|e| box_err(e))?;
        let writer: Box<dyn Write + Send> = master.take_writer().map_err(|e| box_err(e))?;
        let writer = Arc::new(Mutex::new(writer));

        let proxy = EventProxy {
            ctx: ctx.clone(),
            writer: writer.clone(),
        };
        let dims = TermDimensions { cols, rows };
        let term = Term::new(term_config(scrollback_lines), &dims, proxy);
        let term = Arc::new(Mutex::new(term));

        let exited = Arc::new(AtomicBool::new(false));
        let reader_term = Arc::clone(&term);
        let reader_ctx = ctx.clone();
        let reader_exited = Arc::clone(&exited);

        std::thread::Builder::new()
            .name("pty-reader".to_owned())
            .spawn(move || {
                let mut processor: Processor = Processor::new();
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = reader_term.lock() {
                                processor.advance(&mut *guard, &buf[..n]);
                            }
                            reader_ctx.request_repaint();
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                reader_exited.store(true, Ordering::SeqCst);
                reader_ctx.request_repaint();
            })
            .map_err(|e| box_err(e))?;

        let wait_exited = Arc::clone(&exited);
        let wait_ctx = ctx.clone();
        std::thread::Builder::new()
            .name("pty-wait".to_owned())
            .spawn(move || {
                let _ = child.wait();
                wait_exited.store(true, Ordering::SeqCst);
                wait_ctx.request_repaint();
            })
            .map_err(|e| box_err(e))?;

        Ok(Self {
            term,
            writer,
            backend: Backend::Local { master, killer },
            exited,
            exited_cleanly: Arc::new(AtomicBool::new(false)),
            forward_notes: Vec::new(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn authenticate_handle(
        handle: &mut client::Handle<SshHandler>,
        host: &str,
        port: u16,
        username: &str,
        auth: AuthKind,
        secret: Option<String>,
        auth_prefix: &str,
    ) -> Result<(), String> {
        match auth {
            AuthKind::Password => {
                let password = secret.unwrap_or_default();
                let result = handle
                    .authenticate_password(username, password)
                    .await
                    .map_err(|e| format!("{auth_prefix}密码认证失败 {username}@{host}:{port}: {e}"))?;
                if !result.success() {
                    return Err(format!("{auth_prefix}密码认证失败 {username}@{host}:{port}"));
                }
            }
            AuthKind::Key { path } => {
                let resolved_path = crate::keys::expand_key_path(&path);
                if !resolved_path.is_file() {
                    return Err(format!(
                        "{auth_prefix}找不到私钥文件: {}（请重新上传或选择私钥）",
                        resolved_path.display()
                    ));
                }
                let key = load_secret_key(&resolved_path, secret.as_deref())
                    .map_err(|e| format!("{auth_prefix}读取私钥失败 ({}): {e}", resolved_path.display()))?;
                let hash = handle
                    .best_supported_rsa_hash()
                    .await
                    .map_err(|e| format!("{auth_prefix}协商 RSA 签名算法失败: {e}"))?
                    .flatten();
                let result = handle
                    .authenticate_publickey(
                        username,
                        PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                    )
                    .await
                    .map_err(|e| format!("{auth_prefix}公钥认证失败 {username}@{host}:{port}: {e}"))?;
                if !result.success() {
                    return Err(format!("{auth_prefix}公钥认证失败 {username}@{host}:{port}"));
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn connect_one(
        config: Arc<client::Config>,
        host: &str,
        port: u16,
        username: &str,
        auth: AuthKind,
        secret: Option<String>,
        host_key_tx: StdSender<HostKeyPrompt>,
        ctx: &egui::Context,
    ) -> Result<client::Handle<SshHandler>, String> {
        let error_slot = Arc::new(Mutex::new(None));
        let handler = SshHandler {
            host: host.to_owned(),
            port,
            error: Arc::clone(&error_slot),
            host_key_tx,
            ctx: ctx.clone(),
        };
        let mut handle = client::connect(config, (host, port), handler)
            .await
            .map_err(|err| match error_slot.lock().ok().and_then(|slot| slot.clone()) {
                Some(msg) => msg,
                None => format!("SSH 连接 {host}:{port} 失败: {err}"),
            })?;
        Self::authenticate_handle(&mut handle, host, port, username, auth, secret, "").await?;
        Ok(handle)
    }

    /// Open an SSH connection to `host` through an already-authenticated jump host using a
    /// `direct-tcpip` channel, then authenticate on the new connection.
    #[allow(clippy::too_many_arguments)]
    async fn connect_via_handle(
        config: Arc<client::Config>,
        jump: &Arc<client::Handle<SshHandler>>,
        host: &str,
        port: u16,
        username: &str,
        auth: AuthKind,
        secret: Option<String>,
        host_key_tx: StdSender<HostKeyPrompt>,
        ctx: &egui::Context,
        tunnel_label: &str,
        auth_prefix: &str,
    ) -> Result<client::Handle<SshHandler>, String> {
        let channel = jump
            .channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0)
            .await
            .map_err(|e| format!("{tunnel_label}打开隧道失败: {e}"))?;
        let stream = channel.into_stream();
        let error_slot = Arc::new(Mutex::new(None));
        let handler = SshHandler {
            host: host.to_owned(),
            port,
            error: Arc::clone(&error_slot),
            host_key_tx,
            ctx: ctx.clone(),
        };
        let mut handle = client::connect_stream(config, stream, handler)
            .await
            .map_err(|err| match error_slot.lock().ok().and_then(|slot| slot.clone()) {
                Some(msg) => msg,
                None => {
                    let label = if tunnel_label.is_empty() {
                        String::new()
                    } else {
                        format!("{tunnel_label} ")
                    };
                    format!("{label}SSH 连接 {host}:{port} 失败: {err}")
                }
            })?;
        Self::authenticate_handle(&mut handle, host, port, username, auth, secret, auth_prefix)
            .await?;
        Ok(handle)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_ssh(
        ctx: egui::Context,
        cols: usize,
        rows: usize,
        scrollback_lines: usize,
        host: &str,
        port: u16,
        username: &str,
        auth: AuthKind,
        secret: Option<String>,
        keepalive_secs: u64,
        local_forwards: Vec<PortForward>,
        jump_hosts: Vec<crate::profiles::JumpHost>,
        host_key_tx: StdSender<HostKeyPrompt>,
    ) -> Result<Self, String> {
        let mut config = client::Config::default();
        if keepalive_secs > 0 {
            config.keepalive_interval = Some(Duration::from_secs(keepalive_secs));
            config.keepalive_max = 3;
        }
        let config = Arc::new(config);

        // Connect through each jump host in order (ProxyJump chain).
        let mut current_handle: Option<Arc<client::Handle<SshHandler>>> = None;
        for (idx, jump) in jump_hosts.iter().enumerate() {
            let hop_name = format!("跳板{} {}", idx + 1, jump.host);
            // Jump hosts without an explicit `user@` reuse the target login user.
            let jump_user = if jump.username.trim().is_empty() {
                username
            } else {
                jump.username.as_str()
            };
            let jump_secret = profiles::load_secret(&profiles::jump_secret_key(&jump.host, jump_user));
            // Any hop after the first is reached through a direct-tcpip channel on the
            // previous hop, so the full ProxyJump chain is honoured.
            let handle = if let Some(prev) = &current_handle {
                Self::connect_via_handle(
                    Arc::clone(&config),
                    prev,
                    &jump.host,
                    jump.port,
                    jump_user,
                    jump.auth.clone(),
                    jump_secret,
                    host_key_tx.clone(),
                    &ctx,
                    "",
                    "",
                )
                .await
                .map_err(|e| format!("{hop_name}: {e}"))?
            } else {
                Self::connect_one(
                    Arc::clone(&config),
                    &jump.host,
                    jump.port,
                    jump_user,
                    jump.auth.clone(),
                    jump_secret,
                    host_key_tx.clone(),
                    &ctx,
                )
                .await
                .map_err(|e| format!("{hop_name}: {e}"))?
            };
            current_handle = Some(Arc::new(handle));
        }

        // Now connect to the final target through the last jump host (if any).
        let final_handle = if let Some(jump_handle) = &current_handle {
            let handle = Self::connect_via_handle(
                config,
                jump_handle,
                host,
                port,
                username,
                auth,
                secret,
                host_key_tx,
                &ctx,
                "通过跳板机",
                "目标机",
            )
            .await?;
            Arc::new(handle)
        } else {
            // Direct connection, no jump hosts.
            let handle = Self::connect_one(
                config,
                host,
                port,
                username,
                auth,
                secret,
                host_key_tx,
                &ctx,
            )
            .await?;
            Arc::new(handle)
        };

        let handle = final_handle;
        let mut channel = handle
            .channel_open_session()
            .await
            .map_err(|e| format!("打开 SSH 会话通道失败: {e}"))?;
        channel
            .request_pty(
                true,
                "xterm-256color",
                cols as u32,
                rows as u32,
                0,
                0,
                &[],
            )
            .await
            .map_err(|e| format!("请求远程 PTY 失败: {e}"))?;
        channel
            .request_shell(true)
            .await
            .map_err(|e| format!("启动远程 Shell 失败: {e}"))?;

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<BackendMsg>();
        let writer: Box<dyn Write + Send> = Box::new(ChannelWriter { tx: tx.clone() });
        let writer = Arc::new(Mutex::new(writer));

        let proxy = EventProxy {
            ctx: ctx.clone(),
            writer: writer.clone(),
        };
        let dims = TermDimensions { cols, rows };
        let term = Arc::new(Mutex::new(Term::new(term_config(scrollback_lines), &dims, proxy)));

        // Start local TCP port forwards (-L) if configured.
        let (forward_shutdown, _) = tokio::sync::watch::channel(false);
        let mut forward_notes = Vec::new();
        for fwd in local_forwards {
            match tokio::net::TcpListener::bind(("127.0.0.1", fwd.local_port)).await {
                Ok(listener) => {
                    forward_notes.push(format!(
                        "转发已开启: 127.0.0.1:{} -> {}:{}",
                        fwd.local_port, fwd.remote_host, fwd.remote_port
                    ));
                    let handle_fwd = Arc::clone(&handle);
                    let mut stop_rx = forward_shutdown.subscribe();
                    let remote_host = fwd.remote_host.clone();
                    let remote_port = fwd.remote_port;
                    tokio::spawn(async move {
                        loop {
                            tokio::select! {
                                _ = stop_rx.changed() => {
                                    if *stop_rx.borrow() {
                                        break;
                                    }
                                }
                                accepted = listener.accept() => {
                                    let Ok((mut tcp_stream, peer_addr)) = accepted else {
                                        break;
                                    };
                                    let h = Arc::clone(&handle_fwd);
                                    let rhost = remote_host.clone();
                                    tokio::spawn(async move {
                                        if let Ok(channel) = h
                                            .channel_open_direct_tcpip(
                                                rhost,
                                                remote_port as u32,
                                                "127.0.0.1",
                                                peer_addr.port() as u32,
                                            )
                                            .await
                                        {
                                            let mut ssh_stream = channel.into_stream();
                                            let _ = tokio::io::copy_bidirectional(
                                                &mut tcp_stream,
                                                &mut ssh_stream,
                                            )
                                            .await;
                                        }
                                    });
                                }
                            }
                        }
                    });
                }
                Err(err) => {
                    forward_notes.push(format!(
                        "转发失败 127.0.0.1:{}: {err}",
                        fwd.local_port
                    ));
                }
            }
        }

        let exited = Arc::new(AtomicBool::new(false));
        let exited_cleanly = Arc::new(AtomicBool::new(false));
        let clean_exit_flag = Arc::clone(&exited_cleanly);
        let task_term = Arc::clone(&term);
        let task_ctx = ctx.clone();
        let task_exited = Arc::clone(&exited);

        tokio::spawn(async move {
            let mut processor: Processor = Processor::new();
            loop {
                tokio::select! {
                    maybe = rx.recv() => {
                        match maybe {
                            Some(BackendMsg::Data(data)) => {
                                if channel.data_bytes(data).await.is_err() {
                                    break;
                                }
                            }
                            Some(BackendMsg::Resize { cols, rows, pixel_width, pixel_height }) => {
                                let _ = channel.window_change(cols, rows, pixel_width, pixel_height).await;
                            }
                            None => {
                                let _ = channel.eof().await;
                                break;
                            }
                        }
                    }
                    maybe = channel.wait() => {
                        match maybe {
                            Some(ChannelMsg::Data { data })
                            | Some(ChannelMsg::ExtendedData { data, .. }) => {
                                if let Ok(mut guard) = task_term.lock() {
                                    processor.advance(&mut *guard, &data[..]);
                                }
                                task_ctx.request_repaint();
                            }
                            Some(ChannelMsg::ExitStatus { .. }) => {
                                // The remote shell reported an exit status: treat as an intentional
                                // exit so auto-reconnect does not immediately resurrect the session.
                                clean_exit_flag.store(true, Ordering::SeqCst);
                            }
                            Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => break,
                            _ => {}
                        }
                    }
                }
            }
            task_exited.store(true, Ordering::SeqCst);
            task_ctx.request_repaint();
        });

        Ok(Self {
            term,
            writer,
            backend: Backend::Ssh {
                handle: Arc::clone(&handle),
                tx,
                forward_shutdown,
            },
            exited,
            exited_cleanly,
            forward_notes,
        })
    }

    pub fn ssh_handle(&self) -> Option<Arc<client::Handle<SshHandler>>> {
        match &self.backend {
            Backend::Ssh { handle, .. } => Some(Arc::clone(handle)),
            Backend::Local { .. } => None,
        }
    }

    pub fn write(&self, data: &[u8]) {
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.write_all(data);
            let _ = writer.flush();
        }
    }

    pub fn resize(&self, cols: usize, rows: usize, cell_w: f32, cell_h: f32, ppp: f32) {
        if let Ok(mut term) = self.term.lock() {
            term.resize(TermDimensions { cols, rows });
        }

        match &self.backend {
            Backend::Local { master, .. } => {
                let px = |value: f32| value.clamp(0.0, u16::MAX as f32) as u16;
                let size = PtySize {
                    rows: rows as u16,
                    cols: cols as u16,
                    pixel_width: px(cols as f32 * cell_w * ppp),
                    pixel_height: px(rows as f32 * cell_h * ppp),
                };
                if let Err(err) = master.resize(size) {
                    eprintln!("failed to resize pty: {err}");
                }
            }
            Backend::Ssh { tx, .. } => {
                let px = |value: f32| value.clamp(0.0, u32::MAX as f32) as u32;
                let _ = tx.send(BackendMsg::Resize {
                    cols: cols as u32,
                    rows: rows as u32,
                    pixel_width: px(cols as f32 * cell_w * ppp),
                    pixel_height: px(rows as f32 * cell_h * ppp),
                });
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        match &mut self.backend {
            Backend::Local { killer, .. } => {
                let _ = killer.kill();
            }
            Backend::Ssh {
                handle,
                forward_shutdown,
                ..
            } => {
                let _ = forward_shutdown.send(true);
                let handle = Arc::clone(handle);
                runtime().spawn(async move {
                    let _ = handle
                        .disconnect(Disconnect::ByApplication, "", "English")
                        .await;
                });
            }
        }
    }
}

#[cfg(windows)]
fn default_shell() -> (String, Vec<String>) {
    if let Ok(shell) = std::env::var("RUST_TERM_SHELL") {
        return (shell, Vec::new());
    }
    if let Ok(root) = std::env::var("SystemRoot") {
        let powershell = format!("{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
        if std::path::Path::new(&powershell).exists() {
            return (powershell, vec!["-NoLogo".to_owned()]);
        }
    }
    let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned());
    (comspec, Vec::new())
}

#[cfg(target_os = "macos")]
fn default_shell() -> (String, Vec<String>) {
    if let Ok(shell) = std::env::var("RUST_TERM_SHELL") {
        return (shell, Vec::new());
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_owned());
    // Login shell ensures ~/.zprofile and Homebrew/Cargo PATH are loaded when launched from Finder.
    (shell, vec!["-l".to_owned()])
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn default_shell() -> (String, Vec<String>) {
    if let Ok(shell) = std::env::var("RUST_TERM_SHELL") {
        return (shell, Vec::new());
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_owned());
    (shell, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawns_shell_and_exits() {
        let ctx = egui::Context::default();
        let shell = if cfg!(windows) { Some("cmd.exe") } else { None };
        let session = Session::spawn_local(&ctx, 80, 24, 10_000, shell).expect("spawn pty session");
        std::thread::sleep(std::time::Duration::from_millis(150));
        session.write(b"exit\r\n");
        for _ in 0..100 {
            if session.exited.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("shell did not exit after exit");
    }
}
