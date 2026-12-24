//! Plugin snapshots: the jars and text config files of all or some plugins, kept together in
//! one zip per snapshot under `backups/<instance>/snapshots/`, and put back from there.
//!
//! Only files the config editor would open are included. Databases and other binary data stay
//! out: they cannot be copied safely while the server runs, and are usually player data.
//!
//! Restoring never deletes config files that are not in the snapshot. A snapshot of the state
//! before is taken first, so a restore can itself be undone.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::{Instance, Manager, files::is_config_file, plugins::refuse_other_plugin};
use crate::util;

const MANIFEST: &str = "snapshot.json";
/// Unpacked size and file count of one snapshot.
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_FILES: usize = 50_000;
const MAX_LABEL: usize = 80;
/// Folders in `plugins/` that belong to the server, not to a plugin.
const SERVER_FOLDERS: &[&str] = &["update", ".paper-remapped"];
/// Holds the unpacked files of a restore until all of them are there.
const STAGING: &str = ".align-restore";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapPlugin {
    pub name: String,
    pub version: Option<String>,
    /// File names in `plugins/`.
    pub jars: Vec<String>,
    /// Its data folder in `plugins/`, when it had one.
    pub folder: Option<String>,
    /// Number of config files in it.
    pub configs: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub id: String,
    pub created_at: String,
    pub label: String,
    /// Taken by Align before a restore: the id of the snapshot that was restored.
    pub before: Option<String>,
    /// Every plugin, and the folders in `plugins/` that belong to none.
    pub whole: bool,
    pub plugins: Vec<SnapPlugin>,
    /// Config files of no installed plugin (only with `whole`).
    pub other_configs: usize,
    /// Size of the zip.
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Serialize)]
pub struct RestoreReport {
    pub plugins: Vec<String>,
    pub configs: usize,
    /// Jars that were in `plugins/` and are gone now.
    pub removed_jars: Vec<String>,
    /// Snapshot of the state before.
    pub before: Option<String>,
}

fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 32 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        bail!("invalid snapshot id '{id}'");
    }
    Ok(())
}

/// Config files under `dir`, as paths relative to `base`; symbolic links are not followed.
fn configs(base: &Path, dir: &Path, out: &mut BTreeMap<String, PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let (ft, p) = (e.file_type()?, e.path());
        if ft.is_dir() {
            configs(base, &p, out)?;
        } else if ft.is_file() && is_config_file(&p) {
            let rel = p.strip_prefix(base)?.to_str().with_context(|| format!("file name is not UTF-8: {}", p.display()))?;
            out.insert(rel.replace('\\', "/"), p);
            if out.len() > MAX_FILES {
                bail!("more than {MAX_FILES} files; pick fewer plugins");
            }
        }
    }
    Ok(())
}

/// The data folder of a plugin: Bukkit uses the plugin's name (spaces as '_'), Velocity its id.
fn data_folder(folders: &[String], plugin: &str) -> Option<String> {
    let name = plugin.replace(' ', "_");
    folders
        .iter()
        .find(|f| **f == name)
        .or_else(|| folders.iter().find(|f| f.eq_ignore_ascii_case(&name)))
        .cloned()
}

fn read_manifest(path: &Path) -> Result<Snapshot> {
    let mut z = ZipArchive::new(File::open(path)?)?;
    let mut s: Snapshot = serde_json::from_reader(z.by_name(MANIFEST)?)?;
    s.id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    s.size = std::fs::metadata(path)?.len();
    Ok(s)
}

/// A path from the zip, only if it is a plain relative one.
fn plain(rel: &str) -> Result<&Path> {
    let p = Path::new(rel);
    if rel.is_empty() || rel.contains('\\') || !p.components().all(|c| matches!(c, Component::Normal(_))) {
        bail!("the snapshot holds a bad path: '{rel}'");
    }
    Ok(p)
}

/// The file must be written where it says, not through a link or over a folder.
fn check_target(root: &Path, rel: &Path) -> Result<()> {
    let mut p = root.to_path_buf();
    let mut parts = rel.components().peekable();
    while let Some(c) = parts.next() {
        p.push(c);
        let Ok(md) = std::fs::symlink_metadata(&p) else { return Ok(()) };
        let last = parts.peek().is_none();
        if md.is_symlink() || (last && !md.is_file()) || (!last && !md.is_dir()) {
            bail!("plugins/{} cannot be restored: {} is not a regular {}", rel.display(), p.display(), if last { "file" } else { "folder" });
        }
    }
    Ok(())
}

