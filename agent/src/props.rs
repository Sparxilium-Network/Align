//! Line-preserving editing of `server.properties`.

use std::path::Path;

use anyhow::{Context, Result};

/// The text of a properties file and how its bytes were read. Like Minecraft, a file that is
/// not UTF-8 is read as ISO-8859-1, one character per byte, so [`PropsFile::encode`] gives
/// every untouched byte back whatever the real encoding is (Big5, GBK, Latin-1, ...).
#[derive(Default)]
pub struct PropsFile {
    pub text: String,
    latin1: bool,
}

impl PropsFile {
    /// A missing file reads as empty; any other read error is returned, never hidden, because
    /// callers write the file back.
    pub fn read(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(b) => Ok(Self::decode(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
        }
    }

    fn decode(bytes: Vec<u8>) -> Self {
        match String::from_utf8(bytes) {
            Ok(text) => Self { text, latin1: false },
            Err(e) => Self { text: e.as_bytes().iter().map(|&b| b as char).collect(), latin1: true },
        }
    }

    /// Bytes for an edited version of this file. In an ISO-8859-1 file, characters that do not
    /// fit in a byte become `\uXXXX`, which the properties format defines.
    pub fn encode(&self, text: &str) -> Vec<u8> {
        if !self.latin1 {
            return text.as_bytes().to_vec();
        }
        let mut out = Vec::with_capacity(text.len());
        for c in text.chars() {
            match u8::try_from(c as u32) {
                Ok(b) => out.push(b),
                Err(_) => {
                    for u in c.encode_utf16(&mut [0; 2]) {
                        out.extend(format!("\\u{u:04x}").bytes());
                    }
                }
            }
        }
        out
    }
}

/// Parse `key=value` pairs (comments and blank lines ignored).
pub fn parse(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let t = l.trim_start();
            if t.is_empty() || t.starts_with('#') || t.starts_with('!') {
                return None;
            }
            let (k, v) = t.split_once(['=', ':']).unwrap_or((t, ""));
            Some((k.trim().to_string(), v.trim_start().to_string()))
        })
        .collect()
}

pub fn get(text: &str, key: &str) -> Option<String> {
    parse(text).into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Set keys in place, appending missing ones. Other lines are kept untouched.
pub fn set_many(text: &str, kv: &[(&str, String)]) -> String {
    let mut done = vec![false; kv.len()];
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        let key = if t.starts_with('#') || t.starts_with('!') || t.is_empty() {
            None
        } else {
            Some(t.split_once(['=', ':']).map(|(k, _)| k).unwrap_or(t).trim())
        };
        match key.and_then(|k| kv.iter().position(|(kk, _)| *kk == k)) {
            Some(i) if !done[i] => {
                out.push(format!("{}={}", kv[i].0, kv[i].1));
                done[i] = true;
            }
            Some(_) => {} // drop duplicate definitions of managed keys
            None => out.push(line.to_string()),
        }
    }
    for (i, (k, v)) in kv.iter().enumerate() {
        if !done[i] {
            out.push(format!("{k}={v}"));
        }
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_preserves_other_lines() {
        let src = "#Minecraft\nmotd=hi\nserver-port=1\nserver-port=2\nlevel-seed=\n";
        let out = set_many(src, &[("server-port", "65000".into()), ("rcon.port", "35000".into())]);
        assert_eq!(out, "#Minecraft\nmotd=hi\nserver-port=65000\nlevel-seed=\nrcon.port=35000\n");
        assert_eq!(get(&out, "server-port").as_deref(), Some("65000"));
        assert_eq!(get(&out, "level-seed").as_deref(), Some(""));
    }

    #[test]
    fn other_encodings_survive_an_edit() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("server.properties");
        assert_eq!(PropsFile::read(&p).unwrap().text, "", "missing file");
        // "伺服器" in Big5, which is not valid UTF-8
        let motd = b"motd=\xa6\xf8\xaaA\xbe\xb9\n";
        let src = [&b"level-name=lobby\n"[..], motd, b"server-port=25600\n"].concat();
        std::fs::write(&p, &src).unwrap();
        let f = PropsFile::read(&p).unwrap();
        assert_eq!(get(&f.text, "level-name").as_deref(), Some("lobby"));
        assert_eq!(f.encode(&f.text), src);
        let out = f.encode(&set_many(&f.text, &[("server-port", "25601".into()), ("level-seed", "中".into())]));
        let want = [&b"level-name=lobby\n"[..], motd, b"server-port=25601\nlevel-seed=\\u4e2d\n"].concat();
        assert_eq!(out, want);
        // UTF-8 files stay UTF-8, and an unreadable path is an error, not an empty file
        let f = PropsFile::decode("motd=伺服器\n".into());
        assert_eq!(f.encode(&f.text), "motd=伺服器\n".as_bytes());
        assert!(PropsFile::read(d.path()).is_err());
    }
}
