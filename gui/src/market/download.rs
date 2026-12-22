//! Fetching a release into a temporary folder and checking it before it goes to a server.

use std::{
    io::{BufReader, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

use super::{
    api::{ApiError, ApiResult, Release, invalid},
    http,
};

const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_EXPANDED: u64 = 1024 * 1024 * 1024;

fn io(e: std::io::Error) -> ApiError {
    ApiError::Transport(e.to_string())
}

fn digest<D: Digest>(path: &Path) -> ApiResult<String> {
    let mut file = std::fs::File::open(path).map_err(io)?;
    let mut hasher = D::new();
    let mut buffer = vec![0; 65536];
    loop {
        match file.read(&mut buffer).map_err(io)? {
            0 => return Ok(hex::encode(hasher.finalize())),
            n => hasher.update(&buffer[..n]),
        }
    }
}

pub fn sha512(path: &Path) -> ApiResult<String> {
    digest::<Sha512>(path)
}

/// Every checksum the site published must match, and there must be at least one.
fn verify(path: &Path, release: &Release) -> ApiResult<()> {
    if release.hashes.is_empty() {
        return invalid("The site publishes no checksum for this file");
    }
    for (kind, expected) in &release.hashes {
        let actual = match kind.as_str() {
            "sha512" => digest::<Sha512>(path)?,
            "sha256" => digest::<Sha256>(path)?,
            "sha1" => digest::<Sha1>(path)?,
            _ => return invalid(format!("Unsupported checksum: {kind}")),
        };
        if !actual.eq_ignore_ascii_case(expected) {
            return invalid(format!("The downloaded file does not match its {kind} checksum"));
        }
    }
    Ok(())
}

/// Reads every entry, so a truncated or disguised archive fails here.
fn check_jar(path: &Path) -> ApiResult<()> {
    let bad = |e: String| ApiError::Invalid(format!("Not a usable jar: {e}"));
    let file = std::fs::File::open(path).map_err(io)?;
    let mut jar = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| bad(e.to_string()))?;
    let mut expanded = 0;
    for i in 0..jar.len() {
        let mut entry = jar.by_index(i).map_err(|e| bad(e.to_string()))?;
        expanded += std::io::copy(&mut (&mut entry).take(MAX_EXPANDED + 1), &mut std::io::sink()).map_err(|e| bad(e.to_string()))?;
        if expanded > MAX_EXPANDED {
            return Err(bad("too large when unpacked".into()));
        }
    }
    if jar.is_empty() { Err(bad("empty".into())) } else { Ok(()) }
}

/// A plain jar name the agent accepts; other characters become `_`.
pub fn file_name(name: &str) -> ApiResult<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim().trim_start_matches('.');
    let Some(stem) = base.len().checked_sub(4).and_then(|i| base.get(i..).filter(|e| e.eq_ignore_ascii_case(".jar")).map(|_| &base[..i]))
    else {
        return invalid(format!("Not a jar: {name}"));
    };
    let clean: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-+ ()[]".contains(c) { c } else { '_' })
        .take(120)
        .collect();
    if clean.is_empty() { invalid(format!("Not a jar: {name}")) } else { Ok(format!("{clean}.jar")) }
}

/// Download into `dir` under the release's file name; size, checksums and jar content are checked.
pub fn fetch(release: &Release, dir: &Path) -> ApiResult<PathBuf> {
    let Some(url) = release.download.as_deref() else {
        return invalid("This version can only be downloaded from its website");
    };
    let path = dir.join(file_name(&release.file_name)?);
    let agent = http::agent(Duration::from_secs(15), Duration::from_secs(300));
    let response = http::get_following(&agent, url, "*/*")?;
    let mut reader = response.into_body().into_reader().take(MAX_BYTES + 1);
    let mut file = std::fs::File::create(&path).map_err(io)?;
    let size = std::io::copy(&mut reader, &mut file).map_err(io)?;
    file.flush().map_err(io)?;
    drop(file);
    if size > MAX_BYTES {
        return invalid("The file is larger than 256 MB");
    }
    if release.size > 0 && release.size != size {
        return invalid("The download is incomplete");
    }
    verify(&path, release)?;
    check_jar(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::plan::tests::release;

    #[test]
    fn names_are_plain_jars() {
        assert_eq!(file_name("Vault-1.7.jar").unwrap(), "Vault-1.7.jar");
        assert_eq!(file_name("../../a&b.JAR").unwrap(), "a_b.jar");
        assert_eq!(file_name("..\\插件.jar").unwrap(), "__.jar");
        assert!(file_name("a.exe").is_err() && file_name(".jar").is_err() && file_name("").is_err());
        assert!(file_name("件jar").is_err());
    }

    #[test]
    fn checks_checksums_and_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jar");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        z.start_file("plugin.yml", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(b"name: A").unwrap();
        z.finish().unwrap();
        check_jar(&path).unwrap();
        let mut r = release("p", "1");
        r.hashes.clear();
        assert!(verify(&path, &r).is_err(), "no checksum");
        r.hashes.insert("sha256".into(), digest::<Sha256>(&path).unwrap().to_uppercase());
        r.hashes.insert("sha1".into(), digest::<Sha1>(&path).unwrap());
        verify(&path, &r).unwrap();
        r.hashes.insert("sha512".into(), "00".into());
        assert!(verify(&path, &r).is_err());
        r.hashes = [("md5".to_string(), "x".to_string())].into();
        assert!(verify(&path, &r).is_err());

        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 10]).unwrap();
        assert!(check_jar(&path).is_err());
        std::fs::write(&path, "<html>").unwrap();
        assert!(check_jar(&path).is_err());
    }
}
