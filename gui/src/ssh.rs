//! SSH connection to an Align agent and MCP over its `align-rpc` subsystem.
//!
//! Host keys are trusted on first use: without a remembered fingerprint the connection fails
//! with [`ConnectError::UnknownHost`] carrying the server's fingerprint; once the user has
//! compared it (setup.sh prints it) and accepted, the next attempt passes it in
//! `known_fingerprint` and any other key is refused. Same algorithms as the agent: ML-KEM
//! hybrid key exchange only, AEAD ciphers only.

use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use rmcp::{
    RoleClient, ServiceExt,
    model::CallToolRequestParams,
    service::{Peer, RunningService},
};
use russh::{
    ChannelMsg, Disconnect, Preferred, cipher, client, compression, kex,
    keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate},
    mac,
};
use serde_json::Value;

use crate::text::i18n::{tr, trf};

const SUBSYSTEM: &str = "align-rpc";
const UPLOAD_SUBSYSTEM: &str = "align-upload";
const DOWNLOAD_SUBSYSTEM: &str = "align-download";
/// The agent ignores the user name; the key decides.
const SSH_USER: &str = "align";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PRIVATE_FILE: u64 = 64 * 1024;
const PRIVATE_HEADER: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";

#[derive(Debug, Clone, PartialEq)]
pub enum ConnectError {
    /// First connection: show the fingerprint and let the user decide.
    UnknownHost { fingerprint: String },
    HostKeyChanged { expected: String, actual: String },
    AuthRejected,
    NeedsPassphrase,
    WrongPassphrase,
    NotPrivateKey,
    /// Algorithm name of a key the agent does not accept.
    Unsupported(String),
    Key(String),
    Network(String),
    Timeout,
    /// The server refused the subsystem (not an Align agent).
    SubsystemRefused(String),
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

pub fn is_supported(alg: &Algorithm) -> bool {
    matches!(
        alg,
        Algorithm::Ed25519
            | Algorithm::Ecdsa { curve: EcdsaCurve::NistP384 }
            | Algorithm::Ecdsa { curve: EcdsaCurve::NistP521 }
    )
}

fn alg_name(alg: &Algorithm) -> String {
    match alg {
        Algorithm::Ed25519 => "Ed25519".into(),
        Algorithm::Ecdsa { curve } => format!("ECDSA {curve}"),
        other => other.to_string(),
    }
}

fn read_limited(path: &Path) -> Result<String, ConnectError> {
    let len = std::fs::metadata(path).map_err(|e| ConnectError::Key(format!("{}: {e}", path.display())))?.len();
    if len > MAX_PRIVATE_FILE {
        return Err(ConnectError::Key(format!("{} is too large for a key file", path.display())));
    }
    std::fs::read_to_string(path).map_err(|e| ConnectError::Key(format!("{}: {e}", path.display())))
}

/// A private key file found in a folder (not decrypted; the public part is readable).
#[derive(Debug, Clone)]
pub struct FoundKey {
    pub path: PathBuf,
    pub algorithm: String,
    pub comment: String,
    pub fingerprint: String,
    pub encrypted: bool,
    pub supported: bool,
}

/// OpenSSH private keys in `dir` (not recursive), sorted by file name.
pub fn scan_keys(dir: &Path) -> Vec<FoundKey> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && !p.extension().is_some_and(|e| e == "pub"))
        .collect();
    paths.sort();
    paths.into_iter().filter_map(|p| inspect_key(&p).ok()).collect()
}

/// The public facts of a private key file, without decrypting it.
pub fn inspect_key(path: &Path) -> Result<FoundKey, ConnectError> {
    let text = read_limited(path)?;
    if !text.trim_start().starts_with(PRIVATE_HEADER) {
        return Err(ConnectError::NotPrivateKey);
    }
    let key = PrivateKey::from_openssh(text.as_bytes()).map_err(|e| ConnectError::Key(e.to_string()))?;
    let alg = key.algorithm();
    let mut comment = key.comment().as_str_lossy().to_string();
    if comment.is_empty() {
        // An encrypted key keeps its comment in the encrypted part; the .pub file has it too.
        comment = pub_comment(path, key.public_key()).unwrap_or_default();
    }
    Ok(FoundKey {
        fingerprint: fingerprint(key.public_key()),
        comment,
        algorithm: alg_name(&alg),
        encrypted: key.is_encrypted(),
        supported: is_supported(&alg),
        path: path.to_path_buf(),
    })
}

