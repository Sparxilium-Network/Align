//! file_download: stage files from an instance folder for an HTTP GET by the agent.
//!
//! Every requested path is resolved with [`fsguard::resolve`], so nothing outside the
//! instance folder can be reached (no absolute paths, no `..`, no symlink escapes).
//! Directory walks never follow symlinks. One regular file is staged as-is; several
//! files or any directory become a zip. Text config files are masked the same way as
//! file_read. Staged downloads expire after 24h.

use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Instance, Manager};
use crate::{fsguard, text::mask, util};

pub const DOWNLOAD_TTL: Duration = Duration::from_secs(24 * 3600);
/// Total size of the selected files (before compression).
const MAX_TOTAL: u64 = 2 * 1024 * 1024 * 1024;
const MAX_FILES: usize = 50_000;
const MAX_PATHS: usize = 100;
/// When secrets are masked: text files up to this size; larger ones are rejected, not sent raw.
const MAX_MASKED_TEXT: u64 = 32 * 1024 * 1024;

/// Extensions treated as text config/log files and masked like file_read.
const TEXT_EXT: &[&str] = &[
    "properties", "yml", "yaml", "json", "json5", "conf", "cfg", "toml", "ini", "txt", "log", "xml",
    "env", "hocon", "sk", "md", "csv", "lang",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadMeta {
    pub download_id: String,
    pub filename: String,
    /// "file" or "zip"
    pub kind: String,
    pub instance: String,
    pub size: u64,
    pub sha256: String,
    pub files: usize,
    pub created_by: String,
    pub created_at: String,
    /// Staged without masking (SSH admin channel only); `GET /download` refuses it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unmasked: bool,
}

#[derive(Debug, Serialize)]
pub struct DownloadReport {
    #[serde(flatten)]
    pub meta: DownloadMeta,
    /// Paths inside the archive (or the single file), relative to the instance folder.
    pub contents: Vec<String>,
    /// Number of sensitive values replaced by the mask placeholder.
    pub masked_values: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    pub expires_in_hours: u64,
    pub how_to_download: String,
    pub note: String,
}

pub struct Downloads {
    dir: PathBuf,
}

impl Downloads {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn check_id(id: &str) -> Result<()> {
        if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("invalid download_id");
        }
        Ok(())
    }

    fn data_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.bin"))
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    pub fn get(&self, id: &str) -> Result<(DownloadMeta, PathBuf)> {
        Self::check_id(id)?;
        let meta: DownloadMeta = std::fs::read(self.meta_path(id))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .with_context(|| format!("download '{id}' not found (downloads expire after 24h)"))?;
        let p = self.data_path(id);
        if !p.is_file() {
            bail!("download '{id}' not found");
        }
        Ok((meta, p))
    }

    /// Remove expired downloads and stale partial files.
    pub fn cleanup(&self) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for e in rd.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .map(|m| now.duration_since(m).unwrap_or_default() > DOWNLOAD_TTL)
                .unwrap_or(false);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Secret files without a text extension; masked and redacted like text instead of sent raw.
const SECRET_FILES: &[&str] = &["forwarding.secret"];

fn is_text(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| SECRET_FILES.contains(&n))
        || p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| TEXT_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

/// Collect regular files under `start` without following symlinks.
/// `hidden` (a proxy's servers/ folder) is left out silently.
fn collect(
    root: &Path,
    start: &Path,
    out: &mut Vec<PathBuf>,
    skipped: &mut Vec<String>,
    hidden: Option<&Path>,
) -> Result<()> {
    let md = std::fs::symlink_metadata(start)?;
    let ft = md.file_type();
    if ft.is_symlink() {
        // Top-level symlinks were already checked by fsguard; inside walks they are skipped.
        if start.starts_with(root) && start != root {
            skipped.push(format!("{} (symlink)", fsguard::rel_display(root, start)));
        }
        return Ok(());
    }
    if ft.is_file() {
        if !out.iter().any(|p| p == start) {
            out.push(start.to_path_buf());
        }
        return Ok(());
    }
    if !ft.is_dir() {
        skipped.push(format!("{} (not a regular file)", fsguard::rel_display(root, start)));
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(start)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        if out.len() > MAX_FILES {
            bail!("more than {MAX_FILES} files selected; pick smaller folders");
        }
        let p = e.path();
        if hidden.is_some_and(|h| p == h) {
            continue;
        }
        collect(root, &p, out, skipped, hidden)?;
    }
    Ok(())
}

/// Write a file into the download: text files are masked, others are streamed as-is.
/// Returns the number of masked values.
fn copy_into(p: &Path, rel: &str, redact: &dyn Fn(&str) -> String, mask_secrets: bool, w: &mut dyn Write) -> Result<usize> {
    let md = std::fs::metadata(p)?;
    if is_text(p) {
        if !mask_secrets {
            // Line by line, so a log of any size goes through.
            let mut r = BufReader::new(std::fs::File::open(p)?);
            let mut line = Vec::new();
            while r.read_until(b'\n', &mut line)? > 0 {
                match std::str::from_utf8(&line) {
                    Ok(t) => w.write_all(redact(t).as_bytes())?,
                    Err(_) => w.write_all(&line)?,
                }
                line.clear();
            }
            return Ok(0);
        }
        if md.len() > MAX_MASKED_TEXT {
            bail!(
                "'{rel}' is a text file over {} MB; it cannot be masked and is not sent raw",
                MAX_MASKED_TEXT / 1024 / 1024
            );
        }
        let b = std::fs::read(p)?;
        return match String::from_utf8(b) {
            Ok(t) => {
                let m = redact(&mask::mask(&t));
                w.write_all(m.as_bytes())?;
                Ok(m.matches(mask::PLACEHOLDER).count())
            }
            Err(e) => {
                w.write_all(e.as_bytes())?;
                Ok(0)
            }
        };
    }
    std::io::copy(&mut std::fs::File::open(p)?, w)?;
    Ok(0)
}

impl Manager {
    pub fn file_download(
        &self,
        inst: &Arc<Instance>,
        agent: &str,
        paths: &[String],
        mask_secrets: bool,
    ) -> Result<DownloadReport> {
        if paths.is_empty() {
            bail!("paths is empty: give at least one path relative to the instance folder");
        }
        if paths.len() > MAX_PATHS {
            bail!("at most {MAX_PATHS} paths per download");
        }
        let root = self.dir(&inst.name).canonicalize().context("instance folder missing")?;
        let hidden = self.hidden_dir(inst).map(|h| h.canonicalize().unwrap_or(h));
        let mut files = Vec::new();
        let mut skipped = Vec::new();
        let mut single_file = paths.len() == 1;
        for rel in paths {
            let p = fsguard::resolve(&root, rel)?;
            fsguard::check_hidden(&p, rel, hidden.as_deref())?;
            if !p.exists() {
                bail!("'{rel}' not found");
            }
            if p.is_dir() {
                single_file = false;
            }
            collect(&root, &p, &mut files, &mut skipped, hidden.as_deref())?;
        }
        if files.is_empty() {
            bail!("no regular files found in the given paths");
        }
        let total: u64 = files.iter().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
        if total > MAX_TOTAL {
            bail!(
                "selected files total {} MB; the limit is {} MB",
                total / 1024 / 1024,
                MAX_TOTAL / 1024 / 1024
            );
        }

        let id = uuid::Uuid::new_v4().simple().to_string();
        let dl = &self.downloads;
        let tmp = dl.dir.join(format!(".{id}.part"));
        let redactor = self.redactor.clone();
        let redact = move |s: &str| redactor.redact(s);
        let mut masked = 0usize;
        let mut contents = Vec::new();

        let res: Result<(String, String)> = (|| {
            if single_file && files.len() == 1 {
                let f = &files[0];
                let rel = fsguard::rel_display(&root, f);
                let mut out = std::fs::File::create(&tmp)?;
                masked += copy_into(f, &rel, &redact, mask_secrets, &mut out)?;
                out.flush()?;
                contents.push(rel);
                let name = f.file_name().unwrap().to_string_lossy().into_owned();
                return Ok((name, "file".into()));
            }
            let out = std::fs::File::create(&tmp)?;
            let mut z = zip::ZipWriter::new(std::io::BufWriter::new(out));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .large_file(total >= u32::MAX as u64);
            for f in &files {
                let rel = fsguard::rel_display(&root, f);
                // The file may vanish while a server is running (e.g. rotated logs).
                if !f.is_file() {
                    skipped.push(format!("{rel} (disappeared)"));
                    continue;
                }
                z.start_file(rel.as_str(), opts)?;
                masked += copy_into(f, &rel, &redact, mask_secrets, &mut z)?;
                contents.push(rel);
            }
            z.finish()?.flush()?;
            let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
            Ok((format!("{}-{stamp}.zip", inst.name), "zip".into()))
        })();
        let (filename, kind) = match res {
            Ok(x) => x,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };

        let mut h = Sha256::new();
        let mut f = std::fs::File::open(&tmp)?;
        let size = std::io::copy(&mut f, &mut h)?;
        let meta = DownloadMeta {
            download_id: id.clone(),
            filename: filename.clone(),
            kind,
            instance: inst.name.clone(),
            size,
            sha256: hex::encode(h.finalize()),
            files: contents.len(),
            created_by: agent.to_string(),
            created_at: util::now_rfc3339(),
            unmasked: !mask_secrets,
        };
        std::fs::rename(&tmp, dl.data_path(&id))?;
        util::write_atomic(&dl.meta_path(&id), &serde_json::to_vec_pretty(&meta)?)?;

        let mut note = String::new();
        if masked > 0 {
            note.push_str(&format!(
                "{masked} sensitive value(s) in text files were replaced by {}. ",
                mask::PLACEHOLDER
            ));
        }
        if inst.proc().is_some() {
            note.push_str("The instance is running: world files may be mid-write; run 'save-all flush' in the console first or stop the instance for a consistent copy. ");
        }
        Ok(DownloadReport {
            how_to_download: format!("fetch it over the SSH align-download subsystem with download_id {id}"),
            meta,
            contents,
            masked_values: masked,
            skipped,
            expires_in_hours: DOWNLOAD_TTL.as_secs() / 3600,
            note: note.trim_end().to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unmasked_flag_round_trips_and_defaults_off() {
        let m: DownloadMeta = serde_json::from_str(
            r#"{"download_id":"a","filename":"f","kind":"file","instance":"i","size":1,"sha256":"x","files":1,"created_by":"ai","created_at":"t"}"#,
        )
        .unwrap();
        assert!(!m.unmasked, "staged before this field existed: masked");
        let m = DownloadMeta { unmasked: true, ..m };
        let back: DownloadMeta = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert!(back.unmasked);
    }

    #[test]
    fn text_detection() {
        assert!(is_text(Path::new("server.properties")));
        assert!(is_text(Path::new("plugins/LuckPerms/config.YML")));
        assert!(!is_text(Path::new("world/level.dat")));
        assert!(!is_text(Path::new("logs/2026-11-28-1.log.gz")));
        assert!(is_text(Path::new("forwarding.secret")), "goes through the redactor, never raw");
    }

    #[test]
    fn masks_text_keeps_binary() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("c.yml");
        std::fs::write(&t, "user: a\npassword: hunter2\n").unwrap();
        let b = d.path().join("x.dat");
        std::fs::write(&b, [0u8, 159, 146, 150]).unwrap();
        let id = |s: &str| s.to_string();
        let mut out = Vec::new();
        assert_eq!(copy_into(&t, "c.yml", &id, true, &mut out).unwrap(), 1);
        assert!(!String::from_utf8(out).unwrap().contains("hunter2"));
        // The GUI (admin channel) gets config values as they are; the redactor still runs.
        let mut out = Vec::new();
        let redact = |s: &str| s.replace("user: a", "user: [REDACTED]");
        assert_eq!(copy_into(&t, "c.yml", &redact, false, &mut out).unwrap(), 0);
        assert_eq!(String::from_utf8(out).unwrap(), "user: [REDACTED]\npassword: hunter2\n");
        let mut out = Vec::new();
        assert_eq!(copy_into(&b, "x.dat", &id, true, &mut out).unwrap(), 0);
        assert_eq!(out, vec![0u8, 159, 146, 150]);
    }

    #[test]
    fn unmasked_text_of_any_size_and_encoding() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("big.log");
        std::fs::File::create(&p).unwrap().set_len(MAX_MASKED_TEXT + 1).unwrap();
        let id = |s: &str| s.to_string();
        assert!(copy_into(&p, "big.log", &id, true, &mut std::io::sink()).is_err());
        copy_into(&p, "big.log", &id, false, &mut std::io::sink()).unwrap();
        let text = b"a\r\n\xa4\xa4 big5\n\nend";
        std::fs::write(&p, text).unwrap();
        let mut out = Vec::new();
        copy_into(&p, "big.log", &id, false, &mut out).unwrap();
        assert_eq!(out, text);
    }

    #[cfg(unix)]
    #[test]
    fn walk_skips_symlinks() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("inst");
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::write(root.join("plugins/a.yml"), "x").unwrap();
        std::fs::write(d.path().join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(d.path().join("secret"), root.join("plugins/leak")).unwrap();
        std::os::unix::fs::symlink(d.path(), root.join("plugins/dirleak")).unwrap();
        let root = root.canonicalize().unwrap();
        let (mut out, mut sk) = (Vec::new(), Vec::new());
        collect(&root, &root.join("plugins"), &mut out, &mut sk, None).unwrap();
        assert_eq!(out, vec![root.join("plugins/a.yml")]);
        assert_eq!(sk.len(), 2);
    }
}
