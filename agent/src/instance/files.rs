//! Listing, reading and writing files inside an instance folder.

use std::{collections::VecDeque, path::Path, sync::Arc};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::{Instance, Manager, properties::MANAGED_PROPS};
use crate::{fsguard, text::{mask, props}, util};

pub const CONFIG_EXTS: &[&str] = &[
    "yml", "yaml", "json", "json5", "properties", "toml", "conf", "hocon", "cfg", "ini", "txt",
    "xml", "lang", "csv",
];
const MAX_READ: u64 = 512 * 1024;
const MAX_WRITE: usize = 1024 * 1024;
/// Entries in one listing, and from one folder below the listed one.
const MAX_LIST: usize = 5000;
const MAX_LIST_FOLDER: usize = 300;
/// Start of the note `file_read` puts above a file with masked values.
const READ_NOTE: &str = "# [align] ";

/// Drop the note `file_read` added, when a caller writes back what it read.
fn strip_read_note(s: &str) -> &str {
    match s.split_once('\n') {
        Some((first, rest)) if first.starts_with(READ_NOTE) && first.contains(mask::PLACEHOLDER) => rest,
        _ => s,
    }
}

fn is_heavy_dir(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    matches!(
        name,
        "logs" | "cache" | "libraries" | "versions" | "crash-reports" | ".paper-remapped" | "bundler" | "debug"
    ) || path.join("level.dat").exists()
}

pub(super) fn is_config_file(path: &Path) -> bool {
    path.extension()
        .and_then(|x| x.to_str())
        .is_some_and(|x| CONFIG_EXTS.contains(&x.to_ascii_lowercase().as_str()))
}

#[derive(Debug, Serialize)]
pub struct FileListing {
    pub path: String,
    pub entries: Vec<String>,
    pub truncated: bool,
    /// Folders of which not everything is listed ("" = the instance folder).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub truncated_in: Vec<String>,
}

