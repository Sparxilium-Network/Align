//! Java runtimes: the ones in the image (ALIGN_JAVA_<label>) plus Eclipse Temurin JREs
//! downloaded on demand from Adoptium into `data/java/<feature>`.
//!
//! A download is checked three ways before it is unpacked: the size and SHA-256 reported by
//! the Adoptium API, and the detached GPG signature made with the Adoptium signing key that is
//! built into this program (`keys/adoptium.asc`, fingerprint [`ADOPTIUM_FINGERPRINT`]).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::util;

/// Feature versions that can be downloaded (Temurin LTS releases with Linux JREs).
pub const DOWNLOADABLE: &[u32] = &[8, 11, 17, 21, 25];
const API: &str = "https://api.adoptium.net/v3";
const KEY: &str = include_str!("keys/adoptium.asc");
/// "Adoptium GPG Key (DEB/RPM Signing Key) <temurin-dev@eclipse.org>", the key the official
/// eclipse-temurin container images verify their tarballs with.
pub const ADOPTIUM_FINGERPRINT: &str = "3B04D753C9050D9A5D343F39843C48A565F8F04B";
/// A Temurin JRE tarball is about 50 MB.
const MAX_TARBALL: u64 = 300 * 1024 * 1024;
const MAX_SIGNATURE: u64 = 64 * 1024;
/// Written last into an installed runtime; a folder without it is an unfinished install.
const RECORD: &str = "align-java.json";

/// What `data/java/<feature>/align-java.json` records about an installed runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Installed {
    pub feature: u32,
    pub release: String,
    pub file: String,
    pub sha256: String,
    pub installed_at: String,
    pub installed_by: String,
}

/// One runtime as listed for tools.
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeInfo {
    pub label: String,
    /// "image" (built in) or "downloaded"
    pub source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct InstallReport {
    pub label: String,
    /// false when the runtime was already there
    pub downloaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<String>,
}

#[derive(Deserialize)]
struct Asset {
    binary: Binary,
    release_name: String,
}

#[derive(Deserialize)]
struct Binary {
    package: Package,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    link: String,
    size: u64,
    checksum: String,
    signature_link: String,
}

pub struct Javas {
    /// From the image: label -> java binary.
    builtin: BTreeMap<String, PathBuf>,
    dir: PathBuf,
    http: reqwest::Client,
    /// One download at a time.
    installing: tokio::sync::Mutex<()>,
}

/// The Adoptium architecture name of this machine.
fn arch() -> Result<&'static str> {
    Ok(match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "aarch64",
        other => bail!("no Temurin download for architecture {other}"),
    })
}

/// The Java feature version a server core should run on, from its Minecraft version
/// (e.g. "1.16.5" -> 11, "1.20.4" -> 17, "1.21.4" -> 21, "26.3" -> 25). Velocity and unknown
/// versions get `None` (use the default).
pub fn feature_for_minecraft(version: &str) -> Option<u32> {
    let mut parts = version.split(['.', '-']).map(|p| p.parse::<u32>().ok());
    let major = parts.next()??;
    if major >= 26 {
        return Some(25);
    }
    if major != 1 {
        return None;
    }
    let minor = parts.next()??;
    let patch = parts.next().flatten().unwrap_or(0);
    Some(match minor {
        0..=12 => 8,
        13..=16 => 11,
        17..=19 => 17,
        20 if patch < 5 => 17,
        _ => 21,
    })
}

/// "11" -> 11 when it is a downloadable feature version.
pub fn downloadable(label: &str) -> Option<u32> {
    label.parse::<u32>().ok().filter(|f| DOWNLOADABLE.contains(f))
}

impl Javas {
    pub fn new(builtin: BTreeMap<String, PathBuf>, dir: PathBuf) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(crate::util::USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .https_only(true)
            .build()?;
        let me = Self { builtin, dir, http, installing: tokio::sync::Mutex::new(()) };
        me.clean_partial();
        Ok(me)
    }

    fn folder(&self, feature: u32) -> PathBuf {
        self.dir.join(feature.to_string())
    }

    fn record(&self, feature: u32) -> Option<Installed> {
        let b = std::fs::read(self.folder(feature).join(RECORD)).ok()?;
        serde_json::from_slice(&b).ok()
    }

