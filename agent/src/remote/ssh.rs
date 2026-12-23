//! SSH entry point for the Align GUI: the agent's only way in.
//!
//! Only public-key login with Ed25519, ECDSA P-384 or P-521 keys listed in the admin keys file
//! (mounted read-only from the host, so neither the agent nor a server it runs can add one).
//! Key exchange is mlkem768x25519-sha256 only, ciphers chacha20-poly1305 / aes256-gcm.
//! After login the client opens a session channel with the `align-rpc` subsystem, which
//! carries the tools as MCP JSON-RPC, one message per line. Jars are sent on further channels
//! with `align-upload` (see [`upload`]); staged downloads are fetched with `align-download`
//! (see [`download`]). Shell, exec, pty and forwarding are refused.

use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use http::request::Parts;
use rand::Rng;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt,
    model::{CallToolRequestParams, CallToolResponse, ListToolsResult, PaginatedRequestParams, ServerConfig},
    service::RequestContext,
};
use russh::{
    Channel, ChannelId, MethodKind, Preferred, cipher, compression, kex,
    keys::{
        Algorithm, EcdsaCurve, HashAlg, PrivateKey, PublicKey,
        ssh_key::{LineEnding, private::Ed25519Keypair},
    },
    mac,
    server::{self, Auth, ChannelOpenHandle, Msg, PublicKeyOffer, Session, VerifiedPublicKey},
};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
};

use crate::{instance::Manager, remote::{audit::Audit, mcp::{Agent, AlignRpc}}};

/// Subsystem name the GUI requests.
pub const SUBSYSTEM: &str = "align-rpc";
/// Subsystem for sending one jar to the upload staging area.
pub const UPLOAD_SUBSYSTEM: &str = "align-upload";
/// Subsystem for fetching one staged download (`file_download`).
pub const DOWNLOAD_SUBSYSTEM: &str = "align-download";
/// Uploads and downloads running at the same time on one connection.
const MAX_TRANSFERS: usize = 2;
const MAX_UPLOAD_HEADER: u64 = 1024;
/// Logged-in connections at the same time.
const MAX_SESSIONS: usize = 8;
/// Connections that have not logged in yet; the oldest one gives way to a new one.
const MAX_WAITING: usize = 32;
const MAX_WAITING_PER_ADDRESS: usize = 4;
/// Time to log in.
const LOGIN_TIME: Duration = Duration::from_secs(20);
const MAX_KEYS_FILE: u64 = 1024 * 1024;

/// Algorithms offered: post-quantum hybrid key exchange only, AEAD ciphers only, no
/// compression. Strict kex (Terrapin) and ext-info are protocol extensions, not algorithms.
pub fn preferred() -> Preferred {
    Preferred {
        kex: Cow::Borrowed(&[
            kex::MLKEM768X25519_SHA256,
            kex::EXTENSION_SUPPORT_AS_SERVER,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
        ]),
        host_key_certificates: Cow::Borrowed(&[]),
        key: Cow::Borrowed(&[Algorithm::Ed25519]),
        cipher: Cow::Borrowed(&[cipher::CHACHA20_POLY1305, cipher::AES_256_GCM]),
        // Not used with the AEAD ciphers above; listed because the field must not be empty.
        mac: Cow::Borrowed(&[mac::HMAC_SHA512_ETM, mac::HMAC_SHA256_ETM]),
        compression: Cow::Borrowed(&[compression::NONE]),
    }
}

/// Client keys accepted for login.
pub fn is_supported(key: &PublicKey) -> bool {
    matches!(
        key.algorithm(),
        Algorithm::Ed25519
            | Algorithm::Ecdsa { curve: EcdsaCurve::NistP384 }
            | Algorithm::Ecdsa { curve: EcdsaCurve::NistP521 }
    )
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// One admin key from `admin_keys`.
#[derive(Debug, Clone)]
pub struct AdminKey {
    pub key: PublicKey,
    /// Audit identity: `ssh:<comment>`, or `ssh:<fingerprint prefix>` without a comment.
    pub agent: String,
}

/// Parse a file in authorized_keys format. Options before the key type (from=, command=…)
/// are ignored: setup.sh strips them and warns. Unsupported or broken lines are skipped.
pub fn parse_admin_keys(text: &str) -> Vec<AdminKey> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|line| {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let start = tokens
                .iter()
                .position(|t| t.starts_with("ssh-") || t.starts_with("ecdsa-") || t.starts_with("sk-"))?;
            let key = PublicKey::from_openssh(&tokens[start..].join(" ")).ok()?;
            if !is_supported(&key) {
                return None;
            }
            let comment: String = key
                .comment()
                .as_str_lossy()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect();
            let agent = if comment.trim().is_empty() {
                let fp = fingerprint(&key);
                format!("ssh:{}", &fp[..fp.len().min(19)])
            } else {
                format!("ssh:{}", comment.trim())
            };
            Some(AdminKey { key, agent })
        })
        .collect()
}