/// Comment of `<path>.pub` when it holds the same key.
fn pub_comment(path: &Path, key: &PublicKey) -> Option<String> {
    let mut p = path.as_os_str().to_owned();
    p.push(".pub");
    let text = read_limited(Path::new(&p)).ok()?;
    let public = PublicKey::from_openssh(text.trim()).ok()?;
    (public.key_data() == key.key_data()).then(|| public.comment().as_str_lossy().to_string())
}

/// Read a private key; `passphrase` is needed only for an encrypted key.
pub fn load_key(path: &Path, passphrase: &str) -> Result<PrivateKey, ConnectError> {
    let text = read_limited(path)?;
    if !text.trim_start().starts_with(PRIVATE_HEADER) {
        return Err(ConnectError::NotPrivateKey);
    }
    let key = PrivateKey::from_openssh(text.as_bytes()).map_err(|e| ConnectError::Key(e.to_string()))?;
    if !is_supported(&key.algorithm()) {
        return Err(ConnectError::Unsupported(alg_name(&key.algorithm())));
    }
    if !key.is_encrypted() {
        return Ok(key);
    }
    if passphrase.is_empty() {
        return Err(ConnectError::NeedsPassphrase);
    }
    key.decrypt(passphrase).map_err(|_| ConnectError::WrongPassphrase)
}

/// Client algorithms: the same restricted set as the agent.
fn preferred() -> Preferred {
    Preferred {
        kex: Cow::Borrowed(&[
            kex::MLKEM768X25519_SHA256,
            kex::EXTENSION_SUPPORT_AS_CLIENT,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
        ]),
        host_key_certificates: Cow::Borrowed(&[]),
        key: Cow::Borrowed(&[Algorithm::Ed25519]),
        cipher: Cow::Borrowed(&[cipher::CHACHA20_POLY1305, cipher::AES_256_GCM]),
        mac: Cow::Borrowed(&[mac::HMAC_SHA512_ETM, mac::HMAC_SHA256_ETM]),
        compression: Cow::Borrowed(&[compression::NONE]),
    }
}

struct Handler {
    expected: Option<String>,
    observed: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(&mut self, server_key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_key else {
            return Ok(false);
        };
        let actual = fingerprint(key);
        *self.observed.lock().unwrap() = Some(actual.clone());
        Ok(self.expected.as_deref() == Some(actual.as_str()))
    }
}

/// A logged-in MCP session over SSH.
pub struct Client {
    ssh: Arc<client::Handle<Handler>>,
    // Keeps the MCP session alive; dropping it closes the channel.
    _svc: RunningService<RoleClient, ()>,
    peer: Peer<RoleClient>,
    /// Audit identity the agent gives this key.
    pub identity: String,
    /// Version of the agent; "?" when it does not say.
    pub version: String,
}

pub struct ConnectOptions {
    pub host: String,
    pub port: u16,
    pub key: PrivateKey,
    pub known_fingerprint: Option<String>,
}