impl Manager {
    /// `editable`: leave out files that cannot be edited as text.
    pub fn files_list(&self, inst: &Arc<Instance>, rel: &str, depth: usize, editable: bool) -> Result<FileListing> {
        let root = self.dir(&inst.name);
        let hidden = self.hidden_dir(inst);
        let start = fsguard::resolve(&root, rel)?;
        fsguard::check_hidden(&start, rel, hidden.as_deref())?;
        if !start.is_dir() {
            bail!("'{rel}' is not a folder");
        }
        let root_c = root.canonicalize()?;
        let mut out = FileListing {
            path: fsguard::rel_display(&root_c, &start),
            entries: Vec::new(),
            truncated: false,
            truncated_in: Vec::new(),
        };
        // Level by level, so that a folder full of files cannot push out what lies beside it.
        let mut queue = VecDeque::from([(start, 0)]);
        while let Some((dir, level)) = queue.pop_front() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            let limit = if level == 0 { MAX_LIST } else { MAX_LIST_FOLDER };
            let mut items: Vec<_> = rd.flatten().collect();
            items.sort_by_key(|e| e.file_name());
            let mut listed = 0;
            for e in items {
                let p = e.path();
                let Ok(ft) = e.file_type() else { continue };
                if !(ft.is_dir() || ft.is_file() && (!editable || is_config_file(&p))) || fsguard::is_hidden(&p, hidden.as_deref()) {
                    continue;
                }
                if listed >= limit || out.entries.len() >= MAX_LIST {
                    out.truncated = true;
                    out.truncated_in.push(fsguard::rel_display(&root_c, &dir));
                    break;
                }
                listed += 1;
                let rel = fsguard::rel_display(&root_c, &p);
                if ft.is_dir() {
                    let heavy = is_heavy_dir(&p);
                    out.entries.push(format!("{rel}/{}", if heavy { "  (not expanded)" } else { "" }));
                    if level + 1 < depth.clamp(1, 5) && !heavy {
                        queue.push_back((p, level + 1));
                    }
                } else {
                    let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                    out.entries.push(format!("{rel}  ({size} bytes)"));
                }
            }
        }
        Ok(out)
    }

    fn read_text(path: &Path, rel: &str) -> Result<String> {
        let md = std::fs::metadata(path).with_context(|| format!("'{rel}' not found"))?;
        if !md.is_file() {
            bail!("'{rel}' is not a regular file");
        }
        if md.len() > MAX_READ {
            bail!("'{rel}' is {} bytes; only files up to {MAX_READ} bytes can be read", md.len());
        }
        let b = std::fs::read(path)?;
        String::from_utf8(b).map_err(|_| anyhow::anyhow!("'{rel}' is not a UTF-8 text file"))
    }

    /// `mask_secrets` is false only for the SSH admin channel (the GUI); the Redactor still applies.
    pub fn file_read(&self, inst: &Arc<Instance>, rel: &str, mask_secrets: bool) -> Result<String> {
        let root = self.dir(&inst.name);
        let p = fsguard::resolve(&root, rel)?;
        fsguard::check_hidden(&p, rel, self.hidden_dir(inst).as_deref())?;
        let text = Self::read_text(&p, rel)?;
        let masked = if mask_secrets { mask::mask(&text) } else { text };
        let n = masked.matches(mask::PLACEHOLDER).count();
        let header = if n > 0 {
            format!(
                "{READ_NOTE}{n} sensitive value(s) shown as {}. Leave those lines unchanged when writing to keep the stored value, or replace them with a real new value.\n",
                mask::PLACEHOLDER
            )
        } else {
            String::new()
        };
        Ok(self.redactor.redact(&format!("{header}{masked}")))
    }

    fn check_writable(rel: &str, path: &Path) -> Result<()> {
        if !is_config_file(path) {
            bail!(
                "'{rel}': only text config files can be written ({}); use the plugin tools for jars",
                CONFIG_EXTS.join(", ")
            );
        }
        Ok(())
    }

    fn validate_managed(&self, inst: &Instance, rel_norm: &str, old: &str, new: &str) -> Result<()> {
        if rel_norm != "server.properties" {
            return Ok(());
        }
        let _ = inst;
        let forced = super::properties::FORCED_PROPS.iter().map(|(k, _)| k);
        for k in MANAGED_PROPS.iter().chain(forced) {
            if props::get(old, k) != props::get(new, k) {
                bail!("'{k}' in server.properties is managed by Align and cannot be changed");
            }
        }
        Ok(())
    }

    pub(super) fn backup_file(&self, inst: &Instance, rel_norm: &str, path: &Path) -> Result<Option<String>> {
        if !path.exists() {
            return Ok(None);
        }
        let dest = self
            .paths
            .backups_dir(&inst.name)
            .join("files")
            .join(util::stamp())
            .join(rel_norm);
        std::fs::create_dir_all(dest.parent().context("bad backup path")?)?;
        std::fs::copy(path, &dest)?;
        Ok(Some(
            dest.strip_prefix(&self.paths.root)
                .unwrap_or(&dest)
                .to_string_lossy()
                .replace('\\', "/"),
        ))
    }

    fn write_checked(&self, inst: &Arc<Instance>, rel: &str, masked_new: &str) -> Result<String> {
        if masked_new.len() > MAX_WRITE {
            bail!("content too large (max {MAX_WRITE} bytes)");
        }
        let root = self.dir(&inst.name);
        let p = fsguard::resolve(&root, rel)?;
        fsguard::check_hidden(&p, rel, self.hidden_dir(inst).as_deref())?;
        Self::check_writable(rel, &p)?;
        if p.is_dir() {
            bail!("'{rel}' is a folder");
        }
        let rel_norm = fsguard::rel_display(&root, &p);
        let old = if p.exists() { Self::read_text(&p, rel)? } else { String::new() };
        let new = mask::restore(strip_read_note(masked_new), &old)?;
        self.validate_managed(inst, &rel_norm, &old, &new)?;
        if new == old && p.exists() {
            return Ok(format!("'{rel_norm}' unchanged (content identical)"));
        }
        let backup = self.backup_file(inst, &rel_norm, &p)?;
        util::write_atomic(&p, new.as_bytes())?;
        self.note_write(inst, &rel_norm, backup.is_some().then_some(old.as_str()), &new);
        Ok(match backup {
            Some(b) => format!("wrote '{rel_norm}' ({} bytes); previous version backed up to {b}", new.len()),
            None => format!("created '{rel_norm}' ({} bytes)", new.len()),
        })
    }

    /// Delete a file or folder inside a plugin's data folder (`plugins/<plugin>/...`, or that
    /// folder itself), after copying it to the instance's backups. Plugin jars directly in
    /// `plugins/` go through plugin_remove; nothing outside `plugins/` can be deleted.
    pub fn file_delete(&self, inst: &Arc<Instance>, rel: &str) -> Result<String> {
        let root = self.dir(&inst.name);
        let p = fsguard::resolve(&root, rel)?;
        fsguard::check_hidden(&p, rel, self.hidden_dir(inst).as_deref())?;
        let rel_norm = fsguard::rel_display(&root, &p);
        check_deletable(&root, rel, &rel_norm, &p)?;
        let md = std::fs::symlink_metadata(&p)?;
        let backup_root = self.paths.backups_dir(&inst.name).join("files").join(util::stamp());
        let (files, bytes) = if md.is_dir() {
            let (n, b) = tree_size(&p)?;
            if b > MAX_DELETE_BACKUP {
                bail!(
                    "'{rel_norm}' holds {} MB; at most {} MB can be backed up and deleted at once",
                    b / 1024 / 1024,
                    MAX_DELETE_BACKUP / 1024 / 1024
                );
            }
            copy_tree(&p, &backup_root.join(&rel_norm))?;
            std::fs::remove_dir_all(&p)?;
            (n, b)
        } else {
            let dest = backup_root.join(&rel_norm);
            std::fs::create_dir_all(dest.parent().context("bad backup path")?)?;
            std::fs::copy(&p, &dest)?;
            std::fs::remove_file(&p)?;
            (1, md.len())
        };
        let shown = backup_root.join(&rel_norm);
        let shown = shown.strip_prefix(&self.paths.root).unwrap_or(&shown).to_string_lossy().replace('\\', "/");
        Ok(format!(
            "deleted '{rel_norm}' ({files} file(s), {bytes} bytes); backed up to {shown}. A running plugin may recreate it; restart or reload the plugin if needed"
        ))
    }

    pub fn file_write(&self, inst: &Arc<Instance>, rel: &str, content: &str) -> Result<String> {
        self.write_checked(inst, rel, content)
    }

    /// Last `lines` log entries of `logs/latest.log`, optionally filtered. With `colors` and a
    /// running instance they come from the live console output instead, with its ANSI colors
    /// (latest.log has none).
    #[allow(clippy::too_many_arguments)]
    pub fn logs_tail(
        &self,
        inst: &Arc<Instance>,
        lines: usize,
        min_level: crate::text::logs::Level,
        plugin: Option<&str>,
        contains: Option<&str>,
        colors: bool,
    ) -> Result<String> {
        use std::io::{Read, Seek, SeekFrom};
        const WINDOW: u64 = 4 * 1024 * 1024;
        let p = self.dir(&inst.name).join("logs").join("latest.log");
        let live = if colors { inst.proc() } else { None };
        let (source, text) = if let Some(proc) = live {
            ("console", proc.tail_raw(super::process::RECENT_LINES).join("\n"))
        } else if p.exists() {
            let mut f = std::fs::File::open(&p)?;
            let len = f.metadata()?.len();
            let start = len.saturating_sub(WINDOW);
            f.seek(SeekFrom::Start(start))?;
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            let s = String::from_utf8_lossy(&buf).into_owned();
            let s = if start > 0 {
                s.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or(s)
            } else {
                s
            };
            ("logs/latest.log", s)
        } else if let Some(proc) = inst.proc() {
            ("console", proc.tail(super::process::RECENT_LINES).join("\n"))
        } else {
            bail!("instance '{}' has no log yet (it has never been started)", inst.name);
        };
        let filter = crate::text::logs::Filter { min_level, plugin, contains };
        let entries = crate::text::logs::filter(crate::text::logs::entries(&text), &filter);
        let n = lines.clamp(1, 1000);
        let total = entries.len();
        let picked: Vec<String> = entries
            .iter()
            .skip(total.saturating_sub(n))
            .map(|e| if colors { crate::text::logs::shorten_raw(e, 20) } else { crate::text::logs::shorten(e, 20) })
            .collect();
        let body = if picked.is_empty() {
            "(no matching log entries)".to_string()
        } else {
            picked.join("\n")
        };
        let out = format!(
            "# {source}: showing {} of {} matching entries\n{}",
            picked.len(),
            total,
            body
        );
        Ok(self.redactor.redact(&util::truncate_tail(&out, 48 * 1024)))
    }

    /// Replace one exact occurrence of `old` in the masked view of the file.
    pub fn file_edit(&self, inst: &Arc<Instance>, rel: &str, old: &str, new: &str, mask_secrets: bool) -> Result<String> {
        if old.is_empty() {
            bail!("old_string must not be empty");
        }
        let root = self.dir(&inst.name);
        let p = fsguard::resolve(&root, rel)?;
        fsguard::check_hidden(&p, rel, self.hidden_dir(inst).as_deref())?;
        let current = Self::read_text(&p, rel)?;
        let masked = if mask_secrets { mask::mask(&current) } else { current };
        let n = masked.matches(old).count();
        if n != 1 {
            bail!("old_string must match exactly once in '{rel}' (as shown by file_read), found {n} matches");
        }
        let updated = masked.replacen(old, new, 1);
        self.write_checked(inst, rel, &updated)
    }
}

