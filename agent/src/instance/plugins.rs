//! Plugin jar deployment, removal and rollback.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::Digest;

use super::{BootReport, Instance, Manager, StopReport};
use crate::{jars::{jarinfo, store::sanitize_jar_filename}, text::logs, util};

#[derive(Debug, Clone, Serialize)]
pub struct InstalledPlugin {
    pub name: String,
    pub version: Option<String>,
    pub file: String,
    /// The jar is kept in plugins/ as `<name>.jar.disabled`, which the server ignores.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    pub about: jarinfo::About,
}

/// Added to a jar's file name to keep the server from loading it.
const DISABLED: &str = ".disabled";

/// The jar name without the disabled suffix, or `None` when the file is not a plugin jar.
fn jar_name(file: &str) -> Option<(&str, bool)> {
    let (name, disabled) = match file.strip_suffix(DISABLED) {
        Some(n) => (n, true),
        None => (file, false),
    };
    name.ends_with(".jar").then_some((name, disabled))
}

/// What identifies a jar's content to a plugin site.
#[derive(Debug, Serialize)]
pub struct JarIdentity {
    pub sha512: String,
    pub size: u64,
}

#[derive(Debug, Serialize)]
pub struct LoadCheck {
    pub loaded: bool,
    pub evidence: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DeployReport {
    pub plugin: String,
    pub version: Option<String>,
    pub file: String,
    pub replaced: Vec<String>,
    pub backups: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<StopReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boot: Option<BootReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_check: Option<LoadCheck>,
    pub note: String,
}

fn backup_dirname(plugin: &str) -> String {
    plugin
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' })
        .collect()
}

/// An update of a disabled plugin must not turn it on.
fn all_disabled(jars: &[PathBuf]) -> bool {
    !jars.is_empty() && jars.iter().all(|j| j.extension().is_some_and(|x| x == "disabled"))
}

/// A jar must not be written over another plugin that happens to use the same file name.
fn refuse_other_plugin(target: &Path, proxy: bool, plugin: &str) -> Result<()> {
    if target.exists()
        && let Ok(other) = jarinfo::plugin_info_for(target, proxy)
        && !other.name.eq_ignore_ascii_case(plugin)
    {
        bail!(
            "plugins/{} already exists and belongs to a different plugin ('{}')",
            target.file_name().unwrap_or_default().to_string_lossy(),
            other.name
        );
    }
    Ok(())
}

impl Manager {
    fn plugins_dir(&self, name: &str) -> PathBuf {
        self.dir(name).join("plugins")
    }

    fn plugin_backup_dir(&self, inst: &str, plugin: &str) -> PathBuf {
        self.paths
            .backups_dir(inst)
            .join("plugins")
            .join(backup_dirname(plugin))
    }

    pub fn installed_plugins(&self, name: &str) -> Vec<InstalledPlugin> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(self.plugins_dir(name)) else {
            return out;
        };
        let proxy = self.is_proxy(name);
        for e in rd.flatten() {
            let p = e.path();
            let file = e.file_name().to_string_lossy().into_owned();
            let Some((_, disabled)) = jar_name(&file) else { continue };
            if !p.is_file() {
                continue;
            }
            match jarinfo::plugin_info_for(&p, proxy) {
                Ok(i) => out.push(InstalledPlugin {
                    name: i.name,
                    version: i.version,
                    file,
                    disabled,
                    about: i.about,
                }),
                Err(_) => out.push(InstalledPlugin {
                    name: format!("(unknown: {file})"),
                    version: None,
                    file,
                    disabled,
                    about: Default::default(),
                }),
            }
        }
        out.sort_by_key(|p| p.name.to_lowercase());
        out
    }

    /// SHA-512 and size of an installed jar; hashed again only when its size or mtime changes.
    pub fn plugin_identity(&self, inst: &str, file: &str) -> Result<JarIdentity> {
        let path = self.plugins_dir(inst).join(file);
        let md = std::fs::metadata(&path)?;
        let stamp = (md.len(), md.modified().ok());
        if let Some((s, sha512)) = self.plugin_hashes.lock().unwrap().get(&path)
            && *s == stamp
        {
            return Ok(JarIdentity { sha512: sha512.clone(), size: md.len() });
        }
        let mut h = sha2::Sha512::new();
        std::io::copy(&mut std::fs::File::open(&path)?, &mut h)?;
        let sha512 = hex::encode(h.finalize());
        let mut cache = self.plugin_hashes.lock().unwrap();
        cache.retain(|p, _| p.exists());
        cache.insert(path, (stamp, sha512.clone()));
        Ok(JarIdentity { sha512, size: md.len() })
    }