impl Client {
    pub async fn connect(o: ConnectOptions) -> Result<Self, ConnectError> {
        let observed = Arc::new(Mutex::new(None));
        let handler = Handler { expected: o.known_fingerprint.clone(), observed: observed.clone() };
        let mut config = client::Config::default();
        config.preferred = preferred();
        config.inactivity_timeout = Some(Duration::from_secs(300));
        config.keepalive_interval = Some(Duration::from_secs(30));
        config.nodelay = true;
        let config = Arc::new(config);
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, client::connect(config, (o.host.as_str(), o.port), handler))
            .await
            .map_err(|_| ConnectError::Timeout)?;
        let mut ssh = match connected {
            Ok(h) => h,
            Err(e) => {
                let seen = observed.lock().unwrap().clone();
                return Err(match (seen, o.known_fingerprint) {
                    (Some(fingerprint), None) => ConnectError::UnknownHost { fingerprint },
                    (Some(actual), Some(expected)) if actual != expected => ConnectError::HostKeyChanged { expected, actual },
                    _ => ConnectError::Network(explain(&e.to_string())),
                });
            }
        };
        let comment = o.key.comment().as_str_lossy().trim().to_string();
        let key_fp = self::fingerprint(o.key.public_key());
        let auth = ssh
            .authenticate_publickey(SSH_USER, PrivateKeyWithHashAlg::new(Arc::new(o.key), None))
            .await
            .map_err(|e| ConnectError::Network(e.to_string()))?;
        if !auth.success() {
            return Err(ConnectError::AuthRejected);
        }
        let mut channel = ssh.channel_open_session().await.map_err(|e| ConnectError::Network(e.to_string()))?;
        channel
            .request_subsystem(true, SUBSYSTEM)
            .await
            .map_err(|e| ConnectError::Network(e.to_string()))?;
        // Another SSH server refuses the subsystem: say so instead of timing out.
        let reply = tokio::time::timeout(CONNECT_TIMEOUT, async {
            loop {
                match channel.wait().await {
                    Some(ChannelMsg::Success) => return Ok(()),
                    Some(ChannelMsg::Failure) | None => return Err(()),
                    Some(_) => {}
                }
            }
        })
        .await
        .map_err(|_| ConnectError::Timeout)?;
        if reply.is_err() {
            let _ = ssh.disconnect(Disconnect::ByApplication, "subsystem refused", "en").await;
            return Err(ConnectError::SubsystemRefused(SUBSYSTEM.into()));
        }
        let svc = tokio::time::timeout(CONNECT_TIMEOUT, ().serve(channel.into_stream()))
            .await
            .map_err(|_| ConnectError::Timeout)?
            .map_err(|e| ConnectError::Network(format!("MCP: {e}")))?;
        let peer = svc.peer().clone();
        // Same rule as the agent (remote/ssh.rs: parse_admin_keys).
        let identity = if comment.is_empty() {
            format!("ssh:{}", &key_fp[..key_fp.len().min(19)])
        } else {
            format!("ssh:{}", comment.chars().filter(|c| !c.is_control()).take(64).collect::<String>())
        };
        let ssh = Arc::new(ssh);
        let handle = Handle { peer: peer.clone(), ssh: ssh.clone() };
        let info = tokio::time::timeout(CONNECT_TIMEOUT, handle.call_json("server_info", serde_json::json!({}))).await;
        // Shown in one line, so a strange answer is cut.
        let version: String = info.ok().and_then(Result::ok).and_then(|v| Some(v["version"].as_str()?.chars().take(20).collect())).unwrap_or_else(|| "?".into());
        Ok(Self { ssh, _svc: svc, peer, identity, version })
    }

    pub fn handle(&self) -> Handle {
        Handle { peer: self.peer.clone(), ssh: self.ssh.clone() }
    }

    pub async fn close(self) {
        let _ = self.ssh.disconnect(Disconnect::ByApplication, "bye", "en").await;
    }
}

/// A short explanation for common network failures; otherwise the error itself.
fn explain(e: &str) -> String {
    let has = |s: &str| e.to_ascii_lowercase().contains(&s.to_ascii_lowercase());
    // Windows words these in the system language, so the error codes are checked too
    // (10061 / 111 refused, 11001 host not found, 10060 / 110 timed out).
    if has("refused") || has("os error 10061") || has("os error 111)") {
        tr("ssh.refused").into()
    } else if has("No such host") || has("not known") || has("failed to lookup") || has("os error 11001") {
        tr("ssh.host_not_found").into()
    } else if has("NoCommonAlgo") || has("No common") {
        tr("ssh.no_common_algorithm").into()
    } else if has("timed out") || has("os error 10060") || has("os error 110)") {
        tr("ssh.no_answer").into()
    } else {
        e.to_string()
    }
}

/// Cheap, cloneable handle used from background tasks.
#[derive(Clone)]
pub struct Handle {
    peer: Peer<RoleClient>,
    ssh: Arc<client::Handle<Handler>>,
}

