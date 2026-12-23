//! Settings, saved as JSON in `~/.config/align-gui/config.json`
//! (Windows: `%USERPROFILE%\.config\align-gui\config.json`). `ALIGN_GUI_CONFIG` names
//! another file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::text::i18n::trf;

/// One Align agent the GUI connects to. Each source has its own connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Source {
    /// Stable id, used in selection keys (`<id>/<instance>`); never shown.
    pub id: String,
    /// Name shown in the list.
    pub name: String,
    /// Host name or IP address.
    pub host: String,
    /// SSH port (the port of `ALIGN_SSH_LISTEN` on the host).
    pub port: u16,
    /// OpenSSH private key file. Its passphrase is never saved.
    pub key_path: String,
    /// Shown in the instance list and connected at start.
    pub visible: bool,
}

impl Default for Source {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            host: String::new(),
            port: DEFAULT_PORT,
            key_path: String::new(),
            visible: true,
        }
    }
}

impl Source {
    pub fn host_id(&self) -> String {
        host_id(&self.host, self.port)
    }

    /// The name, or the address when it has none.
    pub fn label(&self) -> String {
        if !self.name.trim().is_empty() {
            self.name.trim().to_string()
        } else if !self.host.trim().is_empty() {
            self.host_id()
        } else {
            "?".into()
        }
    }
}

/// A new id not used by `taken`.
pub fn new_source_id(taken: &[Source]) -> String {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    (0u128..)
        .map(|n| format!("s{:x}", (seed + n) & 0xff_ffff_ffff))
        .find(|id| !taken.iter().any(|s| &s.id == id))
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub sources: Vec<Source>,
    /// Trusted host key fingerprints, keyed by `host:port` (trust on first use).
    pub known_hosts: BTreeMap<String, String>,
    /// Look of the window: "minimal" or "soft".
    pub skin: String,
    /// "system", "light" or "dark".
    pub appearance: String,
    /// "noto", "noto-bold" or "system".
    pub font: String,
    /// "system", "zh-TW" or "en".
    pub language: String,
    /// Main window as last closed, in logical pixels.
    pub window: Option<WindowSize>,
    pub follow_log: bool,
    /// Open folders of each instance's config file tree (`<source>/<instance>` → folder paths).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub file_tree_open: BTreeMap<String, Vec<String>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            known_hosts: BTreeMap::new(),
            skin: "minimal".into(),
            appearance: "system".into(),
            font: "noto".into(),
            language: "system".into(),
            window: None,
            follow_log: true,
            file_tree_open: BTreeMap::new(),
        }
    }
}

/// Default SSH port of the agent (`ALIGN_SSH_LISTEN`).
pub const DEFAULT_PORT: u16 = 3320;

impl Settings {
    /// The trusted fingerprint of a source's address.
    pub fn known_fingerprint(&self, src: &Source) -> Option<&str> {
        self.known_hosts.get(&src.host_id()).map(String::as_str).filter(|f| !f.is_empty())
    }

    pub fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|s| s.id == id)
    }

    /// Ids are required; a hand-edited file may lack them or repeat one.
    fn fix_ids(&mut self) {
        for i in 0..self.sources.len() {
            let dup = self.sources[..i].iter().any(|s| s.id == self.sources[i].id);
            if self.sources[i].id.is_empty() || dup {
                self.sources[i].id = new_source_id(&self.sources);
            }
        }
    }
}