    /// Turn a plugin on or off by renaming its jar; the server sees it on the next start.
    pub fn plugin_set_enabled(&self, inst: &Arc<Instance>, plugin: &str, enabled: bool) -> Result<String> {
        let dir = self.plugins_dir(&inst.name);
        let found: Vec<InstalledPlugin> =
            self.installed_plugins(&inst.name).into_iter().filter(|p| p.name.eq_ignore_ascii_case(plugin)).collect();
        if found.is_empty() {
            bail!("plugin '{plugin}' is not installed in '{}'", inst.name);
        }
        let state = if enabled { "enabled" } else { "disabled" };
        let change: Vec<_> = found.iter().filter(|p| p.disabled == enabled).collect();
        if change.is_empty() {
            return Ok(format!("plugin '{plugin}' is already {state}"));
        }
        if enabled && found.len() > 1 {
            bail!("'{plugin}' has {} jars in plugins/; remove the ones you do not want first", found.len());
        }
        for p in change {
            let (name, _) = jar_name(&p.file).context("bad jar")?;
            let target = dir.join(if enabled { name.to_string() } else { format!("{name}{DISABLED}") });
            if target.exists() {
                bail!("plugins/{} already exists", target.file_name().unwrap().to_string_lossy());
            }
            std::fs::rename(dir.join(&p.file), &target)?;
        }
        Ok(format!(
            "{state} plugin '{plugin}'.{}",
            if inst.proc().is_some() { " The instance is running: the change takes effect after a restart." } else { "" }
        ))
    }

    fn jars_of_plugin(&self, inst: &str, plugin: &str) -> Vec<PathBuf> {
        self.installed_plugins(inst)
            .into_iter()
            .filter(|p| p.name.eq_ignore_ascii_case(plugin))
            .map(|p| self.plugins_dir(inst).join(p.file))
            .collect()
    }

    /// Move a jar into the backup area. Backup files are named `<stamp>__<original file>`.
    fn backup_jar(&self, inst: &str, plugin: &str, jar: &Path) -> Result<String> {
        let dir = self.plugin_backup_dir(inst, plugin);
        std::fs::create_dir_all(&dir)?;
        let file = jar.file_name().context("bad jar")?.to_string_lossy().into_owned();
        let file = jar_name(&file).map_or(file.as_str(), |(n, _)| n);
        let stamp = util::stamp();
        // Never over another backup of the same moment; '~' sorts after the plain name.
        let dest = (1u32..)
            .map(|n| dir.join(if n == 1 { format!("{stamp}__{file}") } else { format!("{stamp}~{n}__{file}") }))
            .find(|p| !p.exists())
            .context("no free backup name")?;
        std::fs::rename(jar, &dest).or_else(|_| {
            std::fs::copy(jar, &dest)?;
            std::fs::remove_file(jar)
        })?;
        Ok(dest.file_name().unwrap().to_string_lossy().into_owned())
    }