/// Removes the half-done file or folder unless the work was finished.
struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = if self.0.is_dir() { std::fs::remove_dir_all(&self.0) } else { std::fs::remove_file(&self.0) };
    }
}

impl Manager {
    fn snapshot_dir(&self, inst: &str) -> PathBuf {
        self.paths.backups_dir(inst).join("snapshots")
    }

    fn snapshot_path(&self, inst: &str, id: &str) -> Result<PathBuf> {
        check_id(id)?;
        let p = self.snapshot_dir(inst).join(format!("{id}.zip"));
        if !p.is_file() {
            bail!("snapshot '{id}' of '{inst}' does not exist");
        }
        Ok(p)
    }

    /// Newest first. An unreadable file is left out, with a warning in the agent's log.
    pub fn snapshots(&self, inst: &str) -> Vec<Snapshot> {
        let mut v: Vec<Snapshot> = std::fs::read_dir(self.snapshot_dir(inst))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "zip"))
            .filter_map(|p| read_manifest(&p).inspect_err(|e| tracing::warn!("snapshot {}: {e:#}", p.display())).ok())
            .collect();
        v.sort_by(|a, b| b.id.cmp(&a.id));
        v
    }

    /// Snapshot the named plugins, or everything in `plugins/` without names.
    pub fn snapshot_create(&self, inst: &Arc<Instance>, names: Option<&[String]>, label: &str) -> Result<Snapshot> {
        let label = label.trim();
        if label.chars().count() > MAX_LABEL || label.chars().any(char::is_control) {
            bail!("the note must be a single line of at most {MAX_LABEL} characters");
        }
        self.write_snapshot(&inst.name, names, label, None)?
            .with_context(|| format!("'{}' has no plugins or plugin config files", inst.name))
    }

    /// `None` when there is nothing to keep.
    fn write_snapshot(&self, inst: &str, names: Option<&[String]>, label: &str, before: Option<&str>) -> Result<Option<Snapshot>> {
        let root = self.plugins_dir(inst);
        let mut folders = Vec::new();
        let mut files = BTreeMap::new();
        for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let ft = e.file_type()?;
            if ft.is_dir() && name != STAGING && !SERVER_FOLDERS.contains(&name.as_str()) {
                folders.push(name);
            } else if ft.is_file() && names.is_none() && is_config_file(&e.path()) {
                files.insert(name, e.path());
            }
        }
        folders.sort();

        let mut plugins: Vec<SnapPlugin> = Vec::new();
        let mut taken = BTreeSet::new();
        for p in self.installed_plugins(inst) {
            if names.is_some_and(|n| !n.iter().any(|n| n.eq_ignore_ascii_case(&p.name))) {
                continue;
            }
            files.insert(p.file.clone(), root.join(&p.file));
            if let Some(s) = plugins.iter_mut().find(|s| s.name.eq_ignore_ascii_case(&p.name)) {
                s.jars.push(p.file);
                continue;
            }
            let folder = data_folder(&folders, &p.name);
            let mut found = BTreeMap::new();
            if let Some(f) = &folder {
                configs(&root, &root.join(f), &mut found)?;
                taken.insert(f.clone());
            }
            plugins.push(SnapPlugin { name: p.name, version: p.version, jars: vec![p.file], folder, configs: found.len() });
            files.append(&mut found);
        }
        for n in names.unwrap_or_default() {
            if !plugins.iter().any(|p| p.name.eq_ignore_ascii_case(n)) {
                bail!("plugin '{n}' is not installed in '{inst}'");
            }
        }
        if names.is_none() {
            for f in folders.iter().filter(|f| !taken.contains(*f)) {
                configs(&root, &root.join(f), &mut files)?;
            }
        }
        if files.is_empty() {
            return Ok(None);
        }
        let (mut total, mut jars) = (0, 0);
        for p in files.values() {
            total += std::fs::metadata(p)?.len();
        }
        for p in &plugins {
            jars += p.jars.len();
        }
        if files.len() > MAX_FILES || total > MAX_BYTES {
            bail!(
                "{} files with {} MB are too much for one snapshot (at most {MAX_FILES} files, {} MB); pick fewer plugins",
                files.len(),
                total / 1024 / 1024,
                MAX_BYTES / 1024 / 1024
            );
        }

        let mut snap = Snapshot {
            id: String::new(),
            created_at: util::now_rfc3339(),
            label: label.to_string(),
            before: before.map(String::from),
            whole: names.is_none(),
            other_configs: files.len() - jars - plugins.iter().map(|p| p.configs).sum::<usize>(),
            plugins,
            size: 0,
        };
        let dir = self.snapshot_dir(inst);
        std::fs::create_dir_all(&dir)?;
        let part = dir.join(format!(".{}.part", uuid::Uuid::new_v4().simple()));
        let _cleanup = Cleanup(part.clone());
        let mut z = ZipWriter::new(File::create(&part)?);
        util::set_private(&part);
        // Jars are compressed already.
        let base = SimpleFileOptions::default();
        z.start_file(MANIFEST, base)?;
        z.write_all(&serde_json::to_vec_pretty(&snap)?)?;
        for (rel, p) in &files {
            let method = if is_config_file(p) { CompressionMethod::Deflated } else { CompressionMethod::Stored };
            #[allow(unused_mut)]
            let mut o = base.compression_method(method);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                o = o.unix_permissions(std::fs::metadata(p)?.permissions().mode() & 0o777);
            }
            z.start_file(format!("plugins/{rel}"), o)?;
            std::io::copy(&mut File::open(p).with_context(|| format!("plugins/{rel}"))?, &mut z)?;
        }
        z.finish()?.sync_all()?;
        let path = loop {
            let p = dir.join(format!("{}.zip", util::stamp()));
            if !p.exists() {
                break p;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        std::fs::rename(&part, &path)?;
        snap.id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        snap.size = std::fs::metadata(&path)?.len();
        Ok(Some(snap))
    }

    /// Put the named plugins of a snapshot back, or all of it without names. Plugins and
    /// config files that are not in the snapshot stay as they are.
    pub fn snapshot_restore(&self, inst: &Arc<Instance>, id: &str, names: Option<&[String]>) -> Result<RestoreReport> {
        if inst.proc().is_some() {
            bail!("'{}' is running; stop it first (plugins write their config files when they stop)", inst.name);
        }
        let path = self.snapshot_path(&inst.name, id)?;
        let snap = read_manifest(&path)?;
        let plugins: Vec<&SnapPlugin> =
            snap.plugins.iter().filter(|p| names.is_none_or(|n| n.iter().any(|n| n.eq_ignore_ascii_case(&p.name)))).collect();
        for n in names.unwrap_or_default() {
            if !plugins.iter().any(|p| p.name.eq_ignore_ascii_case(n)) {
                bail!("plugin '{n}' is not in snapshot '{id}'");
            }
        }
        if names.is_some() && plugins.is_empty() {
            bail!("no plugins chosen");
        }
        let jars: BTreeSet<&str> = plugins.iter().flat_map(|p| &p.jars).map(String::as_str).collect();
        let wanted = |rel: &str| {
            names.is_none()
                || jars.contains(rel)
                || rel.split_once('/').is_some_and(|(top, _)| plugins.iter().any(|p| p.folder.as_deref() == Some(top)))
        };

        // Unpack and check everything first; until then nothing in plugins/ changes.
        let root = self.plugins_dir(&inst.name);
        std::fs::create_dir_all(&root)?;
        let staging = root.join(STAGING);
        if staging.exists() {
            std::fs::remove_dir_all(&staging)?;
        }
        std::fs::create_dir(&staging)?;
        let _cleanup = Cleanup(staging.clone());
        let mut files: Vec<PathBuf> = Vec::new();
        let mut z = ZipArchive::new(File::open(&path)?)?;
        for i in 0..z.len() {
            let mut e = z.by_index(i)?;
            let Some(rel) = e.name()?.strip_prefix("plugins/").map(String::from) else { continue };
            if !wanted(&rel) {
                continue;
            }
            let rel = plain(&rel)?.to_path_buf();
            check_target(&root, &rel)?;
            let to = staging.join(&rel);
            std::fs::create_dir_all(to.parent().context("bad path")?)?;
            let mut f = File::create(&to)?;
            // Reading to the end also checks the CRC.
            std::io::copy(&mut e, &mut f).with_context(|| format!("snapshot file {}", rel.display()))?;
            #[cfg(unix)]
            if let Some(mode) = e.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))?;
            }
            files.push(rel);
        }
        let proxy = self.is_proxy(&inst.name);
        let mut old = Vec::new();
        for p in &plugins {
            for jar in &p.jars {
                if !staging.join(plain(jar)?).is_file() {
                    bail!("{jar} is missing from snapshot '{id}'");
                }
                refuse_other_plugin(&root.join(jar), proxy, &p.name)?;
            }
            old.extend(self.jars_of_plugin(&inst.name, &p.name));
        }
        old.retain(|j| j.file_name().and_then(|n| n.to_str()).is_none_or(|n| !jars.contains(n)));

        let before = self.write_snapshot(&inst.name, None, "", Some(id))?.map(|s| s.id);
        let moved = (|| -> Result<()> {
            // The restored jar is in place before the current one goes.
            for rel in &files {
                let to = root.join(rel);
                std::fs::create_dir_all(to.parent().context("bad path")?)?;
                std::fs::rename(staging.join(rel), &to).with_context(|| format!("plugins/{}", rel.display()))?;
            }
            for j in &old {
                std::fs::remove_file(j).with_context(|| j.display().to_string())?;
            }
            Ok(())
        })();
        if let Err(e) = moved {
            bail!(
                "the restore stopped halfway: {e:#}. The state before it is in snapshot '{}'",
                before.as_deref().unwrap_or("(none)")
            );
        }
        Ok(RestoreReport {
            plugins: plugins.iter().map(|p| p.name.clone()).collect(),
            configs: files.len() - jars.len(),
            removed_jars: old.iter().filter_map(|j| Some(j.file_name()?.to_string_lossy().into_owned())).collect(),
            before,
        })
    }

    pub fn snapshot_delete(&self, inst: &str, id: &str) -> Result<String> {
        std::fs::remove_file(self.snapshot_path(inst, id)?)?;
        Ok(format!("deleted snapshot '{id}' of '{inst}'"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instance::plugins::tests::plugin_jar;

    async fn server(dir: &Path) -> (Arc<Manager>, Arc<Instance>, PathBuf) {
        let mgr = crate::instance::tests::test_mgr(dir);
        let root = mgr.dir("lobby").join("plugins");
        std::fs::create_dir_all(root.join("A/lang")).unwrap();
        std::fs::create_dir_all(root.join("Loose")).unwrap();
        crate::instance::tests::fake_paper(&mgr.dir("lobby").join("server.jar"), "1.21.4");
        mgr.adopt("lobby", None, "2G", Some("25")).await.unwrap();
        plugin_jar(&root.join("A-1.jar"), "A", "1");
        plugin_jar(&root.join("B-1.jar.disabled"), "B", "1");
        std::fs::write(root.join("A/config.yml"), "one").unwrap();
        std::fs::write(root.join("A/lang/en.yml"), "hi").unwrap();
        std::fs::write(root.join("A/data.db"), "binary").unwrap();
        std::fs::write(root.join("Loose/x.json"), "{}").unwrap();
        let inst = mgr.get("lobby").unwrap();
        (mgr, inst, root)
    }

    #[tokio::test]
    async fn whole_snapshot_comes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (mgr, inst, root) = server(tmp.path()).await;
        let s = mgr.snapshot_create(&inst, None, " before update ").unwrap();
        assert_eq!((s.label.as_str(), s.whole, s.plugins.len(), s.plugins[0].configs, s.other_configs), ("before update", true, 2, 2, 1));

        // Updated, changed, turned on, removed, and something new.
        std::fs::remove_file(root.join("A-1.jar")).unwrap();
        plugin_jar(&root.join("A-2.jar"), "A", "2");
        std::fs::rename(root.join("B-1.jar.disabled"), root.join("B-1.jar")).unwrap();
        plugin_jar(&root.join("C-1.jar"), "C", "1");
        std::fs::write(root.join("A/config.yml"), "two").unwrap();
        std::fs::write(root.join("A/data.db"), "newer").unwrap();
        std::fs::write(root.join("A/new.yml"), "new").unwrap();
        std::fs::remove_dir_all(root.join("Loose")).unwrap();

        let r = mgr.snapshot_restore(&inst, &s.id, None).unwrap();
        assert_eq!((r.plugins.len(), r.configs), (2, 3));
        let jars: Vec<_> = mgr.installed_plugins("lobby").into_iter().map(|p| p.file).collect();
        assert_eq!(jars, ["A-1.jar", "B-1.jar.disabled", "C-1.jar"]);
        let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap();
        assert_eq!((read("A/config.yml").as_str(), read("Loose/x.json").as_str()), ("one", "{}"));
        // Not in the snapshot: left alone.
        assert_eq!((read("A/data.db").as_str(), read("A/new.yml").as_str()), ("newer", "new"));
        assert!(!root.join(STAGING).exists());

        // The restore can be undone.
        let list = mgr.snapshots("lobby");
        assert_eq!((list.len(), list[0].before.as_deref()), (2, Some(s.id.as_str())));
        mgr.snapshot_restore(&inst, &r.before.unwrap(), None).unwrap();
        assert!(root.join("A-2.jar").exists() && !root.join("A-1.jar").exists());
        assert_eq!(read("A/config.yml"), "two");
        assert!(root.join("B-1.jar").exists() && !root.join("B-1.jar.disabled").exists());

        mgr.snapshot_delete("lobby", &s.id).unwrap();
        assert!(mgr.snapshot_restore(&inst, &s.id, None).is_err());
    }

    #[tokio::test]
    async fn chosen_plugins_only() {
        let tmp = tempfile::tempdir().unwrap();
        let (mgr, inst, root) = server(tmp.path()).await;
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(mgr.snapshot_create(&inst, Some(&names(&["Nope"])), "").is_err());
        let s = mgr.snapshot_create(&inst, Some(&names(&["a"])), "").unwrap();
        assert_eq!((s.plugins.len(), s.other_configs, s.whole), (1, 0, false));

        let all = mgr.snapshot_create(&inst, None, "").unwrap();
        std::fs::write(root.join("A/config.yml"), "two").unwrap();
        std::fs::write(root.join("Loose/x.json"), "[]").unwrap();
        std::fs::remove_file(root.join("B-1.jar.disabled")).unwrap();
        mgr.snapshot_restore(&inst, &all.id, Some(&names(&["A"]))).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("A/config.yml")).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(root.join("Loose/x.json")).unwrap(), "[]");
        assert!(!root.join("B-1.jar.disabled").exists());
    }

    #[tokio::test]
    async fn refused_restores_change_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let (mgr, inst, root) = server(tmp.path()).await;
        let s = mgr.snapshot_create(&inst, None, "").unwrap();
        // The jar's file name belongs to another plugin by now.
        plugin_jar(&root.join("A-1.jar"), "Other", "1");
        std::fs::write(root.join("A/config.yml"), "two").unwrap();
        assert!(mgr.snapshot_restore(&inst, &s.id, None).unwrap_err().to_string().contains("different plugin"));
        // A damaged zip.
        let zip = mgr.snapshot_dir("lobby").join(format!("{}.zip", s.id));
        let mut bytes = std::fs::read(&zip).unwrap();
        plugin_jar(&root.join("A-1.jar"), "A", "1");
        let at = bytes.windows(9).position(|w| w == b"A-1.jar\x50\x4b" as &[u8]).unwrap_or(0) + 60;
        bytes[at] ^= 0xff;
        std::fs::write(&zip, bytes).unwrap();
        assert!(mgr.snapshot_restore(&inst, &s.id, None).is_err());
        assert_eq!(std::fs::read_to_string(root.join("A/config.yml")).unwrap(), "two");
        assert!(!root.join(STAGING).exists());
        for id in ["../x", "", "a/b"] {
            assert!(mgr.snapshot_delete("lobby", id).is_err());
        }
        assert!(plain("../x").is_err() && plain("/x").is_err() && plain("A/config.yml").is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_are_not_followed_and_modes_are_kept() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (mgr, inst, root) = server(tmp.path()).await;
        std::fs::set_permissions(root.join("A/config.yml"), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(tmp.path(), root.join("A/out")).unwrap();
        let s = mgr.snapshot_create(&inst, None, "").unwrap();
        assert_eq!(s.plugins[0].configs, 2);
        std::fs::set_permissions(root.join("A/config.yml"), std::fs::Permissions::from_mode(0o644)).unwrap();
        mgr.snapshot_restore(&inst, &s.id, None).unwrap();
        assert_eq!(std::fs::metadata(root.join("A/config.yml")).unwrap().permissions().mode() & 0o777, 0o600);
        // The folder became a link: nothing is written through it.
        std::fs::rename(root.join("A"), tmp.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), root.join("A")).unwrap();
        assert!(mgr.snapshot_restore(&inst, &s.id, None).is_err());
    }
}