fn read_admin_keys(path: &Path) -> Vec<AdminKey> {
    let read = || -> Result<String> {
        let len = std::fs::metadata(path)?.len();
        if len > MAX_KEYS_FILE {
            bail!("larger than 1 MB");
        }
        Ok(std::fs::read_to_string(path)?)
    };
    match read() {
        Ok(t) => parse_admin_keys(&t),
        Err(e) => {
            if path.exists() {
                tracing::error!("cannot read {}: {e:#}", path.display());
            }
            Vec::new()
        }
    }
}

/// The host key, created on first start (Ed25519, OpenSSH format, mode 0600).
pub fn load_or_create_host_key(path: &Path) -> Result<PrivateKey> {
    if !path.exists() {
        let mut seed = [0u8; 32];
        rand::rng().fill_bytes(&mut seed);
        let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
        let text = key.to_openssh(LineEnding::LF).context("encode SSH host key")?;
        crate::util::write_private(path, text.as_bytes())?;
        tracing::info!("generated a new SSH host key at {}", path.display());
    }
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let key = PrivateKey::from_openssh(text.as_bytes()).with_context(|| format!("parse {}", path.display()))?;
    if key.is_encrypted() || key.algorithm() != Algorithm::Ed25519 {
        bail!("{} must be an unencrypted Ed25519 key", path.display());
    }
    Ok(key)
}

pub struct SshService {
    pub listen: SocketAddr,
    pub keys_file: PathBuf,
    pub host_key_file: PathBuf,
    pub mgr: Arc<Manager>,
    pub audit: Arc<Audit>,
}

impl SshService {
    /// Start listening when admin keys exist (returns the bound address); otherwise log why not.
    pub async fn spawn(self) -> Result<Option<SocketAddr>> {
        let keys = read_admin_keys(&self.keys_file);
        if keys.is_empty() {
            tracing::warn!(
                "{} has no supported admin key (Ed25519, ECDSA P-384/P-521): \
                 the SSH port stays closed. Add a key on the host (see setup.sh) and restart the agent.",
                self.keys_file.display()
            );
            return Ok(None);
        }
        let host_key = load_or_create_host_key(&self.host_key_file)?;
        let fp = fingerprint(host_key.public_key());
        let mut config = server::Config::default();
        config.methods = (&[MethodKind::PublicKey][..]).into();
        config.keys = vec![host_key];
        config.preferred = preferred();
        config.auth_rejection_time = Duration::from_secs(1);
        config.auth_rejection_time_initial = Some(Duration::from_millis(50));
        config.max_auth_attempts = 3;
        config.inactivity_timeout = Some(Duration::from_secs(900));
        config.keepalive_interval = Some(Duration::from_secs(60));
        config.nodelay = true;
        let config = Arc::new(config);
        let listener = TcpListener::bind(self.listen)
            .await
            .with_context(|| format!("SSH: cannot listen on {}", self.listen))?;
        let addr = listener.local_addr()?;
        tracing::info!("SSH (GUI) listening on {addr} with {} admin key(s); host key {fp}", keys.len());
        let svc = Arc::new(self);
        tokio::spawn(async move { svc.accept_loop(listener, config).await });
        Ok(Some(addr))
    }

