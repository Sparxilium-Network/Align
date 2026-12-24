//! Instance registry, lifecycle (create / init / start / stop / delete) and locking.

mod download;
mod files;
mod pending;
mod plugins;
mod process;
mod properties;
mod snapshots;
mod stats;
mod world;

pub use download::Downloads;
pub use world::Dimension;

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use process::{ProcHandle, SpawnSpec};

use crate::{
    config::{Config, DataPaths},
    jars::{
        fill::{self, Fill},
        jarinfo,
        java::{self as javas, Javas},
        store::{CoreJars, Uploads},
    },
    text::{props, redact::Redactor},
    util::{self, validate_name},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceMeta {
    pub name: String,
    /// Stored core jar (jars/), or empty when `local_jar` is used.
    #[serde(default)]
    pub core_jar: String,
    /// Core jar inside the instance folder (imported servers keep their own jar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_jar: Option<String>,
    pub memory: String,
    /// More JVM options, separated by spaces.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub jvm_args: String,
    pub autostart: bool,
    pub java: String,
    pub initialized: bool,
    pub created_at: String,
    pub created_by: String,
    /// Paper/Folia server or Velocity proxy (decided by the core jar).
    #[serde(default)]
    pub kind: Kind,
    /// Moved in from an existing server folder (`align import`).
    #[serde(default)]
    pub imported: bool,
}

impl InstanceMeta {
    /// What the core jar is, for listings: the stored name or `local:<file>`.
    pub fn core_label(&self) -> String {
        match &self.local_jar {
            Some(j) => format!("local:{j}"),
            None => self.core_jar.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Paper or Folia game server.
    #[default]
    Server,
    /// Velocity proxy.
    Velocity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Created but never started.
    Created,
    Stopped,
    Starting,
    Running,
    Stopping,
}

struct Runtime {
    status: Status,
    proc: Option<Arc<ProcHandle>>,
    generation: u64,
    last_exit: Option<String>,
    /// What the running server loaded (see `pending`).
    baseline: Option<pending::Baseline>,
}

#[derive(Debug, Clone)]
struct BusyInfo {
    agent: String,
    op: String,
    since: String,
}

pub struct Instance {
    pub name: String,
    meta: Mutex<InstanceMeta>,
    rt: Mutex<Runtime>,
    busy: Mutex<Option<BusyInfo>>,
    /// Asks the operation in progress to give up a boot; reset when the next one starts.
    halt: tokio::sync::watch::Sender<Halt>,
}

/// How a boot in progress should end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Halt {
    No,
    /// Like a normal stop: `stop` on the console, killed after the stop timeout.
    Stop,
    Kill,
}

/// Held while a state-changing operation runs on an instance.
pub struct BusyGuard {
    inst: Arc<Instance>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        *self.inst.busy.lock().unwrap() = None;
    }
}

impl Instance {
    fn new(meta: InstanceMeta) -> Self {
        let status = if meta.initialized {
            Status::Stopped
        } else {
            Status::Created
        };
        Self {
            name: meta.name.clone(),
            meta: Mutex::new(meta),
            rt: Mutex::new(Runtime {
                status,
                proc: None,
                generation: 0,
                last_exit: None,
                baseline: None,
            }),
            busy: Mutex::new(None),
            halt: tokio::sync::watch::Sender::new(Halt::No),
        }
    }

    pub fn meta(&self) -> InstanceMeta {
        self.meta.lock().unwrap().clone()
    }

    pub fn status(&self) -> Status {
        self.rt.lock().unwrap().status
    }

    fn set_status(&self, s: Status) {
        self.rt.lock().unwrap().status = s;
    }

    fn idle_status(&self) -> Status {
        if self.meta.lock().unwrap().initialized {
            Status::Stopped
        } else {
            Status::Created
        }
    }

    fn proc(&self) -> Option<Arc<ProcHandle>> {
        self.rt.lock().unwrap().proc.clone()
    }

    pub fn acquire(self: &Arc<Self>, agent: &str, op: &str) -> Result<BusyGuard> {
        let mut b = self.busy.lock().unwrap();
        if let Some(cur) = b.as_ref() {
            bail!(
                "instance '{}' is busy: '{}' requested by agent '{}' is in progress since {}. Try again after it finishes.",
                self.name,
                cur.op,
                cur.agent,
                cur.since
            );
        }
        self.halt.send_replace(Halt::No);
        *b = Some(BusyInfo {
            agent: agent.to_string(),
            op: op.to_string(),
            since: util::now_rfc3339(),
        });
        Ok(BusyGuard { inst: self.clone() })
    }

    fn busy_info(&self) -> Option<String> {
        self.busy
            .lock()
            .unwrap()
            .as_ref()
            .map(|b| format!("{} by {} since {}", b.op, b.agent, b.since))
    }
}

#[derive(Debug, Serialize)]
pub struct BootReport {
    pub ok: bool,
    pub status: Status,
    pub seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub error_count: usize,
    pub warning_count: usize,
    /// First error entries seen while booting (stack traces shortened).
    pub errors: Vec<String>,
    /// Last console lines, included only on failure.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub console_tail: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct StopReport {
    pub was_running: bool,
    pub forced_kill: bool,
    pub seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<String>,
}

/// Size and modification time of a jar.
type JarStamp = (u64, Option<std::time::SystemTime>);

#[derive(Debug, Serialize)]
pub struct InstanceSummary {
    pub name: String,
    /// "server" (Paper/Folia) or "velocity" (proxy).
    pub kind: Kind,
    /// "paper", "folia" or "velocity", read from the core jar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software: Option<String>,
    /// Minecraft version of the core jar; for Velocity the proxy version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software_version: Option<String>,
    pub status: Status,
    pub core_jar: String,
    /// Read from server.properties / velocity.toml (the operator manages it).
    pub game_port: Option<u16>,
    pub memory: String,
    pub jvm_args: String,
    pub autostart: bool,
    pub java: String,
    pub imported: bool,
    pub online_players: Option<u32>,
    pub plugins: Vec<plugins::InstalledPlugin>,
    /// Changes made since the start that need a restart to take effect.
    pub pending: Vec<pending::Pending>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub busy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_exit: Option<String>,
}

/// A jar an instance can be switched to.
#[derive(Debug, Serialize)]
pub struct JarChoice {
    /// For instance_update: the name of a stored core jar, or "local:<file>" in the instance folder.
    pub core_jar: String,
    /// "paper", "folia" or "velocity" and its version; absent when the jar is none of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub software_version: Option<String>,
    /// Java version it would get with "auto".
    pub java: String,
}

/// Changes to an instance; `None` = stays as it is.
#[derive(Debug, Default)]
pub struct Update<'a> {
    pub memory: Option<&'a str>,
    pub jvm_args: Option<&'a str>,
    pub autostart: Option<bool>,
    pub core_jar: Option<&'a str>,
    pub java: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct CoreDownloadReport {
    pub core_jar: crate::jars::store::CoreJar,
    pub build: fill::Build,
    /// The same file was already stored under this name.
    pub already_present: bool,
    /// Java feature version instance_create will pick for this core ("auto").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub java: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct CreateReport {
    #[serde(flatten)]
    pub instance: InstanceSummary,
    pub note: String,
}

pub struct Manager {
    pub cfg: Config,
    pub paths: DataPaths,
    pub jars: CoreJars,
    pub uploads: Uploads,
    pub downloads: Downloads,
    pub redactor: Redactor,
    /// Java runtimes: built in, or downloaded from Adoptium on first use.
    pub java: Javas,
    /// Paper / Folia / Velocity jars from PaperMC.
    pub fill: Fill,
    instances: RwLock<BTreeMap<String, Arc<Instance>>>,
    /// Serialises server boots so only one instance starts at a time.
    boot_queue: tokio::sync::Mutex<()>,
    /// The agent is shutting down: no server may start any more. Held while one is spawned, so
    /// that `shutdown_all` sees every process.
    closing: Mutex<bool>,
    /// Serialises create/delete/adopt (names).
    registry_lock: tokio::sync::Mutex<()>,
    /// Recent player counts (Server List Ping), keyed by instance.
    status_cache: Mutex<HashMap<String, (Instant, Option<u32>)>>,
    /// Core jar platform and version by path, re-read when the file's size or mtime changes.
    jar_cache: Mutex<HashMap<PathBuf, (JarStamp, Option<jarinfo::ServerJar>)>>,
    /// SHA-512 of installed plugin jars by path, with the size and mtime it was made from.
    plugin_hashes: Mutex<HashMap<PathBuf, (JarStamp, String)>>,
}

/// How long a player count is reused; the GUI polls every few seconds.
const STATUS_CACHE_TTL: Duration = Duration::from_secs(10);

static MEMORY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([1-9][0-9]{0,5})([MG])$").unwrap());

/// JVM options as typed or pasted: one space between them. The heap size has its own setting, and
/// what makes the JVM run something else than the core jar is refused.
fn normalize_jvm_args(s: &str) -> Result<String> {
    let args: Vec<&str> = s.split_whitespace().collect();
    for a in &args {
        let name = a.split(['=', ':']).next().unwrap_or(a);
        if !a.starts_with('-') || a.contains(['"', '\'']) {
            bail!("'{a}' is not a JVM option: each starts with '-', without quotes or spaces inside");
        }
        if a.starts_with("-Xmx") {
            bail!("leave out '{a}': the memory setting decides the maximum heap");
        }
        if ["-jar", "-cp", "-classpath", "--class-path", "-m", "--module", "-version", "--version", "-help", "--help", "-h", "-?"].contains(&name) {
            bail!("leave out '{a}': Align starts the core jar itself");
        }
    }
    let joined = args.join(" ");
    if joined.len() > 4096 {
        bail!("the JVM options are too long (at most 4096 characters)");
    }
    Ok(joined)
}

pub fn normalize_memory(m: &str) -> Result<String> {
    let up = m.trim().to_ascii_uppercase();
    let up = up.trim_end_matches('B').to_string();
    let c = MEMORY_RE
        .captures(&up)
        .with_context(|| format!("invalid memory '{m}': use e.g. 2G or 1536M"))?;
    let n: u64 = c[1].parse()?;
    let mb = if &c[2] == "G" { n * 1024 } else { n };
    if mb < 512 {
        bail!("memory must be at least 512M");
    }
    Ok(up)
}

impl Manager {
    pub fn new(cfg: Config, redactor: Redactor) -> Result<Arc<Self>> {
        let paths = cfg.paths();
        paths.ensure()?;
        let mgr = Self {
            jars: CoreJars::new(paths.jars_dir()),
            uploads: Uploads::new(paths.uploads_dir()),
            downloads: Downloads::new(paths.downloads_dir()),
            java: Javas::new(cfg.javas.clone(), paths.java_dir())?,
            fill: Fill::new()?,
            paths,
            cfg,
            redactor,
            instances: RwLock::new(BTreeMap::new()),
            boot_queue: tokio::sync::Mutex::new(()),
            closing: Mutex::new(false),
            registry_lock: tokio::sync::Mutex::new(()),
            status_cache: Mutex::new(HashMap::new()),
            jar_cache: Mutex::new(HashMap::new()),
            plugin_hashes: Mutex::new(HashMap::new()),
        };
        mgr.rescan();
        Ok(Arc::new(mgr))
    }

    /// Download a Paper, Folia or Velocity build from PaperMC and store it as a core jar.
    pub async fn download_core(
        &self,
        project: &str,
        version: Option<&str>,
        build: Option<u32>,
        allow_unstable: bool,
        name: Option<&str>,
        agent: &str,
    ) -> Result<CoreDownloadReport> {
        let b = self.fill.resolve(project, version, build, allow_unstable).await?;
        let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(n) => n.to_string(),
            None => fill::default_name(&b),
        };
        validate_name("core jar", &name)?;
        let java = if project == "velocity" { None } else { javas::feature_for_minecraft(&b.version) };
        if self.jars.exists(&name) {
            let same = self.jars.list().into_iter().find(|j| j.name == name).filter(|j| j.sha256 == b.sha256);
            return match same {
                Some(core_jar) => Ok(CoreDownloadReport { core_jar, build: b, already_present: true, java }),
                None => bail!("core jar '{name}' already exists with other content; choose another name"),
            };
        }
        let id = self.uploads.new_id();
        let tmp = self.uploads.temp_path(&id);
        let result = async {
            self.fill.download(&b, &tmp, self.cfg.max_upload_bytes).await?;
            let info = jarinfo::server_jar_info(&tmp).context("the downloaded file is not a Paper, Folia or Velocity jar")?;
            if info.loader != project {
                bail!("the downloaded jar is {}, not {project}", info.loader);
            }
            let up = crate::jars::store::UploadMeta {
                upload_id: id.clone(),
                filename: b.file.clone(),
                size: b.size,
                sha256: b.sha256.clone(),
                uploaded_by: agent.to_string(),
                uploaded_at: util::now_rfc3339(),
            };
            self.jars.import(&name, &tmp, &up, agent)
        }
        .await;
        let _ = std::fs::remove_file(&tmp);
        Ok(CoreDownloadReport { core_jar: result?, build: b, already_present: false, java })
    }

    /// The Java to use: as requested, or for "auto"/none the one the core's Minecraft version
    /// needs (Velocity and unknown versions: the default).
    fn pick_java(&self, requested: Option<&str>, server: Option<&jarinfo::ServerJar>) -> String {
        match requested.map(str::trim) {
            Some(l) if !l.is_empty() && !l.eq_ignore_ascii_case("auto") => l.to_string(),
            _ => server
                .filter(|s| !s.is_velocity())
                .and_then(|s| javas::feature_for_minecraft(&s.game_version))
                .map(|f| f.to_string())
                .filter(|l| self.java.check_label(l).is_ok())
                .unwrap_or_else(|| self.cfg.default_java.clone()),
        }
    }

    fn meta_path(&self, name: &str) -> PathBuf {
        self.paths.meta_dir().join(format!("{name}.json"))
    }

    /// Load metadata files not loaded yet. Called at start and on every listing, so an
    /// instance adopted by `align-agent adopt` (run beside the service) shows up by itself.
    pub fn rescan(&self) {
        let Ok(rd) = std::fs::read_dir(self.paths.meta_dir()) else {
            return;
        };
        let mut added = 0;
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "json") {
                continue;
            }
            let Some(stem) = p.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if self.instances.read().unwrap().contains_key(stem) {
                continue;
            }
            match std::fs::read(&p)
                .map_err(anyhow::Error::from)
                .and_then(|b| Ok(serde_json::from_slice::<InstanceMeta>(&b)?))
            {
                Ok(mut m) => {
                    if m.name != stem {
                        tracing::error!("skipping {}: name '{}' does not match the file name", p.display(), m.name);
                        continue;
                    }
                    if !m.initialized && self.paths.instance_dir(&m.name).join("logs").is_dir() {
                        m.initialized = true;
                        if let Err(err) = self.save_meta(&m) {
                            tracing::warn!("{}: could not mark as initialized: {err:#}", m.name);
                        }
                    }
                    self.instances.write().unwrap().entry(m.name.clone()).or_insert_with(|| Arc::new(Instance::new(m)));
                    added += 1;
                }
                Err(err) => tracing::error!("skipping {}: {err:#}", p.display()),
            }
        }
        if added > 0 {
            tracing::info!("loaded {added} instance(s)");
        }
    }

    fn save_meta(&self, m: &InstanceMeta) -> Result<()> {
        util::write_private(&self.meta_path(&m.name), &serde_json::to_vec_pretty(m)?)
    }

    /// After the first successful boot: the instance is no longer "created" once it stops.
    fn mark_initialized(&self, inst: &Instance) {
        let mut m = inst.meta();
        if m.initialized {
            return;
        }
        m.initialized = true;
        match self.save_meta(&m) {
            Ok(()) => *inst.meta.lock().unwrap() = m,
            Err(err) => tracing::warn!("{}: could not mark as initialized: {err:#}", inst.name),
        }
    }

    pub fn get(&self, name: &str) -> Result<Arc<Instance>> {
        if let Some(i) = self.instances.read().unwrap().get(name).cloned() {
            return Ok(i);
        }
        self.rescan();
        self.instances
            .read()
            .unwrap()
            .get(name)
            .cloned()
            .with_context(|| format!("instance '{name}' not found"))
    }

    /// Folder of an instance: `instances/<name>/`.
    pub fn dir(&self, name: &str) -> PathBuf {
        self.paths.instance_dir(name)
    }

    /// Subfolder of an instance that its file tools must not reach. Align keeps every
    /// instance in its own folder, so there is none; kept for the shared file helpers.
    pub fn hidden_dir(&self, _inst: &Instance) -> Option<PathBuf> {
        None
    }

    /// The core jar a start uses.
    fn jar_path(&self, m: &InstanceMeta) -> Result<PathBuf> {
        match &m.local_jar {
            Some(j) => {
                let dir = self.dir(&m.name);
                let p = crate::fsguard::resolve(&dir, j)?;
                if !p.is_file() {
                    bail!("core jar '{j}' is missing from the instance folder");
                }
                Ok(p)
            }
            None => {
                let p = self.jars.path(&m.core_jar);
                if !p.exists() {
                    bail!("core jar '{}' is missing", m.core_jar);
                }
                Ok(p)
            }
        }
    }

    fn require_server(inst: &Instance, what: &str) -> Result<()> {
        if inst.meta().kind == Kind::Velocity {
            bail!(
                "'{}' is a Velocity proxy: {what} only applies to Paper/Folia servers (edit velocity.toml instead)",
                inst.name
            );
        }
        Ok(())
    }

    /// Whether `name` is a Velocity proxy (decides which descriptor of a multi-platform
    /// plugin jar applies).
    fn is_proxy(&self, name: &str) -> bool {
        self.instances.read().unwrap().get(name).is_some_and(|i| i.meta().kind == Kind::Velocity)
    }

    pub fn all(&self) -> Vec<Arc<Instance>> {
        self.instances.read().unwrap().values().cloned().collect()
    }

    // ---------------------------------------------------------------- listing

    /// Where the server listens, as the operator configured it: (host to ping, port).
    fn listen_addr(&self, m: &InstanceMeta) -> Option<(String, u16)> {
        let dir = self.dir(&m.name);
        match m.kind {
            Kind::Server => {
                let text = props::PropsFile::read(&dir.join("server.properties")).ok().map(|f| f.text);
                let get = |k: &str| text.as_deref().and_then(|t| props::get(t, k)).map(|v| properties::unescape(&v).trim().to_string());
                let port = get("server-port").and_then(|p| p.parse().ok()).unwrap_or(25565);
                let ip = get("server-ip").filter(|i| !i.is_empty() && i != "0.0.0.0").unwrap_or_else(|| "127.0.0.1".into());
                Some((ip, port))
            }
            Kind::Velocity => {
                let text = std::fs::read_to_string(dir.join("velocity.toml")).ok()?;
                let doc: toml_edit::DocumentMut = text.parse().ok()?;
                let bind = doc.get("bind")?.as_str()?.to_string();
                let (host, port) = bind.rsplit_once(':')?;
                let host = host.trim_start_matches('[').trim_end_matches(']');
                let host = if host.is_empty() || host == "0.0.0.0" || host == "::" { "127.0.0.1" } else { host };
                Some((host.to_string(), port.parse().ok()?))
            }
        }
    }

    async fn online_players(&self, inst: &Instance) -> Option<u32> {
        if inst.status() != Status::Running {
            return None;
        }
        if let Some((at, n)) = self.status_cache.lock().unwrap().get(&inst.name)
            && at.elapsed() < STATUS_CACHE_TTL
        {
            return *n;
        }
        let m = inst.meta();
        let n = match self.listen_addr(&m) {
            Some((host, port)) => crate::slp::online_players(&host, port).await,
            None => None,
        };
        let mut c = self.status_cache.lock().unwrap();
        c.retain(|_, (at, _)| at.elapsed() < STATUS_CACHE_TTL);
        c.insert(inst.name.clone(), (Instant::now(), n));
        n
    }

    /// Platform and version of the instance's core jar (cached: lists are polled every few seconds).
    fn software(&self, m: &InstanceMeta) -> Option<jarinfo::ServerJar> {
        let path = self.jar_path(m).ok()?;
        let md = std::fs::metadata(&path).ok()?;
        let stamp = (md.len(), md.modified().ok());
        if let Some((s, info)) = self.jar_cache.lock().unwrap().get(&path)
            && *s == stamp
        {
            return info.clone();
        }
        let info = jarinfo::server_jar_info(&path);
        self.jar_cache.lock().unwrap().insert(path, (stamp, info.clone()));
        info
    }

    pub async fn summary(&self, inst: &Arc<Instance>) -> InstanceSummary {
        let m = inst.meta();
        let (software, software_version) = self.software(&m).map(|j| (j.loader, j.game_version)).unzip();
        let (status, last_exit) = {
            let rt = inst.rt.lock().unwrap();
            (rt.status, rt.last_exit.clone())
        };
        InstanceSummary {
            name: m.name.clone(),
            kind: m.kind,
            software,
            software_version,
            status,
            core_jar: m.core_label(),
            game_port: self.listen_addr(&m).map(|(_, p)| p),
            memory: m.memory.clone(),
            jvm_args: m.jvm_args.clone(),
            autostart: m.autostart,
            java: m.java.clone(),
            imported: m.imported,
            online_players: self.online_players(inst).await,
            plugins: self.installed_plugins(&m.name),
            pending: self.pending(inst),
            busy: inst.busy_info(),
            last_exit,
        }
    }

    pub async fn list(&self) -> Vec<InstanceSummary> {
        self.rescan();
        let mut out = Vec::new();
        for i in self.all() {
            out.push(self.summary(&i).await);
        }
        out
    }

    // ---------------------------------------------------------------- create / adopt

    fn require_eula(&self) -> Result<()> {
        if !self.cfg.eula_accepted {
            bail!(
                "the operator has not accepted the Minecraft EULA (https://aka.ms/MinecraftEULA) for this agent. \
                 Run setup.sh on the host (or set ALIGN_EULA_ACCEPTED=true after agreeing) and restart the agent."
            );
        }
        Ok(())
    }

    fn eula_text(&self, agent: &str, at: &str) -> String {
        format!(
            "# EULA (https://aka.ms/MinecraftEULA) accepted by the operator during setup ({}).\n# Instance created by '{agent}' at {at}\neula=true\n",
            self.cfg.eula_accepted_at
        )
    }

    /// New instance from a stored core jar. Nothing is managed afterwards: the port written
    /// here is only a starting value the operator may change at any time.
    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        &self,
        agent: &str,
        name: &str,
        core_jar: &str,
        memory: &str,
        autostart: bool,
        port: Option<u16>,
        java: Option<&str>,
    ) -> Result<CreateReport> {
        validate_name("instance", name)?;
        self.require_eula()?;
        let memory = normalize_memory(memory)?;
        if !self.jars.exists(core_jar) {
            bail!("core jar '{core_jar}' not found; see core_jar_list / core_jar_download");
        }
        let server = jarinfo::server_jar_info(&self.jars.path(core_jar));
        let kind = if server.as_ref().is_some_and(jarinfo::ServerJar::is_velocity) {
            Kind::Velocity
        } else {
            Kind::Server
        };
        // Before anything is written: a failed Java download leaves no half-made instance.
        let java = self.pick_java(java, server.as_ref());
        let java_install = self.java.ensure(&java, agent).await?;

        let _g = self.registry_lock.lock().await;
        self.rescan();
        if self.instances.read().unwrap().contains_key(name) || self.paths.instance_dir(name).exists() {
            bail!("an instance named '{name}' already exists");
        }
        let meta = InstanceMeta {
            name: name.to_string(),
            core_jar: core_jar.to_string(),
            local_jar: None,
            memory,
            jvm_args: String::new(),
            autostart,
            java: java.clone(),
            initialized: false,
            created_at: util::now_rfc3339(),
            created_by: agent.to_string(),
            kind,
            imported: false,
        };

        let dir = self.dir(name);
        let res: Result<()> = (|| {
            std::fs::create_dir_all(dir.join("plugins"))?;
            match kind {
                Kind::Server => {
                    std::fs::write(dir.join("eula.txt"), self.eula_text(agent, &meta.created_at))?;
                    let mut base = format!("#Minecraft server properties\nmotd={name}\n");
                    if let Some(p) = port {
                        base.push_str(&format!("server-port={p}\n"));
                    }
                    std::fs::write(dir.join("server.properties"), base)?;
                }
                Kind::Velocity => {
                    if let Some(p) = port {
                        let toml = jarinfo::velocity_default_config(&self.jars.path(core_jar))?;
                        let mut doc: toml_edit::DocumentMut = toml.parse().context("parse Velocity's default config")?;
                        doc["bind"] = toml_edit::value(format!("0.0.0.0:{p}"));
                        std::fs::write(dir.join("velocity.toml"), doc.to_string())?;
                    }
                }
            }
            self.save_meta(&meta)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::remove_file(self.meta_path(name));
            return Err(e);
        }
        let inst = Arc::new(Instance::new(meta));
        self.instances.write().unwrap().insert(name.to_string(), inst.clone());
        let mut note = match (kind, port) {
            (Kind::Server, Some(p)) => format!("server.properties starts with server-port={p}; everything else is Paper's default."),
            (Kind::Server, None) => "No port was given: the server uses Paper's default 25565. Edit server.properties before the first start if another server already uses it.".to_string(),
            (Kind::Velocity, Some(p)) => format!("velocity.toml written with bind 0.0.0.0:{p}; configure [servers] and forwarding yourself."),
            (Kind::Velocity, None) => "Velocity writes its default velocity.toml (port 25565) on the first start.".to_string(),
        };
        if let Some(rel) = &java_install.release {
            note.push_str(&format!(" Java {java} ({rel}) was downloaded from Adoptium and verified."));
        }
        Ok(CreateReport { instance: self.summary(&inst).await, note })
    }

    /// Register a server folder already moved into `instances/<name>/` (by `align import` on
    /// the host). The core jar is found in the folder unless `jar` names it.
    pub async fn adopt(&self, name: &str, jar: Option<&str>, memory: &str, java: Option<&str>) -> Result<InstanceMeta> {
        validate_name("instance", name)?;
        let memory = normalize_memory(memory)?;
        let dir = self.paths.instance_dir(name);
        if !dir.is_dir() {
            bail!("{} does not exist; move the server folder there first", dir.display());
        }
        if self.meta_path(name).exists() {
            bail!("instance '{name}' is already registered");
        }
        let (rel, info) = match jar {
            Some(j) => {
                let p = crate::fsguard::resolve(&dir, j)?;
                let info = jarinfo::server_jar_info(&p)
                    .with_context(|| format!("'{j}' is not a Paper, Folia or Velocity jar"))?;
                (j.to_string(), info)
            }
            None => {
                let mut found = Vec::new();
                for e in std::fs::read_dir(&dir)?.flatten() {
                    let p = e.path();
                    if p.extension().is_some_and(|x| x == "jar")
                        && p.is_file()
                        && let Some(info) = jarinfo::server_jar_info(&p)
                    {
                        found.push((e.file_name().to_string_lossy().to_string(), info));
                    }
                }
                match found.len() {
                    1 => found.pop().unwrap(),
                    0 => bail!("no Paper, Folia or Velocity jar in {}; pass --jar <file>", dir.display()),
                    _ => bail!(
                        "several server jars in {}: {}; pass --jar <file>",
                        dir.display(),
                        found.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
                    ),
                }
            }
        };
        let kind = if info.is_velocity() { Kind::Velocity } else { Kind::Server };
        let java = self.pick_java(java, Some(&info));
        self.java.ensure(&java, "host:align import").await?;
        let meta = InstanceMeta {
            name: name.to_string(),
            core_jar: String::new(),
            local_jar: Some(rel),
            memory,
            jvm_args: String::new(),
            autostart: false,
            java,
            initialized: dir.join("logs").is_dir(),
            created_at: util::now_rfc3339(),
            created_by: "host:align import".to_string(),
            kind,
            imported: true,
        };
        self.save_meta(&meta)?;
        Ok(meta)
    }

    // ---------------------------------------------------------------- update / delete

    /// Every stored core jar, then the jars lying in the instance folder itself. Unknown jars are
    /// listed too: which one fits is the user's decision.
    pub fn jar_choices(&self, inst: &Instance) -> Vec<JarChoice> {
        let mut m = inst.meta();
        let mut names: Vec<(String, Option<String>)> = self.jars.list().into_iter().map(|j| (j.name, None)).collect();
        let mut local: Vec<String> = std::fs::read_dir(self.dir(&m.name))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.to_ascii_lowercase().ends_with(".jar"))
            .collect();
        // The jar in use may lie deeper in the folder.
        local.extend(m.local_jar.take().filter(|j| !local.contains(j)));
        local.sort();
        names.extend(local.into_iter().map(|j| (String::new(), Some(j))));
        let mut out = Vec::new();
        for (name, file) in names {
            (m.core_jar, m.local_jar) = (name, file);
            let server = self.software(&m);
            out.push(JarChoice {
                core_jar: m.core_label(),
                java: self.pick_java(None, server.as_ref()),
                software: server.as_ref().map(|s| s.loader.clone()),
                software_version: server.map(|s| s.game_version),
            });
        }
        out
    }

    pub async fn update(&self, inst: &Arc<Instance>, u: Update<'_>, agent: &str) -> Result<InstanceSummary> {
        let needs_stop = u.memory.is_some() || u.jvm_args.is_some() || u.core_jar.is_some() || u.java.is_some();
        if needs_stop && inst.proc().is_some() {
            bail!(
                "instance '{}' is {:?}; stop it before changing memory, JVM options, core jar or java",
                inst.name,
                inst.status()
            );
        }
        let mut m = inst.meta();
        if let Some(mem) = u.memory {
            m.memory = normalize_memory(mem)?;
        }
        if let Some(args) = u.jvm_args {
            m.jvm_args = normalize_jvm_args(args)?;
        }
        if let Some(j) = u.core_jar {
            // Whether the jar suits the world, the plugins and the config is not checked: the GUI
            // warns, the user decides.
            match j.strip_prefix("local:") {
                Some(file) => {
                    if !file.to_ascii_lowercase().ends_with(".jar") {
                        bail!("'{file}' is not a jar");
                    }
                    (m.core_jar, m.local_jar) = (String::new(), Some(file.to_string()));
                }
                None if self.jars.exists(j) => (m.core_jar, m.local_jar) = (j.to_string(), None),
                None => bail!("core jar '{j}' not found"),
            }
            let server = jarinfo::server_jar_info(&self.jar_path(&m)?);
            m.kind = if server.is_some_and(|s| s.is_velocity()) { Kind::Velocity } else { Kind::Server };
        }
        if let Some(a) = u.autostart {
            m.autostart = a;
        }
        if let Some(j) = u.java {
            let server = self.jar_path(&m).ok().and_then(|p| jarinfo::server_jar_info(&p));
            let label = self.pick_java(Some(j), server.as_ref());
            self.java.ensure(&label, agent).await?;
            m.java = label;
        }
        let eula = self.dir(&m.name).join("eula.txt");
        if m.kind == Kind::Server && inst.meta().kind == Kind::Velocity && !eula.exists() {
            // A proxy has none, and the server would not start without it.
            self.require_eula()?;
            std::fs::write(eula, self.eula_text(agent, &util::now_rfc3339()))?;
        }
        self.save_meta(&m)?;
        *inst.meta.lock().unwrap() = m;
        Ok(self.summary(inst).await)
    }

    pub async fn delete(&self, inst: &Arc<Instance>) -> Result<String> {
        let _g = self.registry_lock.lock().await;
        let stop = if inst.proc().is_some() {
            Some(self.stop_locked(inst).await)
        } else {
            None
        };
        let m = inst.meta();
        let dir = self.dir(&m.name);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("remove {}", dir.display()))?;
        }
        let b = self.paths.backups_dir(&m.name);
        if b.exists() {
            std::fs::remove_dir_all(&b)?;
        }
        std::fs::remove_file(self.meta_path(&m.name))?;
        self.instances.write().unwrap().remove(&m.name);
        let mut msg = format!(
            "Instance '{}' was PERMANENTLY DELETED: its world, plugins, configs, logs and backups are gone and cannot be recovered.",
            m.name
        );
        if let Some(s) = stop {
            msg.push_str(&format!(
                " It was running and was shut down first{}.",
                if s.forced_kill { " (forced kill after timeout)" } else { "" }
            ));
        }
        Ok(msg)
    }

    // ---------------------------------------------------------------- start / stop

    /// Spawn the server and wait until it finishes booting. Caller holds the busy guard.
    async fn boot_locked(&self, inst: &Arc<Instance>) -> Result<BootReport> {
        if let Some(p) = inst.proc()
            && !p.has_exited()
        {
            bail!("instance '{}' is already {:?}", inst.name, inst.status());
        }
        inst.set_status(Status::Starting);
        let mut halt = inst.halt.subscribe();
        let queue = tokio::select! {
            biased;
            _ = halt.wait_for(|h| *h != Halt::No) => {
                inst.set_status(inst.idle_status());
                bail!("the start of '{}' was cancelled", inst.name);
            }
            q = self.boot_queue.lock() => q,
        };

        let m = inst.meta();
        let updates_plugins = self.has_update_folder(&m.name);
        let result = (|| -> Result<Arc<ProcHandle>> {
            let closing = self.closing.lock().unwrap();
            if *closing {
                bail!("the agent is shutting down; '{}' was not started", inst.name);
            }
            let java = &self.java.path(&m.java).with_context(|| {
                format!("java runtime '{}' is not installed; choose another with instance_update java", m.java)
            })?;
            let jar = self.jar_path(&m)?;
            let dir = self.dir(&m.name);
            let baseline = self.baseline(&m.name);
            let my_gen = {
                let mut rt = inst.rt.lock().unwrap();
                rt.generation += 1;
                rt.baseline = Some(baseline);
                rt.generation
            };
            let weak = Arc::downgrade(inst);
            let proc = ProcHandle::spawn(
                SpawnSpec {
                    java,
                    dir: &dir,
                    jar: &jar,
                    memory: &m.memory,
                    jvm_args: &m.jvm_args,
                    velocity: m.kind == Kind::Velocity,
                    env: Vec::new(),
                },
                move |desc| {
                    if let Some(inst) = weak.upgrade() {
                        let idle = inst.idle_status();
                        let mut rt = inst.rt.lock().unwrap();
                        if rt.generation == my_gen {
                            if rt.status == Status::Running {
                                tracing::warn!("instance '{}' exited unexpectedly: {desc}", inst.name);
                            }
                            rt.proc = None;
                            rt.status = idle;
                            rt.last_exit = Some(desc);
                        }
                    }
                },
            )?;
            inst.rt.lock().unwrap().proc = Some(proc.clone());
            Ok(proc)
        })();
        let proc = match result {
            Ok(p) => p,
            Err(e) => {
                inst.set_status(inst.idle_status());
                return Err(e);
            }
        };

        let timeout = self.cfg.boot_timeout;
        let outcome = tokio::select! {
            _ = proc.wait_ready() => None,
            d = proc.wait_exit() => Some(format!("server process ended during boot ({d})")),
            _ = halt.wait_for(|h| *h != Halt::No) => Some("stopped on request while booting".to_string()),
            _ = tokio::time::sleep(timeout) => Some(format!("server did not finish booting within {}s", timeout.as_secs())),
        };
        let mut failure = outcome;
        if failure.is_some() && !proc.has_exited() {
            inst.set_status(Status::Stopping);
            if *inst.halt.borrow() == Halt::Kill {
                proc.kill();
            }
            let (forced, _) = proc.stop(self.cfg.stop_timeout).await;
            // It may have ended just before the status was set.
            if inst.status() == Status::Stopping {
                inst.set_status(inst.idle_status());
            }
            if forced
                && let Some(f) = failure.as_mut()
            {
                f.push_str("; it was then force-killed");
            }
        }
        drop(queue);
        if failure.is_none() {
            self.mark_initialized(inst);
            self.settle_baseline(inst, updates_plugins);
            inst.set_status(Status::Running);
        }
        let (errors, error_count, warning_count) = proc.boot_summary(15);
        let ok = failure.is_none();
        Ok(BootReport {
            ok,
            status: inst.status(),
            seconds: (proc.started.elapsed().as_millis() as f64 / 1000.0),
            failure,
            error_count,
            warning_count,
            errors: errors.into_iter().map(|e| self.redactor.redact(&e)).collect(),
            console_tail: if ok {
                Vec::new()
            } else {
                proc.tail(40).into_iter().map(|l| self.redactor.redact(&l)).collect()
            },
        })
    }

    async fn stop_locked(&self, inst: &Arc<Instance>) -> StopReport {
        let Some(proc) = inst.proc() else {
            return StopReport {
                was_running: false,
                forced_kill: false,
                seconds: 0.0,
                exit: None,
            };
        };
        inst.set_status(Status::Stopping);
        let t = std::time::Instant::now();
        let (forced, desc) = proc.stop(self.cfg.stop_timeout).await;
        // on_exit normally resets this; make sure we never stay in Stopping.
        if inst.status() == Status::Stopping {
            inst.set_status(inst.idle_status());
        }
        StopReport {
            was_running: true,
            forced_kill: forced,
            seconds: t.elapsed().as_millis() as f64 / 1000.0,
            exit: Some(desc),
        }
    }

    pub async fn start(&self, inst: &Arc<Instance>) -> Result<BootReport> {
        self.boot_locked(inst).await
    }

    pub async fn stop(&self, inst: &Arc<Instance>) -> StopReport {
        self.stop_locked(inst).await
    }

    /// Stop an instance while another operation is starting or stopping it, which `acquire`
    /// would refuse. The operation then ends with a failed boot. `kill` ends the process at once,
    /// without saving.
    pub async fn interrupt(&self, inst: &Arc<Instance>, kill: bool) -> StopReport {
        let t = std::time::Instant::now();
        inst.halt.send_replace(if kill { Halt::Kill } else { Halt::Stop });
        let proc = inst.proc();
        if let Some(p) = &proc
            && kill
        {
            inst.set_status(Status::Stopping);
            p.kill();
            p.wait_exit().await;
            if inst.status() == Status::Stopping {
                inst.set_status(inst.idle_status());
            }
        }
        // The operation notices the request and stops the process itself.
        // Twice the timeout: `ProcHandle::stop` may wait for the boot and then for the stop.
        let limit = self.cfg.stop_timeout * 2 + Duration::from_secs(10);
        while matches!(inst.status(), Status::Starting | Status::Stopping) && t.elapsed() < limit {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        StopReport {
            was_running: proc.is_some(),
            forced_kill: proc.as_ref().is_some_and(|p| p.was_killed()),
            seconds: t.elapsed().as_millis() as f64 / 1000.0,
            exit: proc.and(inst.rt.lock().unwrap().last_exit.clone()),
        }
    }

    pub async fn restart(&self, inst: &Arc<Instance>) -> Result<(StopReport, BootReport)> {
        let s = self.stop_locked(inst).await;
        let b = self.boot_locked(inst).await?;
        Ok((s, b))
    }

    // ---------------------------------------------------------------- console

    /// Writes a command to the server's console input. The output appears in the log.
    pub async fn console(&self, inst: &Arc<Instance>, command: &str) -> Result<String> {
        let st = inst.status();
        if st != Status::Running {
            bail!("instance '{}' is not running (status: {st:?}); start it first", inst.name);
        }
        let cmd = command.trim().trim_start_matches('/');
        if cmd.is_empty() {
            bail!("command is empty");
        }
        // One command per call: a line break would let a second (blocked) command through.
        if cmd.chars().any(char::is_control) {
            bail!("command must be a single line without control characters");
        }
        let first = cmd.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        let blocked: &[&str] = match inst.meta().kind {
            Kind::Server => &["stop", "restart", "minecraft:stop"],
            Kind::Velocity => &["stop", "shutdown", "end", "velocity:shutdown"],
        };
        if blocked.contains(&first.as_str()) {
            bail!("use the stop / restart buttons instead of the '{first}' console command, so Align knows the server is stopping");
        }
        let proc = inst.proc().context("instance is not running")?;
        proc.send_line(cmd).await.map_err(|e| anyhow::anyhow!("console command failed: {e}"))?;
        Ok("sent to the server console; its output appears in the log".to_string())
    }

    // ---------------------------------------------------------------- autostart / shutdown

    pub async fn autostart_all(self: Arc<Self>) {
        for inst in self.all() {
            if !inst.meta().autostart {
                continue;
            }
            tokio::time::sleep(self.cfg.autostart_delay).await;
            if *self.closing.lock().unwrap() {
                return;
            }
            let Ok(_g) = inst.acquire("system:autostart", "autostart") else {
                continue;
            };
            match self.boot_locked(&inst).await {
                Ok(r) if r.ok => tracing::info!("autostarted '{}' in {:.1}s", inst.name, r.seconds),
                Ok(r) => tracing::error!("autostart of '{}' failed: {:?}", inst.name, r.failure),
                Err(e) => tracing::error!("autostart of '{}' failed: {e:#}", inst.name),
            }
        }
    }

    /// Gracefully stop every running server (used on container shutdown). None starts after this.
    pub async fn shutdown_all(&self) {
        *self.closing.lock().unwrap() = true;
        let procs: Vec<_> = self
            .all()
            .into_iter()
            .filter_map(|i| i.proc().map(|p| (i, p)))
            .collect();
        if procs.is_empty() {
            return;
        }
        tracing::info!("stopping {} running server(s)", procs.len());
        let grace = self.cfg.stop_timeout;
        futures::future::join_all(procs.into_iter().map(|(i, p)| async move {
            i.set_status(Status::Stopping);
            let (forced, d) = p.stop(grace).await;
            tracing::info!("'{}' stopped ({d}{})", i.name, if forced { ", forced" } else { "" });
        }))
        .await;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn memory() {
        assert_eq!(normalize_memory("2g").unwrap(), "2G");
        assert_eq!(normalize_memory("1536M").unwrap(), "1536M");
        assert_eq!(normalize_memory("2GB").unwrap(), "2G");
        assert!(normalize_memory("256M").is_err());
        assert!(normalize_memory("2T").is_err());
        assert!(normalize_memory("-Xmx2G").is_err());
    }

    pub(super) fn test_mgr(dir: &std::path::Path) -> Arc<Manager> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let cfg = Config {
            data_dir: dir.to_path_buf(),
            ssh_listen: "127.0.0.1:0".parse().unwrap(),
            admin_keys: dir.join("admin_keys"),
            javas: [("25".to_string(), PathBuf::from("java"))].into(),
            default_java: "25".into(),
            boot_timeout: Duration::from_secs(5),
            stop_timeout: Duration::from_secs(5),
            autostart_delay: Duration::from_secs(1),
            max_upload_bytes: 1 << 20,
            eula_accepted: true,
            eula_accepted_at: "test".into(),
        };
        Manager::new(cfg, Redactor::default()).unwrap()
    }

    /// A jar that jarinfo reads as Paper <version>.
    pub(super) fn fake_paper(path: &std::path::Path, version: &str) {
        use std::io::Write;
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("META-INF/versions.list", o).unwrap();
        writeln!(z, "abc\t{version}\tpaper-{version}.jar").unwrap();
        z.finish().unwrap();
    }

    /// A registered server that has never run.
    async fn lobby(dir: &std::path::Path) -> (Arc<Manager>, Arc<Instance>) {
        let mgr = test_mgr(dir);
        std::fs::create_dir_all(mgr.dir("lobby")).unwrap();
        fake_paper(&mgr.dir("lobby").join("server.jar"), "1.21.4");
        mgr.adopt("lobby", None, "2G", Some("25")).await.unwrap();
        let inst = mgr.get("lobby").unwrap();
        (mgr, inst)
    }

    #[tokio::test]
    async fn nothing_starts_during_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, inst) = lobby(dir.path()).await;
        mgr.shutdown_all().await;
        assert!(mgr.start(&inst).await.unwrap_err().to_string().contains("shutting down"));
        assert_eq!(inst.status(), Status::Created);
    }

    #[tokio::test]
    async fn a_waiting_start_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, inst) = lobby(dir.path()).await;
        let other_boot = mgr.boot_queue.lock().await;
        let start = tokio::spawn({
            let (mgr, inst) = (mgr.clone(), inst.clone());
            async move {
                let _g = inst.acquire("a", "instance_start")?;
                mgr.start(&inst).await
            }
        });
        while inst.status() != Status::Starting {
            tokio::task::yield_now().await;
        }
        let r = mgr.interrupt(&inst, false).await;
        assert!(!r.was_running && !r.forced_kill);
        assert!(start.await.unwrap().unwrap_err().to_string().contains("cancelled"));
        assert_eq!(inst.status(), Status::Created);
        drop(other_boot);
        // The request does not stick to the next operation.
        let _g = inst.acquire("a", "instance_start").unwrap();
        assert!(*inst.halt.borrow() == Halt::No);
    }

    #[tokio::test]
    async fn adopt_registers_a_moved_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_mgr(dir.path());
        assert!(mgr.adopt("lobby", None, "2G", Some("25")).await.is_err(), "folder must exist first");

        let inst_dir = mgr.dir("lobby");
        std::fs::create_dir_all(inst_dir.join("logs")).unwrap();
        fake_paper(&inst_dir.join("server.jar"), "1.21.4");
        std::fs::write(inst_dir.join("server.properties"), "server-port=25600\nserver-ip=\n").unwrap();

        let m = mgr.adopt("lobby", None, "4g", Some("25")).await.unwrap();
        assert_eq!(m.local_jar.as_deref(), Some("server.jar"));
        assert!(m.imported && m.initialized && m.memory == "4G");
        assert!(mgr.adopt("lobby", None, "2G", Some("25")).await.is_err(), "no double registration");

        // A second manager (the running agent) picks the new meta file up on listing.
        let other = test_mgr(dir.path());
        let list = other.list().await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].game_port, Some(25600));
        assert_eq!(list[0].core_jar, "local:server.jar");
        assert_eq!(list[0].software.as_deref(), Some("paper"));
        assert_eq!(list[0].software_version.as_deref(), Some("1.21.4"));
        assert!(other.jar_path(&m).unwrap().ends_with("lobby/server.jar"));
    }

    #[tokio::test]
    async fn adopt_needs_one_jar_or_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_mgr(dir.path());
        let d = mgr.dir("two");
        std::fs::create_dir_all(&d).unwrap();
        fake_paper(&d.join("a.jar"), "1.21.4");
        fake_paper(&d.join("b.jar"), "1.21.4");
        let e = mgr.adopt("two", None, "2G", Some("25")).await.unwrap_err();
        assert!(format!("{e:#}").contains("several server jars"), "{e:#}");
        assert!(mgr.adopt("two", Some("../x.jar"), "2G", Some("25")).await.is_err());
        mgr.adopt("two", Some("b.jar"), "2G", Some("25")).await.unwrap();
    }

    #[test]
    fn jvm_args_are_checked() {
        let ok = |s: &str| normalize_jvm_args(s).unwrap();
        assert_eq!(ok("  -XX:+UseG1GC \n -Xms1G  -Dx.y=a:b "), "-XX:+UseG1GC -Xms1G -Dx.y=a:b");
        assert_eq!(ok(" "), "");
        for bad in ["-Xmx4G", "-jar", "x.jar", "--nogui x", "-cp=/tmp", "-Da=\"b c\"", "--module=x", "@file"] {
            assert!(normalize_jvm_args(bad).is_err(), "{bad}");
        }
    }

    fn write_jar(p: &std::path::Path, files: &[(&str, &str)]) {
        use std::io::Write;
        let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
        for (name, text) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(text.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    #[tokio::test]
    async fn any_jar_can_be_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_mgr(dir.path());
        let d = mgr.dir("s");
        std::fs::create_dir_all(&d).unwrap();
        let velocity = [("META-INF/MANIFEST.MF", "Main-Class: com.velocitypowered.proxy.Velocity\nImplementation-Version: 4.3.1\n")];
        write_jar(&d.join("server.jar"), &[("META-INF/versions.list", "abc\t1.21.4\t1.21.4/paper-1.21.4.jar\n")]);
        write_jar(&d.join("proxy.jar"), &velocity);
        std::fs::write(d.join("odd.jar"), "not a zip").unwrap();
        mgr.adopt("s", Some("server.jar"), "2G", Some("25")).await.unwrap();
        mgr.rescan();
        let inst = mgr.get("s").unwrap();
        let list = mgr.jar_choices(&inst);
        let names: Vec<_> = list.iter().map(|c| (c.core_jar.as_str(), c.software.as_deref())).collect();
        assert_eq!(names, [("local:odd.jar", None), ("local:proxy.jar", Some("velocity")), ("local:server.jar", Some("paper"))]);
        for (jar, kind) in [("local:proxy.jar", Kind::Velocity), ("local:odd.jar", Kind::Server)] {
            mgr.update(&inst, Update { core_jar: Some(jar), jvm_args: Some("-Xss2M"), ..Default::default() }, "t").await.unwrap();
            let m = inst.meta();
            assert_eq!((m.core_label().as_str(), m.kind, m.jvm_args.as_str()), (jar, kind, "-Xss2M"));
        }
        assert!(d.join("eula.txt").exists(), "a proxy that became a server");
        for bad in ["local:../x.jar", "local:none.jar", "local:eula.txt", "none"] {
            assert!(mgr.update(&inst, Update { core_jar: Some(bad), ..Default::default() }, "t").await.is_err(), "{bad}");
        }
        assert_eq!(inst.meta().core_label(), "local:odd.jar", "a refused change leaves everything");
    }

    #[test]
    fn port_comes_from_the_servers_own_config() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = test_mgr(dir.path());
        let mut m = InstanceMeta {
            name: "s".into(),
            core_jar: String::new(),
            local_jar: None,
            memory: "2G".into(),
            jvm_args: String::new(),
            autostart: false,
            java: "25".into(),
            initialized: true,
            created_at: String::new(),
            created_by: String::new(),
            kind: Kind::Server,
            imported: false,
        };
        let d = mgr.dir("s");
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(mgr.listen_addr(&m), Some(("127.0.0.1".into(), 25565)), "Paper's default");
        std::fs::write(d.join("server.properties"), "server-ip=10.0.0.5\nserver-port=25601\n").unwrap();
        assert_eq!(mgr.listen_addr(&m), Some(("10.0.0.5".into(), 25601)));
        m.kind = Kind::Velocity;
        assert_eq!(mgr.listen_addr(&m), None, "no velocity.toml yet");
        std::fs::write(d.join("velocity.toml"), "bind = \"0.0.0.0:25577\"\n").unwrap();
        assert_eq!(mgr.listen_addr(&m), Some(("127.0.0.1".into(), 25577)));
    }
}
