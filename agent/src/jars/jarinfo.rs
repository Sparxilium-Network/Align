//! Inspect plugin / server jars.

use std::{io::Read, path::Path};

use anyhow::{Context, Result, bail};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct PluginInfo {
    /// plugin.yml `name`, or the `id` of a Velocity plugin (what Velocity logs and uses).
    pub name: String,
    pub version: Option<String>,
    /// `paper-plugin.yml`, `plugin.yml`, `bungee.yml` or `velocity-plugin.json`
    pub descriptor: String,
    pub about: About,
}

/// What the descriptor tells people about the plugin. Written by the plugin's author, so
/// lengths are limited; empty when not given.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct About {
    pub description: String,
    pub authors: Vec<String>,
    pub website: String,
    pub api_version: String,
    pub depends: Vec<String>,
    pub soft_depends: Vec<String>,
}

const TEXT_MAX: usize = 1000;
const NAME_MAX: usize = 100;
const LIST_MAX: usize = 50;

fn cut(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

/// A text or a list of texts, under the first of `keys` that is there.
fn names(v: &serde_json::Value, keys: &[&str]) -> Vec<String> {
    use serde_json::Value;
    let one = |x: &Value| x.as_str().map(|s| cut(s, NAME_MAX)).filter(|s| !s.is_empty());
    match keys.iter().find_map(|k| v.get(k)) {
        Some(Value::Array(a)) => a.iter().filter_map(one).take(LIST_MAX).collect(),
        Some(x) => one(x).into_iter().collect(),
        None => Vec::new(),
    }
}

fn about_paper(v: &serde_yaml_ng::Value, source: &str) -> About {
    // A descriptor that JSON cannot hold (such as a map with odd keys) has no details.
    let v = serde_json::to_value(v).unwrap_or_default();
    let text = |k: &str, max| v[k].as_str().map(|s| cut(s, max)).unwrap_or_default();
    let mut authors = names(&v, &["author"]);
    for a in names(&v, &["authors"]) {
        if !authors.contains(&a) {
            authors.push(a);
        }
    }
    let mut depends = names(&v, &["depend", "depends"]);
    let mut soft_depends = names(&v, &["softdepend", "softDepends"]);
    // paper-plugin.yml: `dependencies.server.<name>.required`, which is true when left out.
    for (name, d) in v["dependencies"]["server"].as_object().into_iter().flatten().take(LIST_MAX) {
        let list = if d["required"].as_bool().unwrap_or(true) { &mut depends } else { &mut soft_depends };
        list.push(cut(name, NAME_MAX));
    }
    About {
        description: text("description", TEXT_MAX),
        authors,
        website: text("website", TEXT_MAX),
        // From the text: as a YAML number, 1.20 would become 1.2.
        api_version: source
            .lines()
            .find_map(|l| l.strip_prefix("api-version:"))
            .map(|x| cut(x.split('#').next().unwrap_or("").trim().trim_matches(['"', '\'']), NAME_MAX))
            .unwrap_or_default(),
        depends,
        soft_depends,
    }
}

fn about_velocity(v: &serde_json::Value) -> About {
    let text = |k: &str| v[k].as_str().map(|s| cut(s, TEXT_MAX)).unwrap_or_default();
    let (mut depends, mut soft_depends) = (Vec::new(), Vec::new());
    for d in v["dependencies"].as_array().into_iter().flatten().take(LIST_MAX) {
        if let Some(id) = d["id"].as_str() {
            let list = if d["optional"].as_bool().unwrap_or(false) { &mut soft_depends } else { &mut depends };
            list.push(cut(id, NAME_MAX));
        }
    }
    About {
        description: text("description"),
        authors: names(v, &["authors"]),
        website: text("url"),
        api_version: String::new(),
        depends,
        soft_depends,
    }
}

pub const VELOCITY_DESCRIPTOR: &str = "velocity-plugin.json";

impl PluginInfo {
    pub fn is_velocity(&self) -> bool {
        self.descriptor == VELOCITY_DESCRIPTOR
    }
}

fn check_plugin_name(n: &str) -> Result<()> {
    if n.is_empty() || n.contains(['/', '\\']) || n.contains("..") {
        bail!("plugin name '{n}' is not acceptable");
    }
    Ok(())
}

/// Read the plugin descriptor from a jar. Paper plugins take precedence.
pub fn plugin_info(path: &Path) -> Result<PluginInfo> {
    plugin_info_for(path, false)
}

/// Read the plugin descriptor as seen by one platform. Multi-platform jars (ViaVersion,
/// ViaBackwards) carry both `plugin.yml` and `velocity-plugin.json`; a proxy loads the
/// Velocity one (named by its `id`), a Paper/Folia server the Bukkit one. Falls back to
/// the other platform's descriptor so callers can report a platform mismatch.
pub fn plugin_info_for(path: &Path, velocity: bool) -> Result<PluginInfo> {
    let f = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(f).context("not a valid jar/zip file")?;
    let first = if velocity { read_velocity(&mut zip)? } else { read_paper(&mut zip)? };
    if let Some(i) = first {
        return Ok(i);
    }
    let second = if velocity { read_paper(&mut zip)? } else { read_velocity(&mut zip)? };
    second.context(
        "jar has no plugin.yml, paper-plugin.yml or velocity-plugin.json; it is not a Paper or Velocity plugin",
    )
}

type Jar = zip::ZipArchive<std::fs::File>;

fn read_entry(zip: &mut Jar, name: &str) -> Result<Option<String>> {
    let Ok(mut entry) = zip.by_name(name) else {
        return Ok(None);
    };
    if entry.size() > 1024 * 1024 {
        bail!("{name} is unreasonably large");
    }
    let mut s = String::new();
    entry.read_to_string(&mut s)?;
    Ok(Some(s))
}

fn read_paper(zip: &mut Jar) -> Result<Option<PluginInfo>> {
    for name in ["paper-plugin.yml", "plugin.yml", "bungee.yml"] {
        let Some(s) = read_entry(zip, name)? else {
            continue;
        };
        let v: serde_yaml_ng::Value =
            serde_yaml_ng::from_str(&s).with_context(|| format!("invalid {name}"))?;
        let pname = v
            .get("name")
            .and_then(|n| n.as_str())
            .with_context(|| format!("{name} has no 'name'"))?
            .to_string();
        check_plugin_name(&pname)?;
        let version = v.get("version").map(|x| match x {
            serde_yaml_ng::Value::String(s) => s.clone(),
            other => serde_yaml_ng::to_string(other).unwrap_or_default().trim().to_string(),
        });
        return Ok(Some(PluginInfo { name: pname, version, descriptor: name.to_string(), about: about_paper(&v, &s) }));
    }
    Ok(None)
}

fn read_velocity(zip: &mut Jar) -> Result<Option<PluginInfo>> {
    let Some(s) = read_entry(zip, VELOCITY_DESCRIPTOR)? else {
        return Ok(None);
    };
    let v: serde_json::Value =
        serde_json::from_str(&s).with_context(|| format!("invalid {VELOCITY_DESCRIPTOR}"))?;
    let id = v
        .get("id")
        .and_then(|n| n.as_str())
        .with_context(|| format!("{VELOCITY_DESCRIPTOR} has no 'id'"))?
        .to_string();
    check_plugin_name(&id)?;
    Ok(Some(PluginInfo {
        name: id,
        version: v.get("version").and_then(|x| x.as_str()).map(str::to_string),
        descriptor: VELOCITY_DESCRIPTOR.into(),
        about: about_velocity(&v),
    }))
}

/// Very light sanity check that a file is a zip/jar.
pub fn is_zip(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map(|_| magic == *b"PK\x03\x04")
        .unwrap_or(false)
}

/// Platform and Minecraft version of a server core jar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServerJar {
    /// Modrinth loader name: "folia", "paper" or "velocity".
    pub loader: String,
    /// Minecraft version, e.g. "26.3" or "1.21.4"; for Velocity the proxy version ("4.3.1").
    pub game_version: String,
}