    async fn accept_loop(self: Arc<Self>, listener: TcpListener, config: Arc<server::Config>) {
        let slots = Arc::new(Semaphore::new(MAX_SESSIONS));
        let waiting = Arc::new(Waiting::default());
        let mut id = 0u64;
        loop {
            let (socket, peer) = match listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!("SSH accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            let _ = socket.set_nodelay(true);
            id += 1;
            let logged_in = waiting.add(id, peer.ip().to_canonical());
            let socket = UntilLogin { socket, gate: Some((logged_in, Box::pin(tokio::time::sleep(LOGIN_TIME)))) };
            let handler = Conn {
                svc: self.clone(),
                peer,
                agent: None,
                login: Login { id, waiting: waiting.clone() },
                slots: slots.clone(),
                slot: None,
                pending: HashMap::new(),
                mcp_started: false,
                transfers: Arc::new(AtomicUsize::new(0)),
            };
            let config = config.clone();
            tokio::spawn(async move {
                match server::run_stream(config, socket, handler).await {
                    Ok(running) => {
                        if let Err(e) = running.await {
                            tracing::debug!(%peer, "SSH connection ended: {e:#}");
                        }
                    }
                    Err(e) => tracing::info!(%peer, "SSH handshake failed: {e:#}"),
                }
            });
        }
    }

    /// The admin key matching `key`, read from the file on every login so setup.sh changes
    /// apply without a restart.
    fn find(&self, key: &PublicKey) -> Option<AdminKey> {
        if !is_supported(key) {
            return None;
        }
        read_admin_keys(&self.keys_file).into_iter().find(|a| a.key.key_data() == key.key_data())
    }
}

/// Connections that have not logged in, oldest first. They never use up the logged-in slots, so
/// silent connections cannot lock the admins out.
#[derive(Default)]
struct Waiting(Mutex<Vec<(u64, IpAddr, oneshot::Sender<()>)>>);

impl Waiting {
    /// Add a connection. The receiver gets `()` at login, and an error when the connection has to
    /// give way to a newer one.
    fn add(&self, id: u64, ip: IpAddr) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let mut w = self.0.lock().unwrap();
        if w.iter().filter(|c| c.1 == ip).count() >= MAX_WAITING_PER_ADDRESS {
            let i = w.iter().position(|c| c.1 == ip).unwrap_or(0);
            w.remove(i);
        } else if w.len() >= MAX_WAITING {
            w.remove(0);
        }
        w.push((id, ip, tx));
        rx
    }

    fn take(&self, id: u64) -> Option<oneshot::Sender<()>> {
        let mut w = self.0.lock().unwrap();
        let i = w.iter().position(|c| c.0 == id)?;
        Some(w.remove(i).2)
    }
}

/// The socket of a connection; reading fails when it has to end before the login, which ends the
/// session whatever state it is in.
struct UntilLogin {
    socket: TcpStream,
    /// Login signal from `Waiting` and the deadline; `None` once logged in.
    gate: Option<(oneshot::Receiver<()>, Pin<Box<tokio::time::Sleep>>)>,
}

impl AsyncRead for UntilLogin {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if let Some((logged_in, deadline)) = &mut self.gate {
            match Pin::new(logged_in).poll(cx) {
                Poll::Ready(Ok(())) => self.gate = None,
                Poll::Ready(Err(_)) => return Poll::Ready(Err(io::Error::other("too many connections are waiting to log in"))),
                Poll::Pending if deadline.as_mut().poll(cx).is_ready() => {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "no login in time")));
                }
                Poll::Pending => {}
            }
        }
        Pin::new(&mut self.socket).poll_read(cx, buf)
    }
}

impl AsyncWrite for UntilLogin {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.socket).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

/// A connection's place in `Waiting`, given up when the connection ends.
struct Login {
    id: u64,
    waiting: Arc<Waiting>,
}

impl Drop for Login {
    fn drop(&mut self) {
        self.waiting.take(self.id);
    }
}

struct Conn {
    svc: Arc<SshService>,
    peer: SocketAddr,
    agent: Option<String>,
    login: Login,
    slots: Arc<Semaphore>,
    /// Held from login to the end of the connection.
    slot: Option<OwnedSemaphorePermit>,
    pending: HashMap<ChannelId, Channel<Msg>>,
    /// The MCP subsystem runs at most once per connection.
    mcp_started: bool,
    /// Upload and download channels in progress.
    transfers: Arc<AtomicUsize>,
}