/// Folders deleted with file_delete are copied to backups first; larger ones are refused.
const MAX_DELETE_BACKUP: u64 = 256 * 1024 * 1024;

/// Only `plugins/<plugin>` and what is inside it, reached without any symbolic link (so a
/// link cannot point the delete at the world or another folder).
fn check_deletable(root: &Path, rel: &str, rel_norm: &str, p: &Path) -> Result<()> {
    let parts: Vec<&str> = rel_norm.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 || parts[0] != "plugins" {
        bail!("'{rel}': only files and folders inside a plugin's data folder (plugins/<plugin>/...) can be deleted");
    }
    let lexical = parts.iter().fold(root.canonicalize()?, |acc, c| acc.join(c));
    let md = std::fs::symlink_metadata(&lexical).with_context(|| format!("'{rel}' does not exist"))?;
    if md.file_type().is_symlink() || lexical != p {
        bail!("'{rel}' is or goes through a symbolic link; it is not deleted");
    }
    if parts.len() == 2 && !md.is_dir() {
        bail!("'{rel}' is a plugin jar or file directly in plugins/; use plugin_remove for plugins");
    }
    Ok(())
}

/// File count and total size of a folder, without following symbolic links.
fn tree_size(dir: &Path) -> Result<(usize, u64)> {
    let (mut n, mut b) = (0usize, 0u64);
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let ft = e.file_type()?;
        if ft.is_dir() {
            let (n2, b2) = tree_size(&e.path())?;
            n += n2;
            b += b2;
        } else if ft.is_file() {
            n += 1;
            b += e.metadata()?.len();
        }
    }
    Ok((n, b))
}