/// Key of `known_hosts`; IPv6 addresses get brackets.
pub fn host_id(host: &str, port: u16) -> String {
    let host = host.trim();
    if host.contains(':') && !host.starts_with('[') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowSize {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl WindowSize {
    pub const MAIN_MIN: [f32; 2] = [900.0, 560.0];
    /// Larger than any real display; rejects corrupt values.
    const MAX: f32 = 16384.0;

    /// The size to open with, at least `min`, or `None` when the saved one is unusable.
    pub fn usable(self, min: [f32; 2]) -> Option<Self> {
        let ok = |v: f32| v.is_finite() && v <= Self::MAX;
        (ok(self.width) && ok(self.height)).then(|| Self {
            width: self.width.max(min[0]),
            height: self.height.max(min[1]),
            maximized: self.maximized,
        })
    }
}

pub const SKINS: [&str; 2] = ["minimal", "soft"];
pub const APPEARANCES: [&str; 3] = ["system", "light", "dark"];
pub const FONTS: [&str; 3] = ["noto", "noto-bold", "system"];
pub const LANGUAGES: [&str; 3] = ["system", "zh-TW", "en"];

/// Position of `code` in a choice list (0 when unknown).
pub fn index_of(list: &[&str], code: &str) -> i32 {
    list.iter().position(|a| *a == code).unwrap_or(0) as i32
}

/// Code at `index` in a choice list (the first one when out of range).
pub fn code_at(list: &[&'static str], index: i32) -> &'static str {
    list.get(index.max(0) as usize).copied().unwrap_or(list[0])
}

/// `~/.ssh`, where the key list is read from.
pub fn ssh_dir() -> Option<PathBuf> {
    Some(home()?.join(".ssh"))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ALIGN_GUI_CONFIG").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    Some(home()?.join(".config").join("align-gui").join("config.json"))
}

/// Read the settings. `notice` describes anything the user should know (broken file).
pub fn load() -> (Settings, Option<String>) {
    let Some(p) = path() else {
        return (Settings::default(), Some("No user directory; settings are not saved.".into()));
    };
    read_json(&p, parse).unwrap_or_else(|notice| {
        UNREADABLE.store(true, Ordering::Relaxed);
        (Settings::default(), Some(notice))
    })
}

/// Parse a settings file. Unknown fields (such as a source's `kind` in files of older
/// versions) are ignored.
fn parse(text: &str) -> serde_json::Result<Settings> {
    let mut s: Settings = serde_json::from_str(text)?;
    s.fix_ids();
    Ok(s)
}

/// Read a JSON file. Missing: the default. Broken (also: not UTF-8): the default, and the file is
/// kept as `<name>.json.corrupt`. The notice says so. `Err`: the file is there but could be neither
/// read nor set aside, so nothing may be written over it.
pub fn read_json<T: Default>(p: &Path, parse: impl FnOnce(&str) -> serde_json::Result<T>) -> Result<(T, Option<String>), String> {
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let left = |e: String| trf("settings.unreadable", &[("file", &name(p)), ("error", &e)]);
    let bytes = match std::fs::read(p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((T::default(), None)),
        Err(e) => return Err(left(e.to_string())),
    };
    let parsed = std::str::from_utf8(&bytes).map_err(|e| e.to_string()).and_then(|t| parse(t).map_err(|e| e.to_string()));
    match parsed {
        Ok(v) => Ok((v, None)),
        Err(e) => {
            let bad = p.with_extension("json.corrupt");
            match std::fs::rename(p, &bad) {
                Ok(()) => Ok((T::default(), Some(trf("settings.corrupt", &[("file", &name(p)), ("kept", &name(&bad)), ("error", &e)])))),
                Err(r) => Err(left(format!("{e}; {r}"))),
            }
        }
    }
}

/// The settings file could not be read: do not write over it.
static UNREADABLE: AtomicBool = AtomicBool::new(false);

pub fn save(s: &Settings) -> Result<()> {
    let p = path().context("no user directory")?;
    if UNREADABLE.load(Ordering::Relaxed) {
        bail!("{} could not be read at the start and is left as it is", p.display());
    }
    save_to(&p, s)
}

fn save_to(p: &Path, s: &Settings) -> Result<()> {
    write_atomic(p, &serde_json::to_string_pretty(s)?)
}

/// Write a temporary file next to `p`, then rename it over `p`: a crash never leaves half a file.
pub fn write_atomic(p: &Path, text: &str) -> Result<()> {
    let dir = p.parent().context("settings path has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let tmp = p.with_extension("json.tmp");
    {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        use std::io::Write;
        let mut f = o.open(&tmp).with_context(|| format!("write {}", tmp.display()))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, p).with_context(|| format!("replace {}", p.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("align-gui-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trip() {
        let d = tmpdir("rt");
        let p = d.join("sub").join("config.json");
        let src = Source {
            id: "s1".into(),
            name: "Lab".into(),
            host: "192.168.1.10".into(),
            key_path: "C:/Users/me/.ssh/id_ed25519".into(),
            ..Default::default()
        };
        let mut s = Settings {
            sources: vec![src.clone(), Source { id: "s2".into(), visible: false, ..Default::default() }],
            skin: "soft".into(),
            appearance: "dark".into(),
            language: "en".into(),
            window: Some(WindowSize { width: 1000.0, height: 700.0, maximized: true }),
            ..Default::default()
        };
        s.known_hosts.insert(src.host_id(), "SHA256:abc".into());
        save_to(&p, &s).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("kind"));
        let (back, n) = read_json(&p, parse).unwrap();
        assert!(n.is_none());
        assert_eq!(back, s);
        assert_eq!(back.known_fingerprint(&src), Some("SHA256:abc"));
        assert_eq!(back.source("s2").map(|s| s.label()), Some("?".into()));
        assert!(!p.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn host_ids() {
        assert_eq!(host_id(" h ", 3308), "h:3308");
        assert_eq!(host_id("fe80::1", 22), "[fe80::1]:22");
    }

    #[test]
    fn corrupt_file_is_kept_aside() {
        let d = tmpdir("bad");
        let p = d.join("config.json");
        let kept = d.join("config.json.corrupt");
        for broken in [&b"{broken"[..], b"{\"language\":\"\xa4\xa4\"}"] {
            std::fs::write(&p, broken).unwrap();
            let (s, n) = read_json(&p, parse).unwrap();
            assert_eq!(s, Settings::default());
            assert!(n.unwrap().contains("config.json.corrupt"));
            assert!(std::fs::read(&kept).unwrap() == broken && !p.exists());
        }
        // Neither readable nor movable: an error, so that nobody writes over it.
        std::fs::create_dir(&p).unwrap();
        assert!(read_json(&p, parse).is_err());
        assert_eq!(read_json(&d.join("none.json"), parse).unwrap(), (Settings::default(), None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn older_files_load() {
        let s = parse(
            r#"{"sources":[{"id":"a","kind":"x","host":"h","port":3302},{"id":"c"}],
                "url":"u","console_via":1,"appearance":"dark"}"#,
        )
        .unwrap();
        assert_eq!(s.appearance, "dark");
        let ids: Vec<_> = s.sources.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["a", "c"]);
        assert_eq!((s.sources[0].host.as_str(), s.sources[0].port), ("h", 3302));
        assert_eq!(s.sources[1].port, DEFAULT_PORT);
        assert_eq!((s.font.as_str(), s.language.as_str()), ("noto", "system"));
        assert!(s.follow_log && s.window.is_none());
    }

    #[test]
    fn ids_are_fixed() {
        // Missing and repeated ids are replaced.
        let t = parse(r#"{"sources":[{"id":"a"},{"id":"a"},{}]}"#).unwrap();
        let ids: Vec<_> = t.sources.iter().map(|s| s.id.clone()).collect();
        assert!(ids.iter().all(|i| !i.is_empty()) && ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);
    }

    #[test]
    fn window_size_limits() {
        let w = WindowSize { width: 100.0, height: 9000.0, maximized: false }.usable(WindowSize::MAIN_MIN).unwrap();
        assert_eq!([w.width, w.height], [900.0, 9000.0]);
        assert!(WindowSize { width: f32::NAN, height: 1.0, maximized: false }.usable(WindowSize::MAIN_MIN).is_none());
        assert_eq!(code_at(&APPEARANCES, index_of(&APPEARANCES, "dark")), "dark");
        assert_eq!(index_of(&LANGUAGES, "weird"), 0);
        assert_eq!(code_at(&FONTS, 9), "noto");
    }
}