impl Conn {
    fn deny(&self, channel: ChannelId, session: &mut Session, what: &str) -> anyhow::Result<()> {
        tracing::warn!(peer = %self.peer, "SSH: refused {what} request");
        session.channel_failure(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

impl server::Handler for Conn {
    type Error = anyhow::Error;

    async fn auth_publickey_offered(&mut self, _user: &str, offer: PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        Ok(if self.svc.find(offer.public_key).is_some() { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(&mut self, _user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        match self.svc.find(key.public_key) {
            Some(a) => {
                if self.slot.is_none() {
                    let Ok(slot) = self.slots.clone().try_acquire_owned() else {
                        tracing::warn!(peer = %self.peer, agent = %a.agent, "SSH: {MAX_SESSIONS} connections are logged in already; refused");
                        bail!("too many connections");
                    };
                    self.slot = Some(slot);
                    if let Some(tx) = self.login.waiting.take(self.login.id) {
                        let _ = tx.send(());
                    }
                }
                tracing::info!(peer = %self.peer, agent = %a.agent, "SSH login");
                self.agent = Some(a.agent);
                Ok(Auth::Accept)
            }
            None => {
                tracing::warn!(peer = %self.peer, fp = %fingerprint(key.public_key), "SSH key rejected");
                Ok(Auth::reject())
            }
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        // One MCP channel plus a few transfer channels per connection.
        if self.agent.is_none() || self.pending.len() >= 2 || self.transfers.load(Ordering::SeqCst) >= MAX_TRANSFERS {
            drop(reply); // not answered = refused
            return Ok(());
        }
        self.pending.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), Self::Error> {
        let (Some(agent), Some(channel)) = (self.agent.clone(), self.pending.remove(&id)) else {
            return self.deny(id, session, "subsystem");
        };
        if name == UPLOAD_SUBSYSTEM || name == DOWNLOAD_SUBSYSTEM {
            if self.transfers.fetch_add(1, Ordering::SeqCst) >= MAX_TRANSFERS {
                self.transfers.fetch_sub(1, Ordering::SeqCst);
                return self.deny(id, session, "transfer (too many at once)");
            }
            session.channel_success(id)?;
            let (svc, peer, transfers) = (self.svc.clone(), self.peer, self.transfers.clone());
            let up = name == UPLOAD_SUBSYSTEM;
            tokio::spawn(async move {
                let r = if up { upload(&svc, &agent, channel).await } else { download(&svc, &agent, channel).await };
                if let Err(e) = r {
                    tracing::info!(%peer, %agent, "SSH transfer channel failed: {e:#}");
                }
                transfers.fetch_sub(1, Ordering::SeqCst);
            });
            return Ok(());
        }
        if name != SUBSYSTEM || self.mcp_started {
            return self.deny(id, session, "unknown or repeated subsystem");
        }
        self.mcp_started = true;
        session.channel_success(id)?;
        let svc = self.svc.clone();
        let peer = self.peer;
        tokio::spawn(async move {
            let mcp = SshMcp::new(
                AlignRpc::new(svc.mgr.clone(), svc.audit.clone()),
                &agent,
            );
            match mcp.serve(channel.into_stream()).await {
                Ok(running) => {
                    let _ = running.waiting().await;
                }
                Err(e) => tracing::info!(%peer, "SSH MCP session failed to start: {e}"),
            }
            tracing::info!(%peer, %agent, "SSH session closed");
        });
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.deny(channel, session, "shell")
    }

    async fn exec_request(&mut self, channel: ChannelId, _data: &[u8], session: &mut Session) -> Result<(), Self::Error> {
        self.deny(channel, session, "exec")
    }

    #[allow(clippy::too_many_arguments)]
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.deny(channel, session, "pty")
    }

    async fn tcpip_forward(&mut self, _address: &str, _port: &mut u32, _session: &mut Session) -> Result<bool, Self::Error> {
        Ok(false)
    }
}

#[derive(Deserialize)]
struct UploadHeader {
    filename: String,
    size: u64,
}

/// One jar over an `align-upload` channel. The client sends a JSON line
/// `{"filename": "X.jar", "size": N}`, then exactly N bytes, then EOF. The reply is one JSON
/// line: the upload's metadata (upload_id, size, sha256, ...), or `{"error": "..."}`; then the channel closes.
async fn upload(svc: &SshService, agent: &str, channel: Channel<Msg>) -> Result<()> {
    let mut r = BufReader::new(channel.into_stream());
    let mut line = Vec::new();
    let reply = async {
        let mut head = (&mut r).take(MAX_UPLOAD_HEADER);
        tokio::time::timeout(Duration::from_secs(30), head.read_until(b'\n', &mut line))
            .await
            .map_err(|_| "no upload header within 30 seconds".to_string())?
            .map_err(|e| format!("upload interrupted: {e}"))?;
        let h: UploadHeader = serde_json::from_slice(&line)
            .map_err(|e| format!("bad upload header (expected {{\"filename\", \"size\"}} and a newline): {e}"))?;
        let max = svc.mgr.cfg.max_upload_bytes;
        if h.size > max {
            let e = crate::remote::upload::too_large(max).message().to_string();
            svc.audit.record(agent, None, "upload", json!({"filename": h.filename}), &Err(e.clone()));
            return Err(e);
        }
        crate::remote::upload::receive(&svc.mgr, &svc.audit, agent, &h.filename, (&mut r).take(h.size), Some(h.size))
            .await
            .map_err(|e| e.message().to_string())
    }
    .await;
    let mut out = match reply {
        Ok(v) => v.to_string(),
        Err(e) => json!({"error": e}).to_string(),
    };
    out.push('\n');
    let w = r.get_mut();
    w.write_all(out.as_bytes()).await?;
    w.shutdown().await?;
    Ok(())
}

#[derive(Deserialize)]
struct DownloadRequest {
    download_id: String,
}

/// One staged download over an `align-download` channel. The client sends a JSON line
/// `{"download_id": "..."}`. The reply is a JSON line `{"filename", "size", "sha256", "kind"}`
/// followed by exactly `size` bytes, or `{"error": "..."}`; then the channel closes.
async fn download(svc: &SshService, agent: &str, channel: Channel<Msg>) -> Result<()> {
    let mut r = BufReader::new(channel.into_stream());
    let mut line = Vec::new();
    let found = async {
        let mut head = (&mut r).take(MAX_UPLOAD_HEADER);
        tokio::time::timeout(Duration::from_secs(30), head.read_until(b'\n', &mut line))
            .await
            .map_err(|_| "no download request within 30 seconds".to_string())?
            .map_err(|e| format!("download request interrupted: {e}"))?;
        let req: DownloadRequest = serde_json::from_slice(&line)
            .map_err(|e| format!("bad download request (expected {{\"download_id\"}} and a newline): {e}"))?;
        svc.mgr.downloads.get(&req.download_id).map_err(|e| {
            let msg = format!("{e:#}");
            svc.audit.record(agent, None, "download", json!({"download_id": req.download_id}), &Err(msg.clone()));
            msg
        })
    }
    .await;
    let w = r.get_mut();
    let (meta, path) = match found {
        Ok(x) => x,
        Err(e) => {
            w.write_all(format!("{}\n", json!({"error": e})).as_bytes()).await?;
            w.shutdown().await?;
            return Ok(());
        }
    };
    let mut file = tokio::fs::File::open(&path).await?;
    let head = json!({"filename": meta.filename, "size": meta.size, "sha256": meta.sha256, "kind": meta.kind});
    w.write_all(format!("{head}\n").as_bytes()).await?;
    let sent = tokio::io::copy(&mut file, w).await;
    let outcome = match &sent {
        Ok(n) if *n == meta.size => Ok("sent".to_string()),
        Ok(n) => Err(format!("sent {n} of {} bytes", meta.size)),
        Err(e) => Err(format!("interrupted: {e}")),
    };
    svc.audit.record(
        agent,
        Some(&meta.instance),
        "download",
        json!({"download_id": meta.download_id, "filename": meta.filename, "size": meta.size}),
        &outcome,
    );
    w.shutdown().await?;
    Ok(())
}

/// The MCP tools read the caller from the HTTP request parts (`Extension<Parts>`). Over SSH
/// there is no HTTP request, so this wrapper supplies parts that carry the SSH identity.
#[derive(Clone)]
struct SshMcp {
    inner: AlignRpc,
    parts: Parts,
}

impl SshMcp {
    fn new(inner: AlignRpc, agent: &str) -> Self {
        let (mut parts, ()) = http::Request::new(()).into_parts();
        parts.extensions.insert(Agent(agent.to_string()));
        Self { inner, parts }
    }
}

impl ServerHandler for SshMcp {
    fn get_info(&self) -> ServerConfig {
        self.inner.get_info()
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        self.inner.list_tools(request, context).await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        context.extensions.insert(self.parts.clone());
        self.inner.call_tool(request, context).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPmAcC3fHWrz9PFZzpUJpBWJrKd9FFjQBO24ww64+Vs6 tester@desk";

    #[test]
    fn admin_keys_parse_options_comments_and_types() {
        let text = format!(
            "# comment\n\nfrom=\"10.0.0.0/8\",no-pty {ED}\n\
             ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQC0 rsa-key\nnot a key\n"
        );
        let keys = parse_admin_keys(&text);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].agent, "ssh:tester@desk");
    }

    #[test]
    fn agent_without_comment_uses_fingerprint() {
        let line = ED.rsplit_once(' ').unwrap().0;
        let keys = parse_admin_keys(line);
        assert!(keys[0].agent.starts_with("ssh:SHA256:"), "{}", keys[0].agent);
    }

    #[test]
    fn host_key_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("host_ed25519");
        let a = load_or_create_host_key(&p).unwrap();
        let b = load_or_create_host_key(&p).unwrap();
        assert_eq!(fingerprint(a.public_key()), fingerprint(b.public_key()));
    }

    /// A config like the one setup.sh produces, rooted in `dir`.
    fn test_config(dir: &Path) -> crate::config::Config {
        // The PaperMC client (reqwest) needs a process-wide rustls provider, as in main.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        crate::config::Config {
            data_dir: dir.to_path_buf(),
            ssh_listen: "127.0.0.1:0".parse().unwrap(),
            admin_keys: dir.join("admin_keys"),
            javas: [("25".to_string(), PathBuf::from("java"))].into(),
            default_java: "25".into(),
            boot_timeout: Duration::from_secs(60),
            stop_timeout: Duration::from_secs(10),
            autostart_delay: Duration::from_secs(1),
            max_upload_bytes: 1 << 20,
            eula_accepted: true,
            eula_accepted_at: "test".into(),
        }
    }

    struct Client {
        seen: Arc<std::sync::Mutex<Option<String>>>,
    }

    impl russh::client::Handler for Client {
        type Error = russh::Error;
        async fn check_server_key(&mut self, key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            if let russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } = key {
                *self.seen.lock().unwrap() = Some(fingerprint(key));
            }
            Ok(true)
        }
    }

    fn client_config(kex: &'static [kex::Name]) -> Arc<russh::client::Config> {
        let mut c = russh::client::Config::default();
        c.preferred = Preferred { kex: Cow::Borrowed(kex), ..Preferred::DEFAULT };
        Arc::new(c)
    }

    async fn start(dir: &Path, admin_line: &str) -> (SocketAddr, Arc<Audit>) {
        let cfg = test_config(dir);
        let paths = cfg.paths();
        let mgr = Manager::new(cfg, crate::text::redact::Redactor::default()).unwrap();
        std::fs::write(dir.join("admin_keys"), admin_line).unwrap();
        let audit = Arc::new(Audit::new(paths.audit_file(), crate::text::redact::Redactor::default()));
        let addr = SshService {
            listen: "127.0.0.1:0".parse().unwrap(),
            keys_file: dir.join("admin_keys"),
            host_key_file: paths.ssh_dir().join("host_ed25519"),
            mgr,
            audit: audit.clone(),
        }
        .spawn()
        .await
        .unwrap()
        .expect("listening");
        (addr, audit)
    }

    fn new_key(comment: &str) -> PrivateKey {
        let mut seed = [0u8; 32];
        rand::rng().fill_bytes(&mut seed);
        let mut k = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
        k.set_comment(comment);
        k
    }

    #[tokio::test]
    async fn gui_session_over_ssh_gets_the_tools() {
        use rmcp::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let key = new_key("tester@pc");
        let line = key.public_key().to_openssh().unwrap();
        let (addr, _audit) = start(dir.path(), &line).await;

        let seen = Arc::new(std::sync::Mutex::new(None));
        let mut h = russh::client::connect(
            client_config(&[kex::MLKEM768X25519_SHA256, kex::EXTENSION_SUPPORT_AS_CLIENT, kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT]),
            addr,
            Client { seen: seen.clone() },
        )
        .await
        .unwrap();
        assert!(seen.lock().unwrap().as_deref().unwrap().starts_with("SHA256:"));
        let auth = h
            .authenticate_publickey("align", russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), None))
            .await
            .unwrap();
        assert!(auth.success());
        let ch = h.channel_open_session().await.unwrap();
        ch.request_subsystem(true, SUBSYSTEM).await.unwrap();
        let client = ().serve(ch.into_stream()).await.unwrap();

        let tools = client.list_all_tools().await.unwrap();
        let names: Vec<_> = tools.iter().map(|t| t.name.to_string()).collect();
        for t in ["instance_list", "instance_create", "console_command", "file_read"] {
            assert!(names.iter().any(|n| n == t), "{t} missing from {names:?}");
        }
        for t in ["token_list", "upload_url", "instance_initialize"] {
            assert!(!names.iter().any(|n| n == t), "{t} must not exist");
        }

        let call = |name: &'static str, args: serde_json::Value| {
            let mut p = rmcp::model::CallToolRequestParams::new(name);
            p.arguments = args.as_object().cloned();
            p
        };
        client.call_tool(call("server_info", serde_json::json!({}))).await.unwrap();
        client.call_tool(call("instance_list", serde_json::json!({}))).await.unwrap();