impl ServerJar {
    pub fn is_velocity(&self) -> bool {
        self.loader == "velocity"
    }
}

/// Parse `META-INF/versions.list` of a Paperclip jar
/// (`<sha256>\t<version>\t<version>/<platform>-<version>.jar`).
fn parse_versions_list(s: &str) -> Option<ServerJar> {
    let line = s.lines().find(|l| !l.trim().is_empty())?;
    let mut cols = line.split('\t');
    let _hash = cols.next()?;
    let ver = cols.next()?.trim();
    let file = cols.next()?.trim().rsplit('/').next()?.to_ascii_lowercase();
    if ver.is_empty() {
        return None;
    }
    let loader = if file.starts_with("folia") { "folia" } else { "paper" };
    Some(ServerJar { loader: loader.into(), game_version: ver.into() })
}

/// Velocity jars have no versions.list; their manifest names the proxy.
fn parse_velocity_manifest(s: &str) -> Option<ServerJar> {
    let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()));
    let main = get("Main-Class:").unwrap_or_default();
    let title = get("Implementation-Title:").unwrap_or_default();
    if main != "com.velocitypowered.proxy.Velocity" && !title.eq_ignore_ascii_case("velocity") {
        return None;
    }
    Some(ServerJar {
        loader: "velocity".into(),
        game_version: get("Implementation-Version:").unwrap_or_else(|| "unknown".into()),
    })
}

