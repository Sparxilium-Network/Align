//! Runtime configuration, read from environment variables.

use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::{Context, Result, bail};

#[derive(Debug, Clone)]
pub struct Config {
    pub data_dir: PathBuf,
    /// Where the GUI connects (SSH, public key only).
    pub ssh_listen: SocketAddr,
    /// authorized_keys-style file of admin keys. Mounted read-only: the agent (and the servers
    /// it runs) can read it but never add a key.
    pub admin_keys: PathBuf,
    /// Java version label -> path of the `java` executable.
    pub javas: BTreeMap<String, PathBuf>,
    pub default_java: String,
    pub boot_timeout: Duration,
    pub stop_timeout: Duration,
    pub autostart_delay: Duration,
    pub max_upload_bytes: u64,
    /// The operator agreed to the Minecraft EULA during setup; new instances then get
    /// `eula=true`.
    pub eula_accepted: bool,
    pub eula_accepted_at: String,
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_secs(key: &str, default: u64) -> Result<Duration> {
    let v = env_or(key, &default.to_string());
    Ok(Duration::from_secs(
        v.parse().with_context(|| format!("{key} must be a number of seconds"))?,
    ))
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let data_dir = PathBuf::from(env_or("ALIGN_DATA_DIR", "/data"));

        // Java runtimes: ALIGN_JAVA_<label>=/path/to/java.
        let mut javas = BTreeMap::new();
        for (k, v) in std::env::vars() {
            if let Some(label) = k.strip_prefix("ALIGN_JAVA_")
                && !label.is_empty()
                && label != "DEFAULT"
            {
                javas.insert(label.to_string(), PathBuf::from(v));
            }
        }
        if javas.is_empty() {
            javas.insert("25".to_string(), PathBuf::from("java"));
        }
        let default_java = env_or("ALIGN_JAVA_DEFAULT", "25");
        if !javas.contains_key(&default_java) {
            bail!("ALIGN_JAVA_DEFAULT={default_java} has no matching ALIGN_JAVA_{default_java}");
        }

        let max_upload_mb: u64 = env_or("ALIGN_MAX_UPLOAD_MB", "512")
            .parse()
            .context("invalid ALIGN_MAX_UPLOAD_MB")?;

        Ok(Self {
            ssh_listen: env_or("ALIGN_SSH_LISTEN", "0.0.0.0:3320")
                .parse()
                .context("ALIGN_SSH_LISTEN must be host:port")?,
            admin_keys: PathBuf::from(env_or("ALIGN_ADMIN_KEYS", "/config/admin_keys")),
            data_dir,
            javas,
            default_java,
            boot_timeout: env_secs("ALIGN_BOOT_TIMEOUT_SECS", 600)?,
            stop_timeout: env_secs("ALIGN_STOP_TIMEOUT_SECS", 90)?,
            autostart_delay: env_secs("ALIGN_AUTOSTART_DELAY_SECS", 5)?,
            max_upload_bytes: max_upload_mb * 1024 * 1024,
            eula_accepted: env_or("ALIGN_EULA_ACCEPTED", "false").eq_ignore_ascii_case("true"),
            eula_accepted_at: env_or("ALIGN_EULA_ACCEPTED_AT", "unknown time"),
        })
    }

    pub fn paths(&self) -> DataPaths {
        DataPaths {
            root: self.data_dir.clone(),
        }
    }
}

/// Layout of the data directory (bind-mounted from the host, e.g. /srv/align).
#[derive(Debug, Clone)]
pub struct DataPaths {
    pub root: PathBuf,
}

impl DataPaths {
    pub fn jars_dir(&self) -> PathBuf {
        self.root.join("jars")
    }
    pub fn uploads_dir(&self) -> PathBuf {
        self.root.join("uploads")
    }
    /// Staged downloads requested through file_download (kept 24h).
    pub fn downloads_dir(&self) -> PathBuf {
        self.root.join("downloads")
    }
    pub fn meta_dir(&self) -> PathBuf {
        self.root.join("meta")
    }
    pub fn instances_dir(&self) -> PathBuf {
        self.root.join("instances")
    }
    pub fn instance_dir(&self, name: &str) -> PathBuf {
        self.instances_dir().join(name)
    }
    pub fn backups_dir(&self, name: &str) -> PathBuf {
        self.root.join("backups").join(name)
    }
    /// The SSH host key (created by the agent on first start).
    pub fn ssh_dir(&self) -> PathBuf {
        self.root.join("ssh")
    }
    pub fn audit_file(&self) -> PathBuf {
        self.root.join("audit").join("audit.jsonl")
    }
    /// Java runtimes downloaded on demand from Adoptium: `java/<feature>/bin/java`.
    pub fn java_dir(&self) -> PathBuf {
        self.root.join("java")
    }

    fn private_dirs(&self) -> [PathBuf; 5] {
        [
            self.ssh_dir(),
            self.uploads_dir(),
            self.downloads_dir(),
            self.meta_dir(),
            self.root.join("audit"),
        ]
    }

    pub fn ensure(&self) -> Result<()> {
        for d in [self.instances_dir(), self.jars_dir(), self.root.join("backups"), self.java_dir()] {
            std::fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
        }
        for d in self.private_dirs() {
            std::fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))
                    .with_context(|| format!("chmod {}", d.display()))?;
            }
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn private_dirs_are_closed() {
        let d = tempfile::tempdir().unwrap();
        let p = DataPaths { root: d.path().to_path_buf() };
        std::fs::create_dir_all(p.meta_dir()).unwrap();
        std::fs::set_permissions(p.meta_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
        p.ensure().unwrap();
        let mode = |x: PathBuf| std::fs::metadata(x).unwrap().permissions().mode() & 0o777;
        for x in p.private_dirs() {
            assert_eq!(mode(x.clone()), 0o700, "{}", x.display());
        }
        assert!(p.instances_dir().is_dir());
    }
}
