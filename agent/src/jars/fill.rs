//! Paper, Folia and Velocity jars from PaperMC's download service (Fill, API v3):
//! https://fill.papermc.io/v3. Only STABLE builds unless asked otherwise (PaperMC
//! "emphatically does not recommend" unstable builds); every download is checked against the
//! size and SHA-256 that Fill reports.

use std::{path::Path, time::Duration};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const API: &str = "https://fill.papermc.io/v3";
const DOWNLOAD_HOST: &str = "https://fill-data.papermc.io/";
pub const PROJECTS: &[&str] = &["paper", "folia", "velocity"];
/// Versions to look through for a stable build when no version is given.
const SEARCH_VERSIONS: usize = 8;

#[derive(Debug, Clone, Serialize)]
pub struct VersionInfo {
    pub version: String,
    /// "SUPPORTED" or "UNSUPPORTED" (as Fill reports it)
    pub support: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub java_minimum: Option<u32>,
    /// Release candidates and pre-releases ("-rc-", "-pre")
    pub prerelease: bool,
    pub builds: usize,
}

/// The build that was chosen for a download.
#[derive(Debug, Clone, Serialize)]
pub struct Build {
    pub project: String,
    pub version: String,
    pub build: u32,
    pub channel: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
    #[serde(skip)]
    url: String,
}

#[derive(Deserialize)]
struct VersionsReply {
    versions: Vec<VersionEntry>,
}

#[derive(Deserialize)]
struct VersionEntry {
    version: VersionData,
    #[serde(default)]
    builds: Vec<u32>,
}

#[derive(Deserialize)]
struct VersionData {
    id: String,
    #[serde(default)]
    support: Option<Support>,
    #[serde(default)]
    java: Option<JavaReq>,
}

#[derive(Deserialize)]
struct Support {
    status: String,
}

#[derive(Deserialize)]
struct JavaReq {
    version: Option<JavaVersion>,
}

#[derive(Deserialize)]
struct JavaVersion {
    minimum: Option<u32>,
}

#[derive(Deserialize)]
struct BuildEntry {
    id: u32,
    channel: String,
    downloads: std::collections::BTreeMap<String, Download>,
}

#[derive(Deserialize)]
struct Download {
    name: String,
    checksums: Checksums,
    size: u64,
    url: String,
}

#[derive(Deserialize)]
struct Checksums {
    sha256: String,
}

pub struct Fill {
    http: reqwest::Client,
}

fn check_project(p: &str) -> Result<()> {
    if !PROJECTS.contains(&p) {
        bail!("project must be one of {}", PROJECTS.join(", "));
    }
    Ok(())
}

fn is_prerelease(v: &str) -> bool {
    v.contains("-rc") || v.contains("-pre") || v.contains("-SNAPSHOT")
}

/// Version ids are used in URL paths: keep them to what Fill uses.
fn check_version(v: &str) -> Result<()> {
    if v.is_empty() || v.len() > 40 || !v.chars().all(|c| c.is_ascii_alphanumeric() || ".-_+".contains(c)) {
        bail!("invalid version '{v}'");
    }
    Ok(())
}

/// Default core jar name: "paper-1-16-5-794".
pub fn default_name(b: &Build) -> String {
    let raw = format!("{}-{}-{}", b.project, b.version, b.build).to_ascii_lowercase();
    let mut s: String = raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    s.truncate(32);
    s.trim_end_matches('-').to_string()
}