/// Detect the platform and version of a Paper/Folia (Paperclip) or Velocity jar.
pub fn server_jar_info(path: &Path) -> Option<ServerJar> {
    read_server_jar(std::fs::File::open(path).ok()?)
}

/// The same for a jar that is not a file here, such as one sent by `align-import.sh`.
pub fn read_server_jar(jar: impl Read + std::io::Seek) -> Option<ServerJar> {
    let mut zip = zip::ZipArchive::new(jar).ok()?;
    let mut s = String::new();
    if let Ok(e) = zip.by_name("META-INF/versions.list") {
        e.take(64 * 1024).read_to_string(&mut s).ok()?;
        return parse_versions_list(&s);
    }
    let mut props = String::new();
    let old_paperclip = zip
        .by_name("patch.properties")
        .ok()
        .and_then(|e| e.take(64 * 1024).read_to_string(&mut props).ok())
        .is_some();
    zip.by_name("META-INF/MANIFEST.MF").ok()?.take(64 * 1024).read_to_string(&mut s).ok()?;
    if old_paperclip {
        return parse_old_paperclip(&s, &props);
    }
    parse_velocity_manifest(&s)
}

/// Paperclip before 1.17 (e.g. Paper 1.16.5) has no versions.list: the Minecraft version is
/// in patch.properties and the main class is Paperclip's.
fn parse_old_paperclip(manifest: &str, props: &str) -> Option<ServerJar> {
    let main = manifest.lines().find_map(|l| l.strip_prefix("Main-Class:")).map(str::trim)?;
    if main != "io.papermc.paperclip.Paperclip" {
        return None;
    }
    let version = props.lines().find_map(|l| l.trim().strip_prefix("version=")).map(str::trim)?;
    if version.is_empty() || !version.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c)) {
        return None;
    }
    Some(ServerJar { loader: "paper".into(), game_version: version.to_string() })
}

/// The default `velocity.toml` bundled in a Velocity jar. Written before the first boot so
/// the proxy never binds its default port.
pub fn velocity_default_config(path: &Path) -> Result<String> {
    let f = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(f).context("not a valid jar")?;
    let mut s = String::new();
    zip.by_name("default-velocity.toml")
        .context("default-velocity.toml not found in the Velocity jar")?
        .take(1024 * 1024)
        .read_to_string(&mut s)?;
    Ok(s)
}

/// Describe a server core jar (Paper/Folia) for listing purposes.
pub fn server_jar_label(path: &Path) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut zip = zip::ZipArchive::new(f).ok()?;
    let mut s = String::new();
    zip.by_name("META-INF/MANIFEST.MF").ok()?.read_to_string(&mut s).ok()?;
    let get = |k: &str| {
        s.lines()
            .find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()))
    };
    let title = get("Implementation-Title:").or_else(|| get("Main-Class:"));
    let ver = get("Implementation-Version:");
    match (title, ver) {
        (Some(t), Some(v)) => Some(format!("{t} {v}")),
        (Some(t), None) => Some(t),
        (None, v) => v,
    }
}

#[cfg(test)]
pub mod testutil {
    use std::io::Write;