    /// Remove unfinished downloads (`.part-*`) left by an interrupted install.
    fn clean_partial(&self) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return };
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(".part-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }

    /// The java binary for `label`: the image's runtime, else a finished download.
    pub fn path(&self, label: &str) -> Option<PathBuf> {
        if let Some(p) = self.builtin.get(label) {
            return Some(p.clone());
        }
        let f = downloadable(label)?;
        self.record(f)?;
        Some(self.folder(f).join("bin").join("java")).filter(|p| p.is_file())
    }

    pub fn is_available(&self, label: &str) -> bool {
        self.path(label).is_some()
    }

    /// Whether `label` can be used, now or after a download.
    pub fn check_label(&self, label: &str) -> Result<()> {
        if self.builtin.contains_key(label) || downloadable(label).is_some() {
            return Ok(());
        }
        bail!(
            "java '{label}' is not available; use one of {} (others than the built-in ones are downloaded from Adoptium on first use)",
            self.labels().join(", ")
        )
    }

    /// Labels that can be chosen: built in and downloadable.
    pub fn labels(&self) -> Vec<String> {
        let mut v: Vec<String> = self.builtin.keys().cloned().collect();
        for f in DOWNLOADABLE {
            let l = f.to_string();
            if !v.contains(&l) {
                v.push(l);
            }
        }
        v.sort_by_key(|l| l.parse::<u32>().unwrap_or(u32::MAX));
        v
    }

    pub fn installed(&self) -> Vec<RuntimeInfo> {
        let mut v: Vec<RuntimeInfo> = self
            .builtin
            .keys()
            .map(|l| RuntimeInfo { label: l.clone(), source: "image", release: None })
            .collect();
        for f in DOWNLOADABLE {
            if self.builtin.contains_key(&f.to_string()) {
                continue;
            }
            if let Some(r) = self.record(*f).filter(|_| self.path(&f.to_string()).is_some()) {
                v.push(RuntimeInfo { label: f.to_string(), source: "downloaded", release: Some(r.release) });
            }
        }
        v.sort_by_key(|r| r.label.parse::<u32>().unwrap_or(u32::MAX));
        v
    }

    /// Make `label` available, downloading it from Adoptium when needed.
    pub async fn ensure(&self, label: &str, by: &str) -> Result<InstallReport> {
        self.check_label(label)?;
        let done = |downloaded| InstallReport { label: label.into(), downloaded, release: None, sha256: None, verified: None };
        if self.is_available(label) {
            return Ok(done(false));
        }
        let feature = downloadable(label).context("not downloadable")?;
        let _one = self.installing.lock().await;
        if self.is_available(label) {
            return Ok(done(false));
        }
        let r = self.install(feature, by).await?;
        Ok(InstallReport {
            label: label.into(),
            downloaded: true,
            release: Some(r.release),
            sha256: Some(r.sha256),
            verified: Some(format!("sha256 and GPG signature (key {ADOPTIUM_FINGERPRINT})")),
        })
    }

    async fn asset(&self, feature: u32) -> Result<Asset> {
        let assets: Vec<Asset> = self
            .http
            .get(format!("{API}/assets/latest/{feature}/hotspot"))
            .query(&[("architecture", arch()?), ("image_type", "jre"), ("os", "linux"), ("vendor", "eclipse")])
            .send()
            .await
            .context("cannot reach api.adoptium.net")?
            .error_for_status()?
            .json()
            .await
            .context("unexpected reply from the Adoptium API")?;
        assets
            .into_iter()
            .next()
            .with_context(|| format!("Adoptium has no Temurin {feature} JRE for linux/{}", arch().unwrap_or("?")))
    }

    async fn install(&self, feature: u32, by: &str) -> Result<Installed> {
        let a = self.asset(feature).await?;
        let p = &a.binary.package;
        let file = safe_tarball_name(&p.name)?;
        for link in [&p.link, &p.signature_link] {
            if !link.starts_with("https://github.com/adoptium/") {
                bail!("unexpected download link from Adoptium: {link}");
            }
        }
        if p.size > MAX_TARBALL {
            bail!("{file} is {} bytes, over the {MAX_TARBALL} byte limit", p.size);
        }
        let want = p.checksum.to_ascii_lowercase();
        if want.len() != 64 || !want.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("Adoptium returned an invalid sha256 for {file}");
        }

        std::fs::create_dir_all(&self.dir)?;
        let work = self.dir.join(format!(".part-{feature}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&work)?;
        let result = async {
            let tarball = work.join(&file);
            let got = download(&self.http, &p.link, &tarball, MAX_TARBALL).await?;
            let size = std::fs::metadata(&tarball)?.len();
            if size != p.size {
                bail!("{file}: downloaded {size} bytes, Adoptium reported {}", p.size);
            }
            if got != want {
                bail!("{file}: sha256 mismatch (got {got}, expected {want})");
            }
            let sig = work.join("signature");
            download(&self.http, &p.signature_link, &sig, MAX_SIGNATURE).await?;
            let (tb, sb) = (tarball.clone(), sig.clone());
            tokio::task::spawn_blocking(move || verify_signature(&std::fs::read(&tb)?, &std::fs::read(&sb)?))
                .await??;
            let unpacked = work.join("jre");
            let tb = tarball.clone();
            let un = unpacked.clone();
            tokio::task::spawn_blocking(move || unpack(&tb, &un)).await??;
            if !unpacked.join("bin").join("java").is_file() {
                bail!("{file} has no bin/java");
            }
            let rec = Installed {
                feature,
                release: a.release_name.clone(),
                file: file.clone(),
                sha256: got,
                installed_at: util::now_rfc3339(),
                installed_by: by.to_string(),
            };
            util::write_atomic(&unpacked.join(RECORD), &serde_json::to_vec_pretty(&rec)?)?;
            let dest = self.folder(feature);
            if dest.exists() {
                // An unfinished earlier install (no record): replace it.
                std::fs::remove_dir_all(&dest)?;
            }
            std::fs::rename(&unpacked, &dest)?;
            Ok(rec)
        }
        .await;
        let _ = std::fs::remove_dir_all(&work);
        let rec = result?;
        tracing::info!("installed Temurin {} ({}) from Adoptium", rec.feature, rec.release);
        Ok(rec)
    }
}

/// Temurin file names look like `OpenJDK11U-jre_x64_linux_hotspot_11.0.33.1_1.tar.gz`.
fn safe_tarball_name(name: &str) -> Result<String> {
    if !name.ends_with(".tar.gz")
        || name.starts_with('.')
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c))
    {
        bail!("unexpected file name from Adoptium: '{name}'");
    }
    Ok(name.to_string())
}

