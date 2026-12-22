//! A ZIP with the plugin jars, and a shell script that downloads the same versions again.

use std::{
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use serde_json::json;

use super::{
    Installed,
    api::TargetEnvironment,
    http::{USER_AGENT, validate_url},
    site,
};

/// `plugins/<file>` for every jar plus `manifest.json`; nothing else of the server.
/// Same layout as Smart Plugin Assistant's export.
pub fn zip(name: &str, target: Option<&TargetEnvironment>, jars: &[(Installed, PathBuf)], dest: &Path) -> anyhow::Result<()> {
    let dir = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let temp = tempfile::Builder::new().prefix(".align-export-").tempfile_in(dir)?;
    {
        let mut z = ::zip::ZipWriter::new(BufWriter::new(temp.as_file()));
        let o = ::zip::write::SimpleFileOptions::default();
        z.start_file("manifest.json", o)?;
        let plugins: Vec<_> = jars
            .iter()
            .map(|(p, _)| {
                json!({
                    "fileName": p.file, "sha512": p.sha512, "size": p.size, "version": p.version, "enabled": !p.disabled,
                    "providerId": p.link.as_ref().map(|l| &l.provider), "projectId": p.link.as_ref().map(|l| &l.project),
                    "releaseId": p.link.as_ref().map(|l| &l.release), "publishedAt": p.link.as_ref().map_or(0, |l| l.published_at),
                })
            })
            .collect();
        z.write_all(&serde_json::to_vec_pretty(&json!({"schema": 1, "name": name, "target": target, "plugins": plugins}))?)?;
        for (p, path) in jars {
            z.start_file(format!("plugins/{}", p.file), o)?;
            std::io::copy(&mut std::fs::File::open(path)?, &mut z)?;
        }
        z.finish()?.flush()?;
    }
    temp.persist(dest)?;
    Ok(())
}

/// POSIX single-quote quoting.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

const HEADER: &str = r#"#!/usr/bin/env bash
# Run in the server's folder. Existing files in plugins/ are never replaced.
set -u
mkdir -p plugins
failures=0
checksum() {
  if command -v sha512sum >/dev/null 2>&1; then sha512sum "$1" | awk '{print $1}';
  elif command -v shasum >/dev/null 2>&1; then shasum -a 512 "$1" | awk '{print $1}';
  else return 1; fi
}
download() {
  local name="$1" url="$2" expected="$3" tmp actual
  if [ -e "plugins/$name" ] || [ -L "plugins/$name" ]; then
    printf '%s\n' "plugins/$name already exists; not replaced"; return 1
  fi
  tmp=$(mktemp plugins/.align-download.XXXXXX) || return 1
  if ! curl --fail --location --proto '=https' --proto-redir '=https' --connect-timeout 15 --max-time 300 --user-agent '@UA@' --output "$tmp" -- "$url"; then
    rm -f -- "$tmp"; return 1
  fi
  actual=$(checksum "$tmp") || { rm -f -- "$tmp"; return 1; }
  if [ "$actual" != "$expected" ]; then
    printf '%s\n' "Checksum mismatch: $name"; rm -f -- "$tmp"; return 1
  fi
  chmod 644 "$tmp" && mv -- "$tmp" "plugins/$name"
}
"#;

/// The script and the files it can only name (unknown origin, or no direct download).
pub fn script(name: &str, plugins: &[Installed], target: &TargetEnvironment) -> (String, Vec<String>) {
    // Any channel: the installed version is wanted again, whatever it was.
    let any = TargetEnvironment { allow_prereleases: true, ..target.clone() };
    let urls = super::parallel(plugins, |p| {
        let l = p.link.as_ref()?;
        let url = site(&l.provider).and_then(|s| s.release(Some(&l.project), &l.release, &any)).ok()?.download?;
        validate_url(&url).ok().map(|u| u.to_string())
    });
    render(name, plugins, &urls)
}

fn render(name: &str, plugins: &[Installed], urls: &[Option<String>]) -> (String, Vec<String>) {
    let mut out = HEADER.replace("@UA@", USER_AGENT);
    out.push_str(&format!("printf '%s\\n' {}\n", quote(&format!("Align: plugins of {name}"))));
    let mut manual = Vec::new();
    for (p, url) in plugins.iter().zip(urls) {
        match url {
            Some(url) => out.push_str(&format!(
                "download {} {} {} || {{ failures=$((failures + 1)); printf '%s\\n' {}; }}\n",
                quote(&p.file),
                quote(url),
                quote(&p.sha512),
                quote(&format!("Failed: {}", p.file))
            )),
            None => {
                out.push_str(&format!("printf '%s\\n' {}\n", quote(&format!("Copy by hand: {}", p.file))));
                manual.push(p.file.clone());
            }
        }
    }
    out.push_str("printf 'Failures: %s\\n' \"$failures\"\n[ \"$failures\" -eq 0 ]\n");
    (out, manual)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(file: &str) -> Installed {
        Installed { name: "A".into(), file: file.into(), version: "1".into(), size: 1, sha512: "ab".into(), disabled: false, link: None }
    }

    #[test]
    fn script_quotes_and_lists_manual_files() {
        let p = [plugin("it's.jar"), plugin("$(x).jar")];
        let (s, manual) = render("lobby", &p, &[Some("https://cdn/a.jar".into()), None]);
        assert!(s.contains(r#"download 'it'"'"'s.jar' 'https://cdn/a.jar' 'ab' ||"#), "{s}");
        assert!(s.contains("'Copy by hand: $(x).jar'") && !s.contains("@UA@") && !s.contains('\r'));
        assert_eq!(manual, ["$(x).jar"]);
    }

    #[test]
    fn zip_holds_jars_and_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let jar = dir.path().join("x");
        std::fs::write(&jar, "jar").unwrap();
        let dest = dir.path().join("out.zip");
        zip("lobby", None, &[(plugin("A.jar"), jar)], &dest).unwrap();
        let mut z = ::zip::ZipArchive::new(std::fs::File::open(&dest).unwrap()).unwrap();
        let m: serde_json::Value = serde_json::from_reader(z.by_name("manifest.json").unwrap()).unwrap();
        assert_eq!((&m["schema"], &m["plugins"][0]["fileName"]), (&json!(1), &json!("A.jar")));
        assert_eq!(z.by_name("plugins/A.jar").unwrap().size(), 3);
        assert_eq!(z.len(), 2);
    }
}