    pub fn make_plugin_jar(path: &std::path::Path, name: &str, version: &str) {
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        z.start_file("plugin.yml", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(z, "name: {name}\nversion: '{version}'\nmain: a.B\n").unwrap();
        z.finish().unwrap();
    }

    pub fn make_velocity_plugin_jar(path: &std::path::Path, id: &str, version: &str) {
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        z.start_file("velocity-plugin.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        write!(z, r#"{{"id":"{id}","name":"X","version":"{version}","main":"a.B"}}"#).unwrap();
        z.finish().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_old_paperclip() {
        let m = "Manifest-Version: 1.0\nMain-Class: io.papermc.paperclip.Paperclip\n";
        let p = "#comment\npatch=paperMC.patch\nversion=1.16.5\n";
        let j = parse_old_paperclip(m, p).unwrap();
        assert_eq!((j.loader.as_str(), j.game_version.as_str()), ("paper", "1.16.5"));
        assert!(parse_old_paperclip("Main-Class: a.B\n", p).is_none());
        assert!(parse_old_paperclip(m, "patch=x\n").is_none());
    }

    #[test]
    fn reads_plugin_yml() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("lp.jar");
        testutil::make_plugin_jar(&p, "LuckPerms", "5.4.1");
        assert!(is_zip(&p));
        let i = plugin_info(&p).unwrap();
        assert_eq!(i.name, "LuckPerms");
        assert_eq!(i.version.as_deref(), Some("5.4.1"));
    }

    #[test]
    fn reads_what_a_plugin_says_about_itself() {
        let paper = |s: &str| about_paper(&serde_yaml_ng::from_str(s).unwrap(), s);
        let a = paper(
            "name: A\napi-version: 1.20 # min\ndescription: ' Does it '\nauthor: X\nauthors: [X, Y]\nwebsite: https://a.example\ndepend: [Vault]\nsoftdepend: P\n",
        );
        assert_eq!((a.description.as_str(), a.api_version.as_str(), a.website.as_str()), ("Does it", "1.20", "https://a.example"));
        assert_eq!((a.authors, a.depends, a.soft_depends), (vec!["X".into(), "Y".into()], vec!["Vault".into()], vec!["P".into()]));
        let p = paper("name: B\napi-version: '1.21'\ndependencies:\n  server:\n    Vault: {load: BEFORE}\n    Luck: {required: false}\n");
        assert_eq!((p.api_version.as_str(), p.depends, p.soft_depends), ("1.21", vec!["Vault".to_string()], vec!["Luck".to_string()]));
        assert_eq!(paper("name: C\ndescription: 5\ndepend: {a: 1}\n"), About::default());
        assert_eq!(paper(&format!("name: D\ndescription: {}\n", "字".repeat(5000))).description.chars().count(), TEXT_MAX);
        let v = about_velocity(&serde_json::json!({"id": "v", "url": "https://v.example", "authors": ["Z"],
            "dependencies": [{"id": "a"}, {"id": "b", "optional": true}]}));
        assert_eq!((v.website.as_str(), v.authors.len()), ("https://v.example", 1));
        assert_eq!((v.depends, v.soft_depends), (vec!["a".to_string()], vec!["b".to_string()]));
    }

    #[test]
    fn parses_versions_list() {
        let f = parse_versions_list("347bff7c\t26.3\t26.3/folia-26.3.jar\n").unwrap();
        assert_eq!(f, ServerJar { loader: "folia".into(), game_version: "26.3".into() });
        let p = parse_versions_list("abc\t1.21.4\t1.21.4/paper-1.21.4.jar").unwrap();
        assert_eq!(p.loader, "paper");
        assert_eq!(p.game_version, "1.21.4");
        assert!(parse_versions_list("").is_none());
        assert!(parse_versions_list("abc").is_none());
    }

    #[test]
    fn reads_velocity_plugin_json() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("v.jar");
        testutil::make_velocity_plugin_jar(&p, "velocircon", "1.0.7");
        let i = plugin_info(&p).unwrap();
        assert_eq!(i.name, "velocircon");
        assert_eq!(i.version.as_deref(), Some("1.0.7"));
        assert!(i.is_velocity());
    }

    #[test]
    fn multi_platform_jar_reads_per_platform() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("via.jar");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        z.start_file("plugin.yml", o).unwrap();
        write!(z, "name: ViaVersion\nversion: \"5.12.3\"\nmain: a.B\n").unwrap();
        z.start_file("velocity-plugin.json", o).unwrap();
        write!(z, r#"{{"id":"viaversion","version":"5.12.3","main":"a.C"}}"#).unwrap();
        z.finish().unwrap();
        let paper = plugin_info_for(&p, false).unwrap();
        assert_eq!(paper.name, "ViaVersion");
        assert!(!paper.is_velocity());
        let velo = plugin_info_for(&p, true).unwrap();
        assert_eq!(velo.name, "viaversion");
        assert!(velo.is_velocity());
        // A Paper-only jar seen by a proxy still reports itself, so callers can reject it.
        let lp = d.path().join("lp.jar");
        testutil::make_plugin_jar(&lp, "LuckPerms", "5.4.1");
        assert!(!plugin_info_for(&lp, true).unwrap().is_velocity());
    }

    #[test]
    fn parses_velocity_manifest() {
        let m = "Manifest-Version: 1.0\r\nImplementation-Version: 4.3.1\r\nImplementation-Title: Velocity\r\nMain-Class: com.velocitypowered.proxy.Velocity\r\n";
        let v = parse_velocity_manifest(m).unwrap();
        assert!(v.is_velocity());
        assert_eq!(v.game_version, "4.3.1");
        assert!(parse_velocity_manifest("Main-Class: io.papermc.paperclip.Main\n").is_none());
    }
}