/// Stream `url` into `dest` (at most `max` bytes); returns the sha256 of the content.
async fn download(http: &reqwest::Client, url: &str, dest: &Path, max: u64) -> Result<String> {
    use std::io::Write;
    let mut resp = http.get(url).send().await.with_context(|| format!("download {url}"))?.error_for_status()?;
    let mut f = std::fs::File::create(dest)?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        total += chunk.len() as u64;
        if total > max {
            bail!("{url} is larger than {max} bytes");
        }
        hash.update(&chunk);
        f.write_all(&chunk)?;
    }
    f.sync_all()?;
    Ok(hex::encode(hash.finalize()))
}

/// Check a detached signature (armored or binary) over `data` with the Adoptium key.
fn verify_signature(data: &[u8], sig: &[u8]) -> Result<()> {
    use pgp::composed::{Deserializable, DetachedSignature};
    let key = adoptium_key()?;
    let (sig, _) = DetachedSignature::from_reader_single(sig).context("cannot read the signature file")?;
    if sig.verify(&key, data).is_ok() || key.public_subkeys.iter().any(|sub| sig.verify(sub, data).is_ok()) {
        return Ok(());
    }
    bail!("GPG signature check failed: the file was not signed with the Adoptium key")
}

/// The built-in key, checked against the expected fingerprint.
fn adoptium_key() -> Result<pgp::composed::SignedPublicKey> {
    use pgp::composed::{Deserializable, SignedPublicKey};
    use pgp::types::KeyDetails;
    let (key, _) = SignedPublicKey::from_string(KEY).context("built-in Adoptium key")?;
    let fp = format!("{:X}", key.fingerprint());
    if fp != ADOPTIUM_FINGERPRINT {
        bail!("built-in Adoptium key has fingerprint {fp}, expected {ADOPTIUM_FINGERPRINT}");
    }
    Ok(key)
}

