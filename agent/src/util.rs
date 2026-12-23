//! Small shared helpers.

use std::{
    io::Write,
    path::Path,
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use regex::Regex;

static NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,31}$").unwrap());

/// Names for instances, jars and tokens: lowercase, digits, `_`, `-`, max 32 chars.
pub fn validate_name(kind: &str, name: &str) -> Result<()> {
    if !NAME_RE.is_match(name) {
        bail!(
            "invalid {kind} name '{name}': use 1-32 chars of a-z, 0-9, '_' or '-', starting with a letter or digit"
        );
    }
    Ok(())
}

/// Write a file atomically (temp file + rename) so a crash never leaves it half written.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        uuid::Uuid::new_v4().simple()
    ));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("rename into {}", path.display()))?;
    Ok(())
}

/// Restrict a file to the owner (secrets: tokens, keys, instance metadata).
pub fn set_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    write_atomic(path, data)?;
    set_private(path);
    Ok(())
}

static COLOR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)§[0-9a-fk-orx]|\x1b\[[0-9;?]*[A-Za-z]").unwrap());

/// Remove Minecraft `§` color codes and ANSI escape sequences.
pub fn strip_colors(s: &str) -> String {
    COLOR_RE.replace_all(s, "").into_owned()
}

/// Keep at most `max` bytes, cutting from the front and noting the truncation.
pub fn truncate_tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…(truncated, showing last {max} bytes)\n{}", &s[start..])
}

/// Version of Align, shared with the GUI, which includes the same file. The last number goes up
/// with every change to the code. Cargo allows three numbers only, so it is kept here.
pub const VERSION: &str = include_str!("version.txt").trim_ascii();

/// User-Agent for outgoing requests (Adoptium, PaperMC): PaperMC requires a
/// name and a contact URL.
pub const USER_AGENT: &str =
    concat!("Align/", env!("CARGO_PKG_VERSION"), " (https://github.com/Sparxilium-Network/Align)");

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Timestamp usable in file names.
pub fn stamp() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string()
}

/// Client for the download sites: HTTPS only, checked against Mozilla's root certificates.
pub fn http_client() -> Result<reqwest::Client> {
    let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|c| reqwest::Certificate::from_der(c))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .https_only(true)
        .tls_certs_only(roots)
        .build()?)
}

/// Hash of a file (hex) and its size.
pub fn hash_file<D: sha2::Digest>(path: &Path) -> Result<(String, u64)> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = D::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok((hex::encode(h.finalize()), size));
        }
        h.update(&buf[..n]);
        size += n as u64;
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_has_four_numbers() {
        let n: Vec<_> = VERSION.split('.').map(|x| x.parse::<u16>()).collect();
        assert!(n.len() == 4 && n.iter().all(Result::is_ok), "{VERSION}");
    }

    #[test]
    fn names() {
        assert!(validate_name("x", "lobby-1").is_ok());
        assert!(validate_name("x", "Lobby").is_err());
        assert!(validate_name("x", "../a").is_err());
        assert!(validate_name("x", "").is_err());
        assert!(validate_name("x", "-a").is_err());
    }

    #[test]
    fn colors() {
        assert_eq!(
            strip_colors("§aThere are §c0§a of §x§f§f§0§0§0§0max"),
            "There are 0 of max"
        );
        assert_eq!(strip_colors("\x1b[31mred\x1b[0m"), "red");
    }

    #[test]
    fn truncation() {
        assert_eq!(truncate_tail("abcdef", 10), "abcdef");
        assert!(truncate_tail("abcdef", 3).ends_with("def"));
    }
}