        let log = std::fs::read_to_string(dir.path().join("audit").join("audit.jsonl")).unwrap();
        assert!(log.contains("\"agent\":\"ssh:tester@pc\"") && log.contains("server_info"), "{log}");
        assert!(!log.contains("instance_list"), "GUI polling must not be audited");
        let _ = client.cancel().await;
    }

    #[tokio::test]
    async fn silent_connections_do_not_block_a_login() {
        let dir = tempfile::tempdir().unwrap();
        let key = new_key("tester@pc");
        let (addr, _audit) = start(dir.path(), &key.public_key().to_openssh().unwrap()).await;
        let mut silent = vec![];
        for _ in 0..MAX_SESSIONS + 4 {
            silent.push(tokio::net::TcpStream::connect(addr).await.unwrap());
        }
        let login = async || {
            let kex = &[kex::MLKEM768X25519_SHA256, kex::EXTENSION_SUPPORT_AS_CLIENT];
            let mut h = russh::client::connect(client_config(kex), addr, Client { seen: Default::default() }).await.unwrap();
            let key = russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None);
            h.authenticate_publickey("align", key).await.map(|a| (a.success(), h))
        };
        let mut sessions = vec![];
        for _ in 0..MAX_SESSIONS {
            let (ok, h) = login().await.unwrap();
            assert!(ok);
            sessions.push(h);
        }
        // The oldest silent one was closed (after the server's greeting).
        let mut buf = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), silent[0].read_to_end(&mut buf)).await.expect("closed").ok();
        // Every slot is taken; one more is refused until another ends.
        assert!(!matches!(login().await, Ok((true, _))));
        let h = sessions.pop().unwrap();
        h.disconnect(russh::Disconnect::ByApplication, "", "en").await.unwrap();
        for _ in 0..50 {
            if matches!(login().await, Ok((true, _))) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the slot was not freed");
    }

    /// Send one upload over an `align-upload` channel; returns the reply line as JSON.
    async fn send_upload(
        h: &russh::client::Handle<Client>,
        header: &str,
        body: &[u8],
    ) -> serde_json::Value {
        let ch = h.channel_open_session().await.unwrap();
        ch.request_subsystem(true, UPLOAD_SUBSYSTEM).await.unwrap();
        let mut s = ch.into_stream();
        s.write_all(header.as_bytes()).await.unwrap();
        s.write_all(b"\n").await.unwrap();
        s.write_all(body).await.unwrap();
        s.shutdown().await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out:?}"))
    }

    fn plugin_jar() -> Vec<u8> {
        use std::io::Write as _;
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        z.start_file("plugin.yml", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(b"name: Demo\nversion: '1.2'\nmain: a.B\n").unwrap();
        z.finish().unwrap().into_inner()
    }

    #[tokio::test]
    async fn upload_over_ssh_next_to_mcp() {
        use rmcp::ServiceExt as _;
        let dir = tempfile::tempdir().unwrap();
        let key = new_key("tester@pc");
        let (addr, _audit) = start(dir.path(), &key.public_key().to_openssh().unwrap()).await;
        let mut h = russh::client::connect(
            client_config(&[kex::MLKEM768X25519_SHA256, kex::EXTENSION_SUPPORT_AS_CLIENT]),
            addr,
            Client { seen: Arc::new(std::sync::Mutex::new(None)) },
        )
        .await
        .unwrap();
        let auth = h
            .authenticate_publickey("align", russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), None))
            .await
            .unwrap();
        assert!(auth.success());
        // The MCP session stays open while jars go over their own channels.
        let ch = h.channel_open_session().await.unwrap();
        ch.request_subsystem(true, SUBSYSTEM).await.unwrap();
        let client = ().serve(ch.into_stream()).await.unwrap();

        let jar = plugin_jar();
        let header = serde_json::json!({"filename": "Demo.jar", "size": jar.len()}).to_string();
        let v = send_upload(&h, &header, &jar).await;
        assert_eq!(v["plugin"]["name"], "Demo", "{v}");
        let id = v["upload_id"].as_str().unwrap();
        assert!(dir.path().join("uploads").join(format!("{id}.jar")).exists());

        // Fewer bytes than announced, a bad name, too large, a broken header.
        let short = serde_json::json!({"filename": "Demo.jar", "size": jar.len() + 10}).to_string();
        assert!(send_upload(&h, &short, &jar).await["error"].as_str().unwrap().contains("interrupted"));
        let bad = serde_json::json!({"filename": "../x.sh", "size": jar.len()}).to_string();
        assert!(send_upload(&h, &bad, &jar).await["error"].as_str().unwrap().contains("not acceptable"));
        let big = serde_json::json!({"filename": "Big.jar", "size": 2u64 << 20}).to_string();
        assert!(send_upload(&h, &big, b"").await["error"].as_str().unwrap().contains("exceeds"));
        assert!(send_upload(&h, "not json", &jar).await["error"].as_str().unwrap().contains("header"));

        // Downloads: an unknown or malformed id is answered with an error line.
        let ch = h.channel_open_session().await.unwrap();
        ch.request_subsystem(true, DOWNLOAD_SUBSYSTEM).await.unwrap();
        let mut s = ch.into_stream();
        s.write_all(b"{\"download_id\": \"0123456789abcdef0123456789abcdef\"}\n").await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.contains("not found"), "{out}");

        // A second MCP subsystem on the same connection is refused.
        let ch2 = h.channel_open_session().await.unwrap();
        assert!(ch2.request_subsystem(true, SUBSYSTEM).await.is_err() || {
            let mut s = ch2.into_stream();
            let mut buf = Vec::new();
            s.read_to_end(&mut buf).await.is_ok() && buf.is_empty()
        });

        client.call_tool(rmcp::model::CallToolRequestParams::new("instance_list")).await.unwrap();
        let log = std::fs::read_to_string(dir.path().join("audit").join("audit.jsonl")).unwrap();
        assert!(log.contains("\"agent\":\"ssh:tester@pc\"") && log.contains("\"upload\""), "{log}");
        let _ = client.cancel().await;
        let _ = h.disconnect(russh::Disconnect::ByApplication, "", "en").await;
    }

    #[tokio::test]
    async fn rejects_unknown_key_and_classic_kex() {
        let dir = tempfile::tempdir().unwrap();
        let key = new_key("admin");
        let (addr, _) = start(dir.path(), &key.public_key().to_openssh().unwrap()).await;
        let seen = Arc::new(std::sync::Mutex::new(None));

        // Without ML-KEM the handshake fails.
        let r = russh::client::connect(
            client_config(&[kex::CURVE25519, kex::EXTENSION_SUPPORT_AS_CLIENT]),
            addr,
            Client { seen: seen.clone() },
        )
        .await;
        assert!(r.is_err());

        // A key that is not in admin_keys is refused.
        let mut h = russh::client::connect(
            client_config(&[kex::MLKEM768X25519_SHA256, kex::EXTENSION_SUPPORT_AS_CLIENT]),
            addr,
            Client { seen },
        )
        .await
        .unwrap();
        let other = new_key("intruder");
        let auth = h
            .authenticate_publickey("align", russh::keys::PrivateKeyWithHashAlg::new(Arc::new(other), None))
            .await
            .unwrap();
        assert!(!auth.success());
    }

    #[test]
    fn only_pq_kex_and_aead() {
        let p = preferred();
        assert_eq!(p.kex[0], kex::MLKEM768X25519_SHA256);
        assert!(!p.kex.contains(&kex::CURVE25519));
        assert_eq!(&p.cipher[..], &[cipher::CHACHA20_POLY1305, cipher::AES_256_GCM]);
    }
}