impl Fill {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(crate::util::USER_AGENT)
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .https_only(true)
            .build()?;
        Ok(Self { http })
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.http
            .get(format!("{API}{path}"))
            .send()
            .await
            .context("cannot reach fill.papermc.io")?
            .error_for_status()?
            .json()
            .await
            .context("unexpected reply from the PaperMC download service")
    }

    /// Versions of a project, newest first.
    pub async fn versions(&self, project: &str) -> Result<Vec<VersionInfo>> {
        check_project(project)?;
        let r: VersionsReply = self.get(&format!("/projects/{project}/versions")).await?;
        Ok(r.versions
            .into_iter()
            .map(|e| VersionInfo {
                prerelease: is_prerelease(&e.version.id),
                support: e.version.support.map(|s| s.status).unwrap_or_default(),
                java_minimum: e.version.java.and_then(|j| j.version).and_then(|v| v.minimum),
                builds: e.builds.len(),
                version: e.version.id,
            })
            .collect())
    }

    async fn builds(&self, project: &str, version: &str) -> Result<Vec<BuildEntry>> {
        check_version(version)?;
        self.get(&format!("/projects/{project}/versions/{version}/builds")).await
    }

    fn to_build(project: &str, version: &str, b: BuildEntry) -> Result<Build> {
        let d = b
            .downloads
            .into_iter()
            .find(|(k, _)| k == "server:default")
            .map(|(_, d)| d)
            .with_context(|| format!("{project} {version} build {} has no server download", b.id))?;
        Ok(Build {
            project: project.into(),
            version: version.into(),
            build: b.id,
            channel: b.channel,
            file: d.name,
            size: d.size,
            sha256: d.checksums.sha256.to_ascii_lowercase(),
            url: d.url,
        })
    }

    /// Pick a build: the given one, else the newest STABLE one (any channel with
    /// `allow_unstable`). Without a version, the newest version that has such a build.
    pub async fn resolve(&self, project: &str, version: Option<&str>, build: Option<u32>, allow_unstable: bool) -> Result<Build> {
        check_project(project)?;
        let ok = |b: &BuildEntry| allow_unstable || b.channel.eq_ignore_ascii_case("STABLE");
        if let Some(v) = version {
            let builds = self.builds(project, v).await.with_context(|| format!("{project} has no version '{v}'"))?;
            let found = match build {
                Some(id) => {
                    let b = builds.into_iter().find(|b| b.id == id).with_context(|| format!("{project} {v} has no build {id}"))?;
                    if !ok(&b) {
                        bail!("{project} {v} build {id} is {}; pass allow_unstable=true to use it anyway", b.channel);
                    }
                    b
                }
                None => {
                    let any = !builds.is_empty();
                    builds.into_iter().find(ok).with_context(|| {
                        if any {
                            format!("{project} {v} has no STABLE build yet; pass allow_unstable=true to take the newest unstable one, or choose another version")
                        } else {
                            format!("{project} {v} has no builds")
                        }
                    })?
                }
            };
            return Self::to_build(project, v, found);
        }
        if build.is_some() {
            bail!("a build number needs a version");
        }
        let versions = self.versions(project).await?;
        for v in versions.iter().filter(|v| allow_unstable || !v.prerelease).take(SEARCH_VERSIONS) {
            let builds = self.builds(project, &v.version).await?;
            if let Some(b) = builds.into_iter().find(ok) {
                return Self::to_build(project, &v.version, b);
            }
        }
        bail!("found no STABLE {project} build in the newest versions; give a version, or allow_unstable=true")
    }

    /// Download `b` to `dest`, checking size and SHA-256.
    pub async fn download(&self, b: &Build, dest: &Path, max: u64) -> Result<()> {
        use std::io::Write;
        if !b.url.starts_with(DOWNLOAD_HOST) {
            bail!("unexpected download host: {}", b.url);
        }
        if b.size > max {
            bail!("{} is {} bytes, over the {max} byte limit", b.file, b.size);
        }
        if b.sha256.len() != 64 || !b.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("the download service returned an invalid sha256 for {}", b.file);
        }
        let mut resp = self.http.get(&b.url).send().await.with_context(|| format!("download {}", b.file))?.error_for_status()?;
        let mut f = std::fs::File::create(dest)?;
        let mut hash = Sha256::new();
        let mut total = 0u64;
        while let Some(chunk) = resp.chunk().await? {
            total += chunk.len() as u64;
            if total > max {
                bail!("{} is larger than {max} bytes", b.file);
            }
            hash.update(&chunk);
            f.write_all(&chunk)?;
        }
        f.sync_all()?;
        if total != b.size {
            bail!("{}: downloaded {total} bytes, expected {}", b.file, b.size);
        }
        let got = hex::encode(hash.finalize());
        if got != b.sha256 {
            bail!("{}: sha256 mismatch (got {got}, expected {})", b.file, b.sha256);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(project: &str, version: &str, id: u32) -> Build {
        Build {
            project: project.into(),
            version: version.into(),
            build: id,
            channel: "STABLE".into(),
            file: "x.jar".into(),
            size: 1,
            sha256: String::new(),
            url: String::new(),
        }
    }

    #[test]
    fn names_and_checks() {
        assert_eq!(default_name(&build("paper", "1.16.5", 794)), "paper-1-16-5-794");
        assert_eq!(default_name(&build("folia", "26.3", 30)), "folia-26-3-30");
        assert_eq!(default_name(&build("velocity", "3.4.0-SNAPSHOT", 500)), "velocity-3-4-0-snapshot-500");
        assert!(crate::util::validate_name("core jar", &default_name(&build("paper", "26.4-rc-2", 12))).is_ok());
        assert!(check_project("waterfall").is_err() && check_project("folia").is_ok());
        assert!(check_version("1.16.5").is_ok() && check_version("../x").is_err() && check_version("a/b").is_err());
        assert!(is_prerelease("26.4-rc-1") && is_prerelease("1.21.11-pre5") && !is_prerelease("1.16.5"));
    }

    #[test]
    fn build_reply_parses() {
        let j = r#"[{"id":794,"time":"2021-12-18T08:25:42Z","channel":"STABLE","commits":[],
            "downloads":{"server:default":{"name":"paper-1.16.5-794.jar","checksums":{"sha256":"E67DA4"},"size":53944842,
            "url":"https://fill-data.papermc.io/v1/objects/e67da4/paper-1.16.5-794.jar"}}}]"#;
        let v: Vec<BuildEntry> = serde_json::from_str(j).unwrap();
        let b = Fill::to_build("paper", "1.16.5", v.into_iter().next().unwrap()).unwrap();
        assert_eq!((b.build, b.file.as_str(), b.sha256.as_str(), b.size), (794, "paper-1.16.5-794.jar", "e67da4", 53944842));
        let r: VersionsReply = serde_json::from_str(
            r#"{"versions":[{"version":{"id":"1.16.5","support":{"status":"UNSUPPORTED"},"java":{"version":{"minimum":8}}},"builds":[794,793]}]}"#,
        )
        .unwrap();
        assert_eq!(r.versions[0].version.java.as_ref().unwrap().version.as_ref().unwrap().minimum, Some(8));
    }
}