impl Handle {
    /// Call a tool; Ok(text) on success, Err(text) when the tool or the transport failed.
    pub async fn call(&self, tool: &'static str, args: Value) -> Result<String, String> {
        let mut p = CallToolRequestParams::new(tool);
        if let Value::Object(m) = args {
            p = p.with_arguments(m);
        }
        let r = self.peer.call_tool(p).await.map_err(|e| format!("{e}"))?;
        let v = serde_json::to_value(&r).map_err(|e| e.to_string())?;
        let text = v["content"]
            .as_array()
            .map(|a| a.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        if v["isError"].as_bool().unwrap_or(false) { Err(text) } else { Ok(text) }
    }

    /// Call a tool whose result is JSON.
    pub async fn call_json(&self, tool: &'static str, args: Value) -> Result<Value, String> {
        let t = self.call(tool, args).await?;
        serde_json::from_str(&t).map_err(|e| format!("unexpected reply from {tool}: {e}"))
    }

    /// Send a jar over its own `align-upload` channel; returns the agent's reply
    /// (`upload_id`, `plugin`, ...). Header line `{"filename", "size"}`, the bytes, EOF.
    pub async fn upload(&self, path: &Path) -> Result<Value, String> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let filename = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| tr("ssh.bad_file_name").to_string())?;
        let mut file = tokio::fs::File::open(path).await.map_err(|e| format!("{}: {e}", path.display()))?;
        let size = file.metadata().await.map_err(|e| e.to_string())?.len();
        let ch = self.ssh.channel_open_session().await.map_err(|e| e.to_string())?;
        ch.request_subsystem(true, UPLOAD_SUBSYSTEM).await.map_err(|e| e.to_string())?;
        let mut s = ch.into_stream();
        let header = serde_json::json!({"filename": filename, "size": size}).to_string() + "\n";
        // A refused upload (too large, bad name) answers before reading the body, so a failed
        // write is not the error to show: the reply below is.
        let sent = async {
            s.write_all(header.as_bytes()).await?;
            tokio::io::copy(&mut file, &mut s).await?;
            s.shutdown().await
        }
        .await;
        let mut out = String::new();
        let read = (&mut s).take(64 * 1024).read_to_string(&mut out).await;
        if out.trim().is_empty() {
            return Err(match (sent, read) {
                (Err(e), _) | (_, Err(e)) => e.to_string(),
                _ => tr("ssh.no_reply").into(),
            });
        }
        let v: Value = serde_json::from_str(out.trim()).map_err(|e| format!("{e}: {out}"))?;
        match v["error"].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(v),
        }
    }

    /// Fetch a staged download (from `file_download`) over an `align-download` channel into
    /// `dest`. Written to `<dest>.part` first and renamed when every byte arrived.
    /// Returns the size.
    pub async fn download(&self, id: &str, dest: &Path) -> Result<u64, String> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        let ch = self.ssh.channel_open_session().await.map_err(|e| e.to_string())?;
        ch.request_subsystem(true, DOWNLOAD_SUBSYSTEM).await.map_err(|e| e.to_string())?;
        let mut r = tokio::io::BufReader::new(ch.into_stream());
        let req = serde_json::json!({"download_id": id}).to_string() + "\n";
        r.get_mut().write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
        let mut line = Vec::new();
        (&mut r).take(64 * 1024).read_until(b'\n', &mut line).await.map_err(|e| e.to_string())?;
        let head: Value = serde_json::from_slice(&line).map_err(|_| tr("ssh.no_reply").to_string())?;
        if let Some(e) = head["error"].as_str() {
            return Err(e.to_string());
        }
        let size = head["size"].as_u64().ok_or_else(|| tr("ssh.no_reply").to_string())?;
        let mut part = dest.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let copied = async {
            let mut f = tokio::fs::File::create(&part).await?;
            let n = tokio::io::copy(&mut (&mut r).take(size), &mut f).await?;
            f.flush().await?;
            Ok::<u64, std::io::Error>(n)
        }
        .await;
        match copied {
            Ok(n) if n == size => {
                tokio::fs::rename(&part, dest).await.map_err(|e| format!("{}: {e}", dest.display()))?;
                Ok(size)
            }
            Ok(n) => {
                let _ = tokio::fs::remove_file(&part).await;
                Err(trf("ssh.download_interrupted", &[("got", &n), ("size", &size)]))
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&part).await;
                Err(format!("{}: {e}", part.display()))
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        self.peer.is_transport_closed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::{LineEnding, private::Ed25519Keypair, rand_core};

    fn write_key(dir: &Path, name: &str, pass: Option<&str>) -> PathBuf {
        let mut k = PrivateKey::from(Ed25519Keypair::from_seed(&[7u8; 32]));
        k.set_comment("me@pc");
        if let Some(p) = pass {
            k = k.encrypt(&mut rand_core(), p).unwrap();
        }
        let path = dir.join(name);
        std::fs::write(&path, k.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
        path
    }

    /// Salt for a throwaway test key; needs no real randomness.
    struct Counter(u64);

    impl rand_core::TryRng for Counter {
        type Error = std::convert::Infallible;
        fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
            Ok(self.try_next_u64()? as u32)
        }
        fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            Ok(self.0)
        }
        fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
            for b in dst {
                *b = self.try_next_u64()? as u8;
            }
            Ok(())
        }
    }

    impl rand_core::TryCryptoRng for Counter {}

    fn rand_core() -> Counter {
        Counter(1)
    }

    #[test]
    fn scan_and_load_keys() {
        let dir = std::env::temp_dir().join(format!("align-gui-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let plain = write_key(&dir, "id_plain", None);
        let locked = write_key(&dir, "id_locked", Some("pw"));
        std::fs::write(dir.join("id_plain.pub"), "ssh-ed25519 AAAA x").unwrap();
        let public = PrivateKey::from(Ed25519Keypair::from_seed(&[7u8; 32])).public_key().clone();
        let mut public = public;
        public.set_comment("me@pc");
        std::fs::write(dir.join("id_locked.pub"), public.to_openssh().unwrap()).unwrap();
        std::fs::write(dir.join("known_hosts"), "nothing").unwrap();
        let found = scan_keys(&dir);
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|k| k.supported && k.comment == "me@pc" && k.fingerprint.starts_with("SHA256:")), "{found:?}");
        assert!(found.iter().any(|k| k.encrypted));
        assert!(load_key(&plain, "").is_ok());
        assert_eq!(load_key(&locked, "").unwrap_err(), ConnectError::NeedsPassphrase);
        assert_eq!(load_key(&locked, "bad").unwrap_err(), ConnectError::WrongPassphrase);
        assert!(load_key(&locked, "pw").is_ok());
        assert_eq!(inspect_key(&dir.join("known_hosts")).unwrap_err(), ConnectError::NotPrivateKey);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against a running agent: ALIGN_E2E_HOST, ALIGN_E2E_PORT and ALIGN_E2E_KEY (an
    /// unencrypted admin key). `cargo test -- --ignored live_agent`
    #[tokio::test]
    #[ignore]
    async fn live_agent() {
        let host = std::env::var("ALIGN_E2E_HOST").unwrap();
        let port: u16 = std::env::var("ALIGN_E2E_PORT").unwrap().parse().unwrap();
        let key_path = PathBuf::from(std::env::var("ALIGN_E2E_KEY").unwrap());
        let opts = |known: Option<String>| ConnectOptions {
            host: host.clone(),
            port,
            key: load_key(&key_path, "").unwrap(),
            known_fingerprint: known,
        };
        let Err(ConnectError::UnknownHost { fingerprint: fp }) = Client::connect(opts(None)).await else {
            panic!("first connection must ask for trust");
        };
        let bad = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string();
        assert!(matches!(
            Client::connect(opts(Some(bad))).await,
            Err(ConnectError::HostKeyChanged { actual, .. }) if actual == fp
        ));
        let c = Client::connect(opts(Some(fp))).await.unwrap();
        let h = c.handle();
        assert!(h.call_json("instance_list", serde_json::json!({})).await.unwrap().is_array());
        let info = h.call_json("server_info", serde_json::json!({})).await.unwrap();
        assert!(info["version"].is_string() && info["java_runtimes"].is_array());
        assert_eq!(info["version"], c.version.as_str());
        println!("identity {}", c.identity);
        c.close().await;
    }

    #[test]
    fn explains_refused() {
        assert!(explain("Connection refused (os error 10061)").contains("ALIGN_SSH_LISTEN"));
        assert!(explain("無法連線，因為目標電腦拒絕連線。 (os error 10061)").contains("ALIGN_SSH_LISTEN"));
        assert!(explain("x (os error 10060)").contains("no answer"));
        assert_eq!(explain("other"), "other");
    }
}