/// Unpack a Temurin tarball (one top folder, e.g. `jdk-11.0.33.1+1-jre/`) and move that
/// folder to `dest`. `Archive::unpack` refuses `..` paths and never writes through a symlink
/// that leads outside the target folder.
fn unpack(tarball: &Path, dest: &Path) -> Result<()> {
    let f = std::fs::File::open(tarball)?;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(f));
    ar.set_preserve_permissions(true);
    let tmp = dest.with_extension("unpack");
    std::fs::create_dir_all(&tmp)?;
    ar.unpack(&tmp).context("cannot unpack the tarball")?;
    let tops: Vec<PathBuf> = std::fs::read_dir(&tmp)?.flatten().map(|e| e.path()).collect();
    match tops.as_slice() {
        [top] if top.is_dir() => std::fs::rename(top, dest)?,
        _ => bail!("the tarball should hold one folder, found {} entries", tops.len()),
    }
    std::fs::remove_dir_all(&tmp)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_for_minecraft_versions() {
        assert_eq!(feature_for_minecraft("1.8.8"), Some(8));
        assert_eq!(feature_for_minecraft("1.12.2"), Some(8));
        assert_eq!(feature_for_minecraft("1.16.5"), Some(11));
        assert_eq!(feature_for_minecraft("1.17.1"), Some(17));
        assert_eq!(feature_for_minecraft("1.20.4"), Some(17));
        assert_eq!(feature_for_minecraft("1.20.5"), Some(21));
        assert_eq!(feature_for_minecraft("1.21.11"), Some(21));
        assert_eq!(feature_for_minecraft("26.3"), Some(25));
        assert_eq!(feature_for_minecraft("26.4-rc-1"), Some(25));
        assert_eq!(feature_for_minecraft("3.4.0-SNAPSHOT"), None);
        assert_eq!(feature_for_minecraft("unknown"), None);
    }

    #[test]
    fn built_in_key_is_adoptium() {
        adoptium_key().unwrap();
        // Garbage is not accepted as a signature.
        assert!(verify_signature(b"data", b"not a signature").is_err());
    }

    #[test]
    fn labels_and_paths() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let d = std::env::temp_dir().join(format!("align-java-{}", uuid::Uuid::new_v4().simple()));
        let j = Javas::new([("25".to_string(), PathBuf::from("/opt/java/bin/java"))].into(), d.clone()).unwrap();
        assert_eq!(j.labels(), ["8", "11", "17", "21", "25"]);
        assert!(j.is_available("25") && !j.is_available("11"));
        assert!(j.check_label("11").is_ok() && j.check_label("16").is_err() && j.check_label("../x").is_err());
        // A folder without the record is an unfinished install.
        std::fs::create_dir_all(d.join("11/bin")).unwrap();
        std::fs::write(d.join("11/bin/java"), "").unwrap();
        assert!(!j.is_available("11"));
        std::fs::write(d.join("11").join(RECORD), br#"{"feature":11,"release":"jdk-11","file":"f","sha256":"x","installed_at":"t","installed_by":"me"}"#).unwrap();
        assert!(j.is_available("11"));
        assert_eq!(j.installed().iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["11", "25"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unpack_moves_the_top_folder() {
        let d = std::env::temp_dir().join(format!("align-tar-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        let make = |entries: &[(&str, &[u8])]| {
            let p = d.join(format!("{}.tar.gz", uuid::Uuid::new_v4().simple()));
            let gz = flate2::write::GzEncoder::new(std::fs::File::create(&p).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            for (name, data) in entries {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o755);
                h.set_cksum();
                b.append_data(&mut h, name, *data).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
            p
        };
        let ok = make(&[("jdk-11-jre/bin/java", b"#!"), ("jdk-11-jre/release", b"x")]);
        unpack(&ok, &d.join("a")).unwrap();
        assert!(d.join("a/bin/java").is_file() && d.join("a/release").is_file());
        assert!(!d.join("a.unpack").exists());
        let two = make(&[("x/bin/java", b"#!"), ("y/release", b"x")]);
        assert!(unpack(&two, &d.join("b")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