    pub fn plugin_backups(&self, inst: &str, plugin: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.plugin_backup_dir(inst, plugin))
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.ends_with(".jar"))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// Decide whether a plugin loaded, from the boot output.
    fn check_loaded(boot_text: &str, plugin: &str) -> LoadCheck {
        let lc = plugin.to_lowercase();
        let entries = logs::entries(boot_text);
        let mut enabled = false;
        let mut evidence = Vec::new();
        for e in &entries {
            let first = e.text.lines().next().unwrap_or("").to_lowercase();
            // Paper: "[LuckPerms] Enabling LuckPerms v5.5"; Velocity: "Loaded plugin velocircon 1.0.7 by Lime".
            if first.contains(&format!("[{lc}] enabling {lc}"))
                || first.contains(&format!("loaded plugin {lc} "))
            {
                enabled = true;
                evidence.push(logs::shorten(e, 1));
            } else if (e.level >= logs::Level::Error
                && (first.contains(&lc) || e.text.to_lowercase().contains(&format!("plugins/{lc}"))))
                || first.contains(&format!("error occurred while enabling {lc}"))
                || (first.contains("unable to load plugin") && first.contains(&lc))
                || (first.contains("can't create plugin") && first.contains(&lc))
                || (first.contains("could not load '") && first.contains(&lc))
            {
                evidence.push(logs::shorten(e, 6));
            }
        }
        let failed = evidence.iter().any(|t| {
            let l = t.to_lowercase();
            l.contains("error occurred while enabling") || l.contains("could not load") || l.contains("disabling")
        });
        evidence.truncate(10);
        LoadCheck {
            loaded: enabled && !failed,
            evidence,
        }
    }

    async fn maybe_restart(
        &self,
        inst: &Arc<Instance>,
        restart: bool,
        plugin: &str,
        report_note: &mut String,
    ) -> Result<(Option<StopReport>, Option<BootReport>, Option<LoadCheck>)> {
        let running = inst.proc().is_some();
        if !restart {
            report_note.push_str(if running {
                "Instance is running: the change takes effect after a restart."
            } else {
                "Instance is stopped: the change takes effect on next start."
            });
            return Ok((None, None, None));
        }
        if !running {
            report_note.push_str("restart=true but the instance is stopped; it was left stopped. The change takes effect on next start.");
            return Ok((None, None, None));
        }
        let (s, b) = self.restart(inst).await?;
        let check = inst.proc().map(|p| Self::check_loaded(&p.boot_text(), plugin));
        report_note.push_str("Instance was restarted.");
        Ok((Some(s), Some(b), check))
    }

    pub async fn plugin_deploy(
        &self,
        inst: &Arc<Instance>,
        upload_id: &str,
        restart: bool,
    ) -> Result<DeployReport> {
        let (up, src) = self.uploads.get(upload_id)?;
        let proxy = inst.meta().kind == super::Kind::Velocity;
        let info = jarinfo::plugin_info_for(&src, proxy)?;
        if info.is_velocity() != proxy {
            bail!(
                "'{}' is a {} plugin but instance '{}' is a {}",
                info.name,
                if info.is_velocity() { "Velocity" } else { "Paper/Bukkit" },
                inst.name,
                if proxy { "Velocity proxy" } else { "Paper/Folia server" }
            );
        }
        let filename = sanitize_jar_filename(&up.filename)?;
        let pdir = self.plugins_dir(&inst.name);
        std::fs::create_dir_all(&pdir)?;
        let old = self.jars_of_plugin(&inst.name, &info.name);
        let disabled = all_disabled(&old);
        let target = pdir.join(if disabled { format!("{filename}{DISABLED}") } else { filename.clone() });
        refuse_other_plugin(&target, proxy, &info.name)?;
        let mut backups = Vec::new();
        let mut replaced = Vec::new();
        for j in &old {
            replaced.push(j.file_name().unwrap().to_string_lossy().into_owned());
            backups.push(self.backup_jar(&inst.name, &info.name, j)?);
        }
        let tmp = pdir.join(format!(".{filename}.part"));
        std::fs::copy(&src, &tmp)?;
        std::fs::rename(&tmp, &target)?;

        let mut note = String::new();
        if disabled {
            note.push_str("The plugin was disabled and stays disabled. ");
        }
        if !backups.is_empty() {
            note.push_str("Previous version kept as backup; use plugin_rollback to restore it. ");
        }
        let (stop, boot, load_check) = self.maybe_restart(inst, restart, &info.name, &mut note).await?;
        Ok(DeployReport {
            plugin: info.name,
            version: info.version,
            file: target.file_name().unwrap().to_string_lossy().into_owned(),
            replaced,
            backups,
            stop,
            boot,
            load_check,
            note,
        })
    }

    pub fn plugin_remove(&self, inst: &Arc<Instance>, plugin: &str) -> Result<String> {
        let jars = self.jars_of_plugin(&inst.name, plugin);
        if jars.is_empty() {
            bail!("plugin '{plugin}' is not installed in '{}'", inst.name);
        }
        let mut saved = Vec::new();
        for j in &jars {
            saved.push(self.backup_jar(&inst.name, plugin, j)?);
        }
        let running = inst.proc().is_some();
        Ok(format!(
            "removed plugin '{plugin}' ({} jar(s)); kept as backup: {}. Its config folder was left in place.{}",
            jars.len(),
            saved.join(", "),
            if running { " The instance is running: restart it to unload the plugin." } else { "" }
        ))
    }

    pub async fn plugin_rollback(
        &self,
        inst: &Arc<Instance>,
        plugin: &str,
        restart: bool,
    ) -> Result<DeployReport> {
        let backups = self.plugin_backups(&inst.name, plugin);
        let latest = backups
            .last()
            .with_context(|| format!("no backup found for plugin '{plugin}' in '{}'", inst.name))?
            .clone();
        let bdir = self.plugin_backup_dir(&inst.name, plugin);
        let src = bdir.join(&latest);
        let proxy = inst.meta().kind == super::Kind::Velocity;
        let info = jarinfo::plugin_info_for(&src, proxy)?;
        let original = latest
            .split_once("__")
            .map(|(_, f)| f.to_string())
            .unwrap_or(latest.clone());
        let filename = sanitize_jar_filename(&original)?;

        // Current version becomes a backup too, so a rollback can itself be undone.
        let current = self.jars_of_plugin(&inst.name, plugin);
        let disabled = all_disabled(&current);
        let filename = if disabled { format!("{filename}{DISABLED}") } else { filename };
        let target = self.plugins_dir(&inst.name).join(&filename);
        refuse_other_plugin(&target, proxy, &info.name)?;
        let mut replaced = Vec::new();
        let mut new_backups = Vec::new();
        for j in &current {
            replaced.push(j.file_name().unwrap().to_string_lossy().into_owned());
            new_backups.push(self.backup_jar(&inst.name, plugin, j)?);
        }
        std::fs::rename(&src, &target).or_else(|_| {
            std::fs::copy(&src, &target)?;
            std::fs::remove_file(&src)
        })?;
        let mut note = format!("Restored backup {latest}. ");
        if !new_backups.is_empty() {
            note.push_str("The replaced version is now the newest backup (rolling back again re-applies it). ");
        }
        let (stop, boot, load_check) = self.maybe_restart(inst, restart, &info.name, &mut note).await?;
        Ok(DeployReport {
            plugin: info.name,
            version: info.version,
            file: filename,
            replaced,
            backups: new_backups,
            stop,
            boot,
            load_check,
            note,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_check() {
        let ok = "[10:00:00 INFO]: [LuckPerms] Loading server plugin LuckPerms v5.4\n[10:00:01 INFO]: [LuckPerms] Enabling LuckPerms v5.4\n";
        assert!(Manager::check_loaded(ok, "LuckPerms").loaded);
        let bad = "[10:00:01 INFO]: [LuckPerms] Enabling LuckPerms v5.4\n[10:00:02 ERROR]: Error occurred while enabling LuckPerms v5.4 (Is it up to date?)\njava.lang.X\n";
        assert!(!Manager::check_loaded(bad, "LuckPerms").loaded);
        assert!(!Manager::check_loaded("[10:00:00 INFO]: Done", "LuckPerms").loaded);
    }

    fn plugin_jar(path: &Path, name: &str, version: &str) {
        use std::io::Write;
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        z.start_file("plugin.yml", zip::write::SimpleFileOptions::default()).unwrap();
        write!(z, "name: {name}\nversion: '{version}'\nmain: a.B\n").unwrap();
        z.finish().unwrap();
    }

    #[tokio::test]
    async fn disabled_plugins_stay_disabled_through_update_and_rollback() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = crate::instance::tests::test_mgr(tmp.path());
        let dir = mgr.dir("lobby");
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        crate::instance::tests::fake_paper(&dir.join("server.jar"), "1.21.4");
        mgr.adopt("lobby", None, "2G", Some("25")).await.unwrap();
        let inst = mgr.get("lobby").unwrap();
        plugin_jar(&dir.join("plugins/A-1.jar"), "A", "1");
        let list = || mgr.installed_plugins("lobby").into_iter().map(|p| (p.file, p.disabled)).collect::<Vec<_>>();

        let id = mgr.plugin_identity("lobby", "A-1.jar").unwrap();
        assert_eq!(id.sha512.len(), 128);
        mgr.plugin_set_enabled(&inst, "a", false).unwrap();
        assert_eq!(list(), [("A-1.jar.disabled".to_string(), true)]);
        assert_eq!(mgr.plugin_identity("lobby", "A-1.jar.disabled").unwrap().sha512, id.sha512);
        assert!(mgr.plugin_set_enabled(&inst, "A", false).unwrap().contains("already"));

        mgr.plugin_remove(&inst, "A").unwrap();
        assert!(list().is_empty());
        let backups = mgr.plugin_backups("lobby", "A");
        assert!(backups.len() == 1 && backups[0].ends_with("__A-1.jar"), "{backups:?}");
        plugin_jar(&dir.join("plugins/A-2.jar.disabled"), "A", "2");
        mgr.plugin_rollback(&inst, "A", false).await.unwrap();
        assert_eq!(list(), [("A-1.jar.disabled".to_string(), true)]);

        // Another plugin uses the old version's file name by now: both stay as they are.
        let other = dir.join("plugins/A-2.jar.disabled");
        plugin_jar(&other, "B", "1");
        let before = std::fs::read(&other).unwrap();
        assert!(mgr.plugin_rollback(&inst, "A", false).await.unwrap_err().to_string().contains("different plugin"));
        assert_eq!(std::fs::read(&other).unwrap(), before);
        assert!(dir.join("plugins/A-1.jar.disabled").exists());
        std::fs::remove_file(&other).unwrap();

        // Enabling refuses to pick between two jars, or to replace a file.
        plugin_jar(&dir.join("plugins/A-3.jar"), "A", "3");
        assert!(mgr.plugin_set_enabled(&inst, "A", true).is_err());
        std::fs::remove_file(dir.join("plugins/A-3.jar")).unwrap();
        plugin_jar(&dir.join("plugins/A-1.jar"), "Other", "1");
        assert!(mgr.plugin_set_enabled(&inst, "A", true).is_err());
        std::fs::remove_file(dir.join("plugins/A-1.jar")).unwrap();
        mgr.plugin_set_enabled(&inst, "A", true).unwrap();
        assert_eq!(list(), [("A-1.jar".to_string(), false)]);
    }
}
