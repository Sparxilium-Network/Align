//! Tool surface, spoken as MCP JSON-RPC over the SSH `align-rpc` subsystem by the GUI.

use std::sync::Arc;

use http::request::Parts;
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, tool::Extension, wrapper::Parameters},
    model::{ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{instance::{Dimension, Instance, Manager, Status, Update}, remote::audit::Audit, text::logs::Level};

/// Identity of the caller (`ssh:<key comment or fingerprint>`), attached to each request.
#[derive(Debug, Clone)]
pub struct Agent(pub String);

#[derive(Clone)]
pub struct AlignRpc {
    mgr: Arc<Manager>,
    audit: Arc<Audit>,
    tool_router: ToolRouter<Self>,
}

fn js<T: Serialize>(v: &T) -> anyhow::Result<String> {
    Ok(serde_json::to_string_pretty(v)?)
}

fn agent_of(parts: &Parts) -> String {
    parts
        .extensions
        .get::<Agent>()
        .map(|a| a.0.clone())
        .unwrap_or_else(|| "unknown".to_string())
}

// ------------------------------------------------------------------ parameter types

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NameArg {
    /// Instance name.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StopArg {
    /// Instance name.
    pub name: String,
    /// Kill the process at once instead of asking it to stop. Unsaved changes are lost.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CoreJarImportArg {
    /// `upload_id` returned by an upload.
    pub upload_id: String,
    /// Name to store the core jar under, e.g. `paper-1.21.10-120`. a-z, 0-9, '_' or '-'.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CoreJarNameArg {
    /// Core jar name.
    pub name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateArg {
    /// New instance name: 1-32 chars of a-z, 0-9, '_' or '-'.
    pub name: String,
    /// Name of a stored core jar (see core_jar_list).
    pub core_jar: String,
    /// Heap size, e.g. "2G" or "1536M" (min 512M).
    pub memory: String,
    /// Start this instance automatically when the agent starts. Default false.
    pub autostart: Option<bool>,
    /// Port written once into the new server.properties (server-port) or velocity.toml (bind).
    /// Omit for the server's own default (25565 Paper/Folia, 25577 Velocity). Align never
    /// changes it afterwards.
    pub port: Option<u16>,
    /// Java feature version: 8, 11, 17, 21 or 25 (see server_info). Omit or "auto" to pick the
    /// one the core's Minecraft version needs (1.12 and older 8, 1.13-1.16 11, 1.17-1.20.4 17,
    /// 1.20.5-1.21.x 21, 26.x 25). A missing runtime is downloaded from Adoptium first
    /// (Eclipse Temurin JRE, SHA-256 and GPG signature checked).
    pub java: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProjectArg {
    /// "paper", "folia" or "velocity".
    pub project: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CoreDownloadArg {
    /// "paper", "folia" or "velocity".
    pub project: String,
    /// Version id as listed by core_jar_versions, e.g. "1.16.5", "26.3". Omit for the newest
    /// version that has a STABLE build.
    pub version: Option<String>,
    /// Build number. Omit for the newest STABLE build of the version.
    pub build: Option<u32>,
    /// Also accept ALPHA/BETA builds. PaperMC strongly advises against unstable builds; only
    /// set this when the user asks for one. Default false.
    pub allow_unstable: Option<bool>,
    /// Core jar name to store it as. Default "<project>-<version>-<build>", e.g. "paper-1-16-5-794".
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct JavaArg {
    /// Java feature version: 8, 11, 17, 21 or 25.
    pub version: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileDeleteArg {
    pub name: String,
    /// File or folder inside a plugin's data folder, e.g. "plugins/Matrix/motd/old".
    pub path: String,
    /// Must be true.
    pub confirm: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DownloadArg {
    pub name: String,
    /// Files or folders relative to the instance folder, e.g. ["logs/latest.log"] or
    /// ["plugins/LuckPerms", "server.properties"]. More than one entry, or a folder, gives a zip.
    pub paths: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UpdateArg {
    pub name: String,
    /// New heap size (instance must be stopped).
    pub memory: Option<String>,
    pub autostart: Option<bool>,
    /// Options for the JVM besides the heap size, separated by spaces; "" for none (instance must
    /// be stopped).
    pub jvm_args: Option<String>,
    /// Another core jar as listed by instance_jars (instance must be stopped). Not checked
    /// against the world, the plugins or the config.
    pub core_jar: Option<String>,
    /// New Java feature version (8, 11, 17, 21, 25) or "auto" for the one the core jar needs;
    /// downloaded from Adoptium when missing (instance must be stopped).
    pub java: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteArg {
    pub name: String,
    /// Must be true. Deletion is permanent and cannot be undone.
    pub confirm: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WorldResetArg {
    pub name: String,
    /// Must be true. World data is deleted permanently, without backup.
    pub confirm: bool,
    /// Dimensions to reset: overworld, nether, end. Default: all three (a whole new world).
    pub dimensions: Option<Vec<Dimension>>,
    /// New level-seed for the new world (only with a full reset). Omit to keep the current
    /// server.properties value; an empty string means a random seed.
    pub seed: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PropertiesSetArg {
    pub name: String,
    /// Keys and new values, e.g. {"difficulty": "hard", "pvp": false, "view-distance": 12}.
    /// Only keys listed as settable by properties_get are accepted.
    pub values: serde_json::Map<String, Value>,
    /// Restart the instance if it is running so the changes apply now. Default false.
    pub restart: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConsoleArg {
    pub name: String,
    /// Console command without leading slash, e.g. "list" or "lp user Steve info". It is
    /// written to the server's console input; the output appears in the log.
    pub command: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LevelArg {
    All,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LogsArg {
    pub name: String,
    /// Number of log entries (default 100, max 1000). Stack traces count as one entry.
    pub lines: Option<usize>,
    /// Minimum level: all | info | warn | error. Default all.
    pub level: Option<LevelArg>,
    /// Only entries tagged with this plugin, e.g. "LuckPerms".
    pub plugin: Option<String>,
    /// Only entries containing this text (case-insensitive).
    pub contains: Option<String>,
    /// Keep colors: while the instance runs, read its live console output (ANSI colors, last 1000
    /// lines) instead of logs/latest.log. Default false; for the desktop GUI.
    pub colors: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeployArg {
    pub name: String,
    /// `upload_id` returned by an upload.
    pub upload_id: String,
    /// Restart the instance if it is running, then report whether the plugin loaded. Default false.
    pub restart: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PluginArg {
    pub name: String,
    /// Plugin name as in plugin.yml (e.g. "LuckPerms"), not the file name.
    pub plugin: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PluginEnableArg {
    pub name: String,
    /// Plugin name as in plugin.yml.
    pub plugin: String,
    pub enabled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RollbackArg {
    pub name: String,
    /// Plugin name as in plugin.yml.
    pub plugin: String,
    /// Restart the instance if running. Default false.
    pub restart: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SnapshotCreateArg {
    pub name: String,
    /// Plugin names as in plugin.yml. Omit for every plugin and all config files in plugins/.
    pub plugins: Option<Vec<String>>,
    /// Note to recognize the snapshot by, at most 80 characters.
    pub label: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SnapshotRestoreArg {
    pub name: String,
    /// Snapshot id from plugin_snapshot_list.
    pub id: String,
    /// Restore only these plugins of the snapshot. Omit for all of it.
    pub plugins: Option<Vec<String>>,
    /// Must be true.
    pub confirm: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SnapshotDeleteArg {
    pub name: String,
    /// Snapshot id from plugin_snapshot_list.
    pub id: String,
    /// Must be true. The snapshot is deleted permanently.
    pub confirm: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileListArg {
    pub name: String,
    /// Folder relative to the instance root. Default: root.
    pub path: Option<String>,
    /// How many folder levels to expand (1-5, default 2).
    pub depth: Option<usize>,
    /// List only config and text files that file_read can open (default false).
    pub editable: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileArg {
    pub name: String,
    /// File path relative to the instance root, e.g. "plugins/LuckPerms/config.yml".
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileWriteArg {
    pub name: String,
    pub path: String,
    /// Full new file content. Lines still containing __ALIGN_REDACTED__ keep their stored value.
    pub content: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FileEditArg {
    pub name: String,
    pub path: String,
    /// Exact text to replace, as shown by file_read. Must match exactly once.
    pub old_string: String,
    pub new_string: String,
}

// ------------------------------------------------------------------ helpers

/// Read-only tools the GUI calls periodically; not written to the audit log for it.
const POLL_UNAUDITED: &[&str] = &["instance_list", "instance_get", "instance_jars", "logs_tail", "plugin_list", "instance_stats"];

/// The GUI (agent `ssh:...`).
fn is_polling_client(agent: &str) -> bool {
    agent.starts_with("ssh:")
}

impl AlignRpc {
    pub fn new(mgr: Arc<Manager>, audit: Arc<Audit>) -> Self {
        Self {
            mgr,
            audit,
            tool_router: Self::tool_router(),
        }
    }

    /// Config values are shown as they are: the only callers are the operator's admin keys,
    /// who own those secrets. Align's own secrets are still redacted.
    fn mask_secrets(&self) -> bool {
        false
    }

    /// Run an operation: redact the output, record it in the audit log.
    async fn run(
        &self,
        parts: &Parts,
        action: &str,
        instance: Option<&str>,
        detail: Value,
        f: impl AsyncFnOnce(String) -> anyhow::Result<String>,
    ) -> Result<String, String> {
        let agent = agent_of(parts);
        let r = f(agent.clone())
            .await
            .map(|s| self.mgr.redactor.redact(&s))
            .map_err(|e| self.mgr.redactor.redact(&format!("{e:#}")));
        // The GUI polls these every few seconds; recording them would bury real operations.
        let poll = POLL_UNAUDITED.contains(&action) && is_polling_client(&agent);
        if !poll {
            self.audit.record(&agent, instance, action, detail, &r);
        }
        r
    }

    /// Like `run`, but holds the instance's exclusive lock for state-changing operations.
    async fn run_locked(
        &self,
        parts: &Parts,
        action: &str,
        name: &str,
        detail: Value,
        f: impl AsyncFnOnce(Arc<Instance>) -> anyhow::Result<String>,
    ) -> Result<String, String> {
        self.run(parts, action, Some(name), detail, async |agent| {
            let inst = self.mgr.get(name)?;
            let _guard = inst.acquire(&agent, action)?;
            f(inst).await
        })
        .await
    }
}

// ------------------------------------------------------------------ tools

#[tool_router]
impl AlignRpc {
    #[tool(description = "Agent overview: available Java runtimes, timeouts, limits.")]
    async fn server_info(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        let c = &self.mgr.cfg;
        self.run(&parts, "server_info", None, json!({}), async |_| {
            js(&json!({
                "version": crate::util::VERSION,
                "eula_accepted": c.eula_accepted,
                "java_runtimes": self.mgr.java.installed(),
                "java_downloadable": self.mgr.java.labels(),
                "default_java": c.default_java,
                "boot_timeout_secs": c.boot_timeout.as_secs(),
                "stop_timeout_secs": c.stop_timeout.as_secs(),
                "max_upload_mb": c.max_upload_bytes / 1024 / 1024,
            }))
        })
        .await
    }

    #[tool(description = "List stored server core jars (Paper/Folia/Velocity) usable for instance_create.")]
    async fn core_jar_list(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        self.run(&parts, "core_jar_list", None, json!({}), async |_| js(&self.mgr.jars.list()))
            .await
    }

    #[tool(description = "Store an uploaded Paper, Folia or Velocity jar as a named server core jar. Upload the file first (align-upload).")]
    async fn core_jar_import(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<CoreJarImportArg>,
    ) -> Result<String, String> {
        self.run(
            &parts,
            "core_jar_import",
            None,
            json!({"upload_id": a.upload_id, "name": a.name}),
            async |agent| {
                let (up, path) = self.mgr.uploads.get(&a.upload_id)?;
                js(&self.mgr.jars.import(&a.name, &path, &up, &agent)?)
            },
        )
        .await
    }

    #[tool(description = "List the Paper, Folia or Velocity versions PaperMC offers for core_jar_download, newest first: support status, minimum Java, pre-release flag and number of builds.")]
    async fn core_jar_versions(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<ProjectArg>,
    ) -> Result<String, String> {
        self.run(&parts, "core_jar_versions", None, json!({"project": a.project}), async |_| {
            js(&self.mgr.fill.versions(a.project.trim()).await?)
        })
        .await
    }

    #[tool(description = "Download a Paper, Folia or Velocity jar from PaperMC (fill.papermc.io) and store it as a core jar, instead of uploading one. Takes the newest STABLE build unless a build is given; size and SHA-256 are checked. Returns the stored core jar and the Java version instance_create will pick for it.")]
    async fn core_jar_download(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<CoreDownloadArg>,
    ) -> Result<String, String> {
        self.run(
            &parts,
            "core_jar_download",
            None,
            json!({"project": a.project, "version": a.version, "build": a.build, "allow_unstable": a.allow_unstable, "name": a.name}),
            async |agent| {
                js(&self
                    .mgr
                    .download_core(
                        a.project.trim(),
                        a.version.as_deref().map(str::trim).filter(|v| !v.is_empty()),
                        a.build,
                        a.allow_unstable.unwrap_or(false),
                        a.name.as_deref(),
                        &agent,
                    )
                    .await?)
            },
        )
        .await
    }

    #[tool(description = "Delete a stored core jar that no instance uses.")]
    async fn core_jar_delete(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<CoreJarNameArg>,
    ) -> Result<String, String> {
        self.run(&parts, "core_jar_delete", None, json!({"name": a.name}), async |_| {
            let users: Vec<String> = self
                .mgr
                .all()
                .iter()
                .filter(|i| i.meta().core_jar == a.name)
                .map(|i| i.name.clone())
                .collect();
            if !users.is_empty() {
                anyhow::bail!("core jar '{}' is used by: {}", a.name, users.join(", "));
            }
            self.mgr.jars.delete(&a.name)?;
            Ok(format!("deleted core jar '{}'", a.name))
        })
        .await
    }

    #[tool(description = "List all instances with kind (server = Paper/Folia, velocity = proxy), software (paper|folia|velocity) and its version, status (created|stopped|starting|running|stopping), core jar, the port read from the server's own config, memory, autostart, imported, online players (Server List Ping) and installed plugins.")]
    async fn instance_list(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        self.run(&parts, "instance_list", None, json!({}), async |_| js(&self.mgr.list().await))
            .await
    }

    #[tool(description = "Show one instance (same fields as instance_list).")]
    async fn instance_get(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<NameArg>,
    ) -> Result<String, String> {
        self.run(&parts, "instance_get", Some(&a.name), json!({}), async |_| {
            let i = self.mgr.get(&a.name)?;
            js(&self.mgr.summary(&i).await)
        })
        .await
    }

    #[tool(description = "Jars an instance can be switched to with instance_update: every stored core jar and the jars in its folder, with what each one is and the Java version it needs.")]
    async fn instance_jars(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<NameArg>,
    ) -> Result<String, String> {
        self.run(&parts, "instance_jars", Some(&a.name), json!({}), async |_| {
            let i = self.mgr.get(&a.name)?;
            js(&self.mgr.jar_choices(&i))
        })
        .await
    }

    #[tool(description = "Resource usage: host CPU count, load average and memory, and per instance the java process CPU (% of one core since the previous call), resident memory, threads and uptime.")]
    async fn instance_stats(&self, Extension(parts): Extension<Parts>) -> Result<String, String> {
        self.run(&parts, "instance_stats", None, json!({}), async |_| js(&self.mgr.stats().await))
            .await
    }

    #[tool(description = "Create a new instance from a stored core jar. It is NOT started. The core jar decides the kind: Paper/Folia server or Velocity proxy. Only eula.txt and (if port is given) the port are written; every other setting is the server's default and belongs to the operator.")]
    async fn instance_create(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<CreateArg>,
    ) -> Result<String, String> {
        self.run(
            &parts,
            "instance_create",
            Some(&a.name),
            json!({"core_jar": a.core_jar, "memory": a.memory, "autostart": a.autostart, "port": a.port, "java": a.java}),
            async |agent| {
                let s = self
                    .mgr
                    .create(
                        &agent,
                        &a.name,
                        &a.core_jar,
                        &a.memory,
                        a.autostart.unwrap_or(false),
                        a.port,
                        a.java.as_deref(),
                    )
                    .await?;
                js(&s)
            },
        )
        .await
    }

    #[tool(description = "Change memory, JVM options, autostart, core jar or Java version. All but autostart require the instance to be stopped; changes apply on next start. A Java version not yet installed is downloaded from Adoptium first.")]
    async fn instance_update(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<UpdateArg>,
    ) -> Result<String, String> {
        self.run(
            &parts,
            "instance_update",
            Some(&a.name),
            json!({"memory": a.memory, "jvm_args": a.jvm_args, "autostart": a.autostart, "core_jar": a.core_jar, "java": a.java}),
            async |agent| {
                let inst = self.mgr.get(&a.name)?;
                let _guard = inst.acquire(&agent, "instance_update")?;
                let u = Update {
                    memory: a.memory.as_deref(),
                    jvm_args: a.jvm_args.as_deref(),
                    autostart: a.autostart,
                    core_jar: a.core_jar.as_deref(),
                    java: a.java.as_deref(),
                };
                js(&self.mgr.update(&inst, u, &agent).await?)
            },
        )
        .await
    }

    #[tool(description = "Download a Java runtime (Eclipse Temurin JRE 8, 11, 17, 21 or 25) from Adoptium so instances can use it. Checks the size, SHA-256 and the GPG signature of Adoptium's signing key before unpacking. instance_create / instance_update do this on their own when needed; nothing happens if the version is already there.")]
    async fn java_install(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<JavaArg>,
    ) -> Result<String, String> {
        self.run(&parts, "java_install", None, json!({"version": a.version}), async |agent| {
            js(&self.mgr.java.ensure(a.version.trim(), &agent).await?)
        })
        .await
    }

    #[tool(description = "PERMANENTLY delete an instance and all its data (world, plugins, configs, logs, backups). A running instance is shut down first. A Velocity proxy can only be deleted after its backend servers. Cannot be undone. Requires confirm=true.")]
    async fn instance_delete(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<DeleteArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "instance_delete", &a.name, json!({"confirm": a.confirm}), async |inst| {
            if !a.confirm {
                anyhow::bail!("deletion is permanent; call again with confirm=true if the user really wants this");
            }
            self.mgr.delete(&inst).await
        })
        .await
    }

    #[tool(description = "Paper/Folia only. PERMANENTLY delete the world of a STOPPED instance (no backup) so the next instance_start generates a new one. By default resets the whole world (all dimensions, level.dat, player data); or only some dimensions (overworld/nether/end), which regenerate with the same seed. Optionally set a new seed (full reset only). Plugins, plugin data and server configs are kept; a full reset also deletes the per-world paper-world.yml files (listed in the result) which come back with defaults on the next boot. Requires confirm=true.")]
    async fn world_reset(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<WorldResetArg>,
    ) -> Result<String, String> {
        self.run_locked(
            &parts,
            "world_reset",
            &a.name,
            json!({"confirm": a.confirm, "dimensions": a.dimensions, "seed": a.seed}),
            async |inst| {
                if !a.confirm {
                    anyhow::bail!(
                        "world deletion is permanent (no backup); call again with confirm=true if the user really wants this"
                    );
                }
                js(&self
                    .mgr
                    .world_reset(&inst, a.dimensions.as_deref(), a.seed.as_deref())
                    .await?)
            },
        )
        .await
    }

    #[tool(description = "Start an instance and wait until it has fully booted. Returns success/failure and errors seen during boot. Boots are queued: only one instance boots at a time.")]
    async fn instance_start(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<NameArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "instance_start", &a.name, json!({}), async |inst| {
            js(&self.mgr.start(&inst).await?)
        })
        .await
    }

    #[tool(description = "Stop an instance gracefully (saves worlds). Force-kills only if it does not stop in time. Also works while the instance is booting or waiting to boot, which cancels that start. force=true kills it at once without saving, also while it is stopping.")]
    async fn instance_stop(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<StopArg>,
    ) -> Result<String, String> {
        self.run(&parts, "instance_stop", Some(&a.name), json!({"force": a.force}), async |agent| {
            let inst = self.mgr.get(&a.name)?;
            // The operation that starts (or stops) it holds the lock, so do not wait for that.
            if a.force || inst.status() == Status::Starting {
                return js(&self.mgr.interrupt(&inst, a.force).await);
            }
            let _guard = inst.acquire(&agent, "instance_stop")?;
            js(&self.mgr.stop(&inst).await)
        })
        .await
    }

    #[tool(description = "Restart an instance (graceful stop, then start) and wait until booted. Returns the boot result.")]
    async fn instance_restart(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<NameArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "instance_restart", &a.name, json!({}), async |inst| {
            let (s, b) = self.mgr.restart(&inst).await?;
            js(&json!({"stop": s, "boot": b}))
        })
        .await
    }

    #[tool(description = "Write a command to a running instance's console input. Returns at once; the output appears in the log (logs_tail). stop/restart/shutdown/end are refused: use instance_stop / instance_restart.")]
    async fn console_command(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<ConsoleArg>,
    ) -> Result<String, String> {
        self.run(&parts, "console_command", Some(&a.name), json!({"command": a.command}), async |_| {
            let inst = self.mgr.get(&a.name)?;
            self.mgr.console(&inst, &a.command).await
        })
        .await
    }

    #[tool(description = "Read the latest log entries of an instance (logs/latest.log). Filter by minimum level (e.g. error), by plugin tag, or by text. Output is size-limited.")]
    async fn logs_tail(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<LogsArg>,
    ) -> Result<String, String> {
        self.run(
            &parts,
            "logs_tail",
            Some(&a.name),
            json!({"lines": a.lines, "plugin": a.plugin, "contains": a.contains}),
            async |_| {
                let inst = self.mgr.get(&a.name)?;
                let level = match a.level {
                    None | Some(LevelArg::All) => Level::Debug,
                    Some(LevelArg::Info) => Level::Info,
                    Some(LevelArg::Warn) => Level::Warn,
                    Some(LevelArg::Error) => Level::Error,
                };
                self.mgr.logs_tail(
                    &inst,
                    a.lines.unwrap_or(100),
                    level,
                    a.plugin.as_deref(),
                    a.contains.as_deref(),
                    a.colors.unwrap_or(false),
                )
            },
        )
        .await
    }

    #[tool(description = "List installed plugins of an instance (disabled ones included) with the SHA-512 and size of each jar, and the stored backups of previous versions.")]
    async fn plugin_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<NameArg>,
    ) -> Result<String, String> {
        self.run(&parts, "plugin_list", Some(&a.name), json!({}), async |_| {
            let inst = self.mgr.get(&a.name)?;
            let plugins = self.mgr.installed_plugins(&inst.name);
            let backups: Vec<Value> = plugins
                .iter()
                .map(|p| json!({"plugin": p.name, "backups": self.mgr.plugin_backups(&inst.name, &p.name)}))
                .collect();
            let installed: Vec<Value> = plugins
                .iter()
                .map(|p| {
                    let mut v = json!(p);
                    // A jar replaced this moment has no identity until the next read.
                    if let Ok(id) = self.mgr.plugin_identity(&inst.name, &p.file) {
                        v["sha512"] = json!(id.sha512);
                        v["size"] = json!(id.size);
                    }
                    v
                })
                .collect();
            js(&json!({"installed": installed, "backups": backups}))
        })
        .await
    }

    #[tool(description = "Deploy an uploaded plugin jar into plugins/, replacing any installed jar of the same plugin (by plugin.yml name, or velocity-plugin.json id on a Velocity proxy). Paper plugins only go to Paper/Folia servers and Velocity plugins only to proxies. The replaced jar is kept as a backup for plugin_rollback. With restart=true a running instance is restarted and the result tells whether the plugin loaded.")]
    async fn plugin_deploy(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<DeployArg>,
    ) -> Result<String, String> {
        self.run_locked(
            &parts,
            "plugin_deploy",
            &a.name,
            json!({"upload_id": a.upload_id, "restart": a.restart}),
            async |inst| {
                js(&self
                    .mgr
                    .plugin_deploy(&inst, &a.upload_id, a.restart.unwrap_or(false))
                    .await?)
            },
        )
        .await
    }

    #[tool(description = "Remove a plugin jar from plugins/ (kept as a backup; its config folder stays). Restart to unload it.")]
    async fn plugin_remove(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<PluginArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "plugin_remove", &a.name, json!({"plugin": a.plugin}), async |inst| {
            self.mgr.plugin_remove(&inst, &a.plugin)
        })
        .await
    }

    #[tool(description = "Enable or disable a plugin without removing it: its jar in plugins/ is renamed to <name>.jar.disabled and back. Takes effect on the next start. Updating a disabled plugin keeps it disabled.")]
    async fn plugin_set_enabled(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<PluginEnableArg>,
    ) -> Result<String, String> {
        self.run_locked(
            &parts,
            "plugin_set_enabled",
            &a.name,
            json!({"plugin": a.plugin, "enabled": a.enabled}),
            async |inst| self.mgr.plugin_set_enabled(&inst, &a.plugin, a.enabled),
        )
        .await
    }

    #[tool(description = "Restore the most recent backup of a plugin (the previous version). The current version becomes a backup, so rolling back twice re-applies it.")]
    async fn plugin_rollback(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<RollbackArg>,
    ) -> Result<String, String> {
        self.run_locked(
            &parts,
            "plugin_rollback",
            &a.name,
            json!({"plugin": a.plugin, "restart": a.restart}),
            async |inst| {
                js(&self
                    .mgr
                    .plugin_rollback(&inst, &a.plugin, a.restart.unwrap_or(false))
                    .await?)
            },
        )
        .await
    }

    #[tool(description = "Paper/Folia only. Show the server.properties settings an agent may change: each key with its current value, type/allowed values, when it takes effect (restart or new_world) and a description. Also lists other keys found in the file.")]
    async fn properties_get(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<NameArg>,
    ) -> Result<String, String> {
        self.run(&parts, "properties_get", Some(&a.name), json!({}), async |_| {
            let inst = self.mgr.get(&a.name)?;
            js(&self.mgr.properties_get(&inst, self.mask_secrets())?)
        })
        .await
    }

    #[tool(description = "Paper/Folia only. Change server.properties settings with validation (types, ranges, allowed values); nothing is written if any value is invalid. The previous file is backed up. Settings apply on the next start; with restart=true a running instance is restarted now. new_world settings (level-seed, level-type, ...) only apply to a newly generated world (world_reset). Use properties_get to see the supported keys.")]
    async fn properties_set(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<PropertiesSetArg>,
    ) -> Result<String, String> {
        self.run_locked(
            &parts,
            "properties_set",
            &a.name,
            json!({"values": a.values, "restart": a.restart}),
            async |inst| {
                js(&self
                    .mgr
                    .properties_set(&inst, &a.values, a.restart.unwrap_or(false))
                    .await?)
            },
        )
        .await
    }

    #[tool(description = "List files and folders inside an instance folder. World, log and cache folders are not expanded; truncated_in names folders with too many entries to list. A proxy servers/ folder (its backends) is not shown: use each backend own instance name.")]
    async fn file_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<FileListArg>,
    ) -> Result<String, String> {
        self.run(&parts, "file_list", Some(&a.name), json!({"path": a.path}), async |_| {
            let inst = self.mgr.get(&a.name)?;
            js(&self
                .mgr
                .files_list(&inst, a.path.as_deref().unwrap_or(""), a.depth.unwrap_or(2), a.editable.unwrap_or(false))?)
        })
        .await
    }

    #[tool(description = "Read a text config file inside an instance folder (server.properties, Paper configs, plugins/*/config.yml, ...).")]
    async fn file_read(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<FileArg>,
    ) -> Result<String, String> {
        self.run(&parts, "file_read", Some(&a.name), json!({"path": a.path}), async |_| {
            let inst = self.mgr.get(&a.name)?;
            self.mgr.file_read(&inst, &a.path, self.mask_secrets())
        })
        .await
    }

    #[tool(description = "Stage files from an instance folder so the GUI can download them over align-download (e.g. logs, configs, crash reports, a world). paths are relative to the instance folder; absolute paths, '..' and symlinks leading outside are rejected, and symlinks inside folders are skipped. One regular file is staged as-is; several paths or any folder become one zip (paths inside are relative to the instance folder). Limit 2 GB before compression. The result has the download_id. Downloads expire after 24h. For a consistent world copy run 'save-all flush' or stop the instance first.")]
    async fn file_download(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<DownloadArg>,
    ) -> Result<String, String> {
        self.run(&parts, "file_download", Some(&a.name), json!({"paths": a.paths}), async |agent| {
            let inst = self.mgr.get(&a.name)?;
            js(&tokio::task::block_in_place(|| self.mgr.file_download(&inst, &agent, &a.paths, self.mask_secrets()))?)
        })
        .await
    }

    #[tool(description = "Write a whole text config file inside an instance folder. The previous version is backed up automatically.")]
    async fn file_write(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<FileWriteArg>,
    ) -> Result<String, String> {
        // Content is not logged: it may contain secrets supplied by the user.
        self.run_locked(
            &parts,
            "file_write",
            &a.name,
            json!({"path": a.path, "bytes": a.content.len()}),
            async |inst| self.mgr.file_write(&inst, &a.path, &a.content),
        )
        .await
    }

    #[tool(description = "Snapshots of an instance's plugins, newest first: plugins, versions, number of config files, size. `before` marks one taken automatically before a restore.")]
    async fn plugin_snapshot_list(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<NameArg>,
    ) -> Result<String, String> {
        self.run(&parts, "plugin_snapshot_list", Some(&a.name), json!({}), async |_| {
            let inst = self.mgr.get(&a.name)?;
            js(&tokio::task::block_in_place(|| self.mgr.snapshots(&inst.name)))
        })
        .await
    }

    #[tool(description = "Keep a copy of the jars and text config files of all or some plugins. Works while the instance runs. Databases and other binary data are not included.")]
    async fn plugin_snapshot_create(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<SnapshotCreateArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "plugin_snapshot_create", &a.name, json!({"plugins": a.plugins, "label": a.label}), async |inst| {
            js(&tokio::task::block_in_place(|| {
                self.mgr.snapshot_create(&inst, a.plugins.as_deref(), a.label.as_deref().unwrap_or(""))
            })?)
        })
        .await
    }

    #[tool(description = "Put the plugins and config files of a snapshot back into a STOPPED instance. Installed jars of those plugins are replaced; plugins and config files that are not in the snapshot stay. The current state is kept as a new snapshot first. Requires confirm=true.")]
    async fn plugin_snapshot_restore(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<SnapshotRestoreArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "plugin_snapshot_restore", &a.name, json!({"id": a.id, "plugins": a.plugins}), async |inst| {
            if !a.confirm {
                anyhow::bail!("this overwrites plugins and config files; call again with confirm=true");
            }
            js(&tokio::task::block_in_place(|| self.mgr.snapshot_restore(&inst, &a.id, a.plugins.as_deref()))?)
        })
        .await
    }

    #[tool(description = "Permanently delete a plugin snapshot. Requires confirm=true.")]
    async fn plugin_snapshot_delete(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<SnapshotDeleteArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "plugin_snapshot_delete", &a.name, json!({"id": a.id}), async |inst| {
            if !a.confirm {
                anyhow::bail!("deletion is permanent; call again with confirm=true");
            }
            self.mgr.snapshot_delete(&inst.name, &a.id)
        })
        .await
    }

    #[tool(description = "Delete a file or folder inside a plugin's data folder (plugins/<plugin>/..., or plugins/<plugin> itself), e.g. old or test configs. It is copied to the instance's backups first (folders up to 256 MB). Nothing outside plugins/ can be deleted; plugin jars directly in plugins/ go through plugin_remove; symbolic links are refused. Requires confirm=true.")]
    async fn file_delete(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<FileDeleteArg>,
    ) -> Result<String, String> {
        if !a.confirm {
            return Err("file_delete needs confirm=true (the file or folder is backed up first)".into());
        }
        self.run_locked(&parts, "file_delete", &a.name, json!({"path": a.path}), async |inst| {
            tokio::task::block_in_place(|| self.mgr.file_delete(&inst, &a.path))
        })
        .await
    }

    #[tool(description = "Replace one exact snippet in a text config file (as shown by file_read). Safer than file_write for small changes. Same backup and secret rules as file_write.")]
    async fn file_edit(
        &self,
        Extension(parts): Extension<Parts>,
        Parameters(a): Parameters<FileEditArg>,
    ) -> Result<String, String> {
        self.run_locked(&parts, "file_edit", &a.name, json!({"path": a.path}), async |inst| {
            self.mgr.file_edit(&inst, &a.path, &a.old_string, &a.new_string, self.mask_secrets())
        })
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for AlignRpc {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Align agent: runs Paper/Folia/Velocity servers on this host as their parent process. \
             Jars are sent over the align-upload subsystem; staged downloads are fetched over align-download. \
             State-changing operations on one instance are exclusive: if another admin is busy with it you get an error naming them."
                .to_string(),
        )
    }
}