/// Copy a folder; symbolic links inside it are skipped (remove_dir_all removes the link only).
fn copy_tree(src: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let ft = e.file_type()?;
        let to = dest.join(e.file_name());
        if ft.is_dir() {
            copy_tree(&e.path(), &to)?;
        } else if ft.is_file() {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletable_only_inside_plugin_folders() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir_all(root.join("plugins/matrix/motd/old")).unwrap();
        std::fs::write(root.join("plugins/matrix/motd/old/a.yml"), "x").unwrap();
        std::fs::write(root.join("plugins/Matrix.jar"), "jar").unwrap();
        std::fs::create_dir_all(root.join("world")).unwrap();
        std::fs::write(root.join("server.properties"), "a=b").unwrap();
        let ok = |rel: &str| {
            let p = fsguard::resolve(root, rel).unwrap();
            check_deletable(root, rel, &fsguard::rel_display(root, &p), &p)
        };
        assert!(ok("plugins/matrix/motd/old").is_ok());
        assert!(ok("plugins/matrix/motd/old/a.yml").is_ok());
        assert!(ok("plugins/matrix").is_ok());
        for bad in ["plugins", "plugins/Matrix.jar", "world", "server.properties", ""] {
            assert!(ok(bad).is_err(), "{bad} should not be deletable");
        }
        assert!(ok("plugins/matrix/missing").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn delete_refuses_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir_all(root.join("plugins/p")).unwrap();
        std::fs::create_dir_all(root.join("world")).unwrap();
        std::os::unix::fs::symlink(root.join("world"), root.join("plugins/p/w")).unwrap();
        let p = fsguard::resolve(root, "plugins/p/w").unwrap();
        assert!(check_deletable(root, "plugins/p/w", &fsguard::rel_display(root, &p), &p).is_err());
    }

    #[tokio::test]
    async fn a_full_folder_does_not_hide_the_others() {
        use crate::instance::tests::{fake_paper, test_mgr};
        let d = tempfile::tempdir().unwrap();
        let mgr = test_mgr(d.path());
        let root = mgr.dir("s");
        std::fs::create_dir_all(root.join("bluemap/web")).unwrap();
        std::fs::create_dir_all(root.join("plugins/x")).unwrap();
        fake_paper(&root.join("server.jar"), "1.21.4");
        for i in 0..MAX_LIST_FOLDER + 1 {
            std::fs::write(root.join(format!("bluemap/web/{i}.json")), "").unwrap();
            std::fs::write(root.join(format!("bluemap/web/{i}.png")), "").unwrap();
        }
        std::fs::write(root.join("plugins/x/config.yml"), "a: 1").unwrap();
        std::fs::write(root.join("server.properties"), "a=b").unwrap();
        mgr.adopt("s", None, "2G", Some("25")).await.unwrap();
        mgr.rescan();
        let inst = mgr.get("s").unwrap();
        let l = mgr.files_list(&inst, "", 5, true).unwrap();
        for want in ["server.properties  (3 bytes)", "plugins/x/config.yml  (4 bytes)", "bluemap/web/0.json  (0 bytes)"] {
            assert!(l.entries.iter().any(|e| e == want), "{want}");
        }
        assert!(!l.entries.iter().any(|e| e.contains(".png") || e.contains(".jar")));
        assert!(l.truncated);
        assert_eq!(l.truncated_in, ["bluemap/web"]);
        // Listed itself, the folder shows everything.
        let l = mgr.files_list(&inst, "bluemap/web", 5, true).unwrap();
        assert_eq!((l.entries.len(), l.truncated), (MAX_LIST_FOLDER + 1, false));
        assert!(mgr.files_list(&inst, "", 1, false).unwrap().entries.iter().any(|e| e.starts_with("server.jar")));
    }

    #[test]
    fn copy_and_size_of_a_tree() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("s");
        std::fs::create_dir_all(src.join("x/y")).unwrap();
        std::fs::write(src.join("a"), "12").unwrap();
        std::fs::write(src.join("x/y/b"), "345").unwrap();
        assert_eq!(tree_size(&src).unwrap(), (2, 5));
        copy_tree(&src, &d.path().join("c")).unwrap();
        assert_eq!(std::fs::read_to_string(d.path().join("c/x/y/b")).unwrap(), "345");
    }

    #[test]
    fn read_note_is_dropped_on_write() {
        let note = format!("{READ_NOTE}1 sensitive value(s) shown as {}. Leave ...\n", mask::PLACEHOLDER);
        assert_eq!(strip_read_note(&format!("{note}a: 1\n")), "a: 1\n");
        // Only the service's own note, and only on the first line.
        assert_eq!(strip_read_note("# [align] my comment\na: 1\n"), "# [align] my comment\na: 1\n");
        let later = format!("x: 1\n{note}");
        assert_eq!(strip_read_note(&later), later);
    }
}

