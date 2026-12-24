//! Text of the windows, as in MISF: `locales/zh-tw.json` and `locales/en-us.json` map keys
//! such as `conn.connected` to text, and `{name}` marks a named argument. Slint uses
//! `T.get("key")` / `T.format("key", ["name", value])`; Rust uses [`tr`] / [`trf`].
//! A key missing from a catalog falls back to zh-TW, then to the key itself.

use std::{
    collections::BTreeMap,
    fmt::Display,
    sync::{
        atomic::{AtomicI32, Ordering},
        OnceLock,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    ZhTw,
    EnUs,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::ZhTw, Self::EnUs];

    /// The number Slint's `T.language` holds.
    pub fn index(self) -> i32 {
        Self::ALL.iter().position(|l| *l == self).unwrap_or(0) as i32
    }

    pub fn from_index(index: i32) -> Self {
        usize::try_from(index).ok().and_then(|i| Self::ALL.get(i).copied()).unwrap_or(Self::EnUs)
    }
}

/// The language of the preferences ("system", "zh-TW" or "en"); "system" follows the OS:
/// Chinese shows zh-TW, anything else English.
pub fn resolve(code: &str) -> Language {
    match code {
        "zh-TW" => Language::ZhTw,
        "en" => Language::EnUs,
        _ => match sys_locale::get_locale() {
            Some(l) if l.to_ascii_lowercase().starts_with("zh") => Language::ZhTw,
            _ => Language::EnUs,
        },
    }
}

/// English until [`apply`] runs.
static CURRENT: AtomicI32 = AtomicI32::new(1);

/// Use `code` for [`tr`] / [`trf`]; returns the language for Slint's `T.language`.
pub fn apply(code: &str) -> Language {
    let l = resolve(code);
    CURRENT.store(l.index(), Ordering::Relaxed);
    l
}

pub fn current() -> Language {
    Language::from_index(CURRENT.load(Ordering::Relaxed))
}

fn catalog(language: Language) -> &'static BTreeMap<String, String> {
    static ZH: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    static EN: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    let (cache, source) = match language {
        Language::ZhTw => (&ZH, include_str!("../../locales/zh-tw.json")),
        Language::EnUs => (&EN, include_str!("../../locales/en-us.json")),
    };
    cache.get_or_init(|| serde_json::from_str(source).expect("invalid embedded language catalog"))
}

/// The text of `key` in `language`, for keys that are not literals (from Slint).
pub fn text(language: Language, key: &str) -> &str {
    catalog(language).get(key).or_else(|| catalog(Language::ZhTw).get(key)).map_or(key, String::as_str)
}

/// The text of a key made at run time, in the current language; `None` when no catalog has it.
pub fn lookup(key: &str) -> Option<&'static str> {
    catalog(current()).get(key).or_else(|| catalog(Language::ZhTw).get(key)).map(String::as_str)
}

/// Description of a server.properties key, as translated here (the agent sends English).
pub fn prop_desc(key: &str) -> Option<&'static str> {
    lookup(&format!("propdesc.{key}"))
}

/// The text of `key` in the current language.
pub fn tr(key: &'static str) -> &'static str {
    catalog(current())
        .get(key)
        .or_else(|| catalog(Language::ZhTw).get(key))
        .map_or(key, String::as_str)
}

/// [`tr`] with each `{name}` replaced by its argument.
pub fn trf(key: &'static str, args: &[(&str, &dyn Display)]) -> String {
    let args: Vec<(&str, String)> = args.iter().map(|(n, v)| (*n, v.to_string())).collect();
    fill(tr(key), &args)
}

/// Replace `{name}` in a single pass, so braces in the arguments are never read as names.
/// An unknown name stays as it is.
pub fn fill(template: &str, args: &[(&str, String)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}').map(|e| start + e) else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &rest[start + 1..end];
        match args.iter().find(|(n, _)| *n == name) {
            Some((_, v)) => out.push_str(v),
            None => out.push_str(&rest[start..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// For Slint's `T.format`: `args` alternates names and values.
pub fn format_pairs(language: Language, key: &str, args: &[String]) -> String {
    let pairs: Vec<(&str, String)> =
        args.chunks(2).map(|p| (p[0].as_str(), p.get(1).cloned().unwrap_or_default())).collect();
    fill(text(language, key), &pairs)
}

/// Instance states as the agent reports them.
pub fn status(s: &str) -> String {
    match s {
        "running" => tr("state.running").into(),
        "stopped" => tr("state.stopped").into(),
        "starting" => tr("state.starting").into(),
        "stopping" => tr("state.stopping").into(),
        "created" => tr("state.created").into(),
        other => other.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(value: &str) -> Vec<&str> {
        let mut names: Vec<_> =
            value.split('{').skip(1).filter_map(|p| p.split_once('}').map(|(n, _)| n)).collect();
        names.sort_unstable();
        names
    }

    const SOURCES: &[&str] = &[
        include_str!("i18n.rs"),
        include_str!("../config.rs"),
        include_str!("../main.rs"),
        include_str!("../ui/callbacks.rs"),
        include_str!("../pending.rs"),
        include_str!("../ui/push.rs"),
        include_str!("../state.rs"),
        include_str!("../worker/console.rs"),
        include_str!("../worker/core_jars.rs"),
        include_str!("../worker/files.rs"),
        include_str!("../worker/instances.rs"),
        include_str!("../worker/cart.rs"),
        include_str!("../worker/market.rs"),
        include_str!("../market/plan.rs"),
        include_str!("../ui/cart.rs"),
        include_str!("../worker/mod.rs"),
        include_str!("../worker/plugins.rs"),
        include_str!("../worker/props.rs"),
        include_str!("../worker/settings.rs"),
        include_str!("../worker/snapshots.rs"),
        include_str!("../worker/sources.rs"),
        include_str!("../ui/settings_ui.rs"),
        include_str!("../ssh.rs"),
        include_str!("../ui/view.rs"),
        include_str!("../../ui/app.slint"),
        include_str!("../../ui/controls/code_editor.slint"),
        include_str!("../../ui/controls/log_view.slint"),
        include_str!("../../ui/controls/title_bar.slint"),
        include_str!("../../ui/controls/widgets.slint"),
        include_str!("../../ui/dialogs/confirm.slint"),
        include_str!("../../ui/dialogs/create.slint"),
        include_str!("../../ui/dialogs/delete.slint"),
        include_str!("../../ui/dialogs/cart.slint"),
        include_str!("../../ui/dialogs/instance_settings.slint"),
        include_str!("../../ui/dialogs/market.slint"),
        include_str!("../../ui/dialogs/passphrase.slint"),
        include_str!("../../ui/dialogs/plugin_details.slint"),
        include_str!("../../ui/dialogs/snapshots.slint"),
        include_str!("../../ui/dialogs/upload.slint"),
        include_str!("../../ui/dialogs/world_reset.slint"),
        include_str!("../../ui/instance_header.slint"),
        include_str!("../../ui/instance_list.slint"),
        include_str!("../../ui/settings.slint"),
        include_str!("../../ui/tabs/console.slint"),
        include_str!("../../ui/tabs/files.slint"),
        include_str!("../../ui/tabs/plugins.slint"),
        include_str!("../../ui/tabs/properties.slint"),
    ];

    /// Keys the code names as `"group.name"` literals (a group is a prefix used in the catalogs).
    fn used_keys() -> Vec<String> {
        let zh = catalog(Language::ZhTw);
        let groups: std::collections::BTreeSet<&str> =
            zh.keys().filter_map(|k| k.split_once('.').map(|(g, _)| g)).collect();
        let mut used = Vec::new();
        for src in SOURCES {
            // Every piece between two quotes: a '"' char literal would break odd/even counting.
            for part in src.split('"') {
                let Some((g, rest)) = part.split_once('.') else { continue };
                // File names such as "ssh.rs" in SOURCES above are not keys.
                let keyish = !rest.is_empty()
                    && !matches!(rest, "rs" | "slint" | "json")
                    && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.');
                if keyish && groups.contains(g) {
                    used.push(part.to_string());
                }
            }
        }
        used
    }

    #[test]
    fn catalogs_match() {
        let zh = catalog(Language::ZhTw);
        let en = catalog(Language::EnUs);
        assert_eq!(zh.keys().collect::<Vec<_>>(), en.keys().collect::<Vec<_>>());
        for (key, value) in zh {
            assert!(!value.trim().is_empty() && !en[key].trim().is_empty(), "{key}");
            assert_eq!(placeholders(value), placeholders(&en[key]), "{key}");
        }
    }

    #[test]
    fn every_key_is_known_and_used() {
        let zh = catalog(Language::ZhTw);
        let used = used_keys();
        for k in &used {
            assert!(zh.contains_key(k), "missing translation: {k}");
        }
        // propdesc.<key> is looked up with the property name; checked against the agent below.
        for k in zh.keys().filter(|k| !k.starts_with("propdesc.")) {
            assert!(used.contains(k), "unused translation: {k}");
        }
    }

    /// Every server.properties key the agent lets the GUI set has a description here, and no other.
    /// Needs the agent's source: `ALIGN_AGENT_DIR=<path> cargo test -- --ignored property_descriptions`.
    #[test]
    #[ignore = "needs ALIGN_AGENT_DIR pointing at the Align agent's source"]
    fn property_descriptions_match_the_agent() {
        let dir = std::env::var("ALIGN_AGENT_DIR").expect("set ALIGN_AGENT_DIR");
        let src = std::fs::read_to_string(std::path::Path::new(&dir).join("src/instance/properties.rs"))
            .expect("read the agent's src/instance/properties.rs");
        let mut service: Vec<&str> =
            src.split("
    s(\"").skip(1).filter_map(|p| p.split('"').next()).collect();
        service.sort();
        let ours: Vec<&str> =
            catalog(Language::ZhTw).keys().filter_map(|k| k.strip_prefix("propdesc.")).collect();
        assert!(service.len() > 40, "agent keys not found");
        assert_eq!(ours, service);
    }

    #[test]
    fn formats_in_both_languages() {
        let args = [("host", "h:1".to_string()), ("version", "0.1.0.0".to_string()), ("agent", "ssh:me".to_string())];
        assert_eq!(fill(text(Language::EnUs, "conn.connected_as"), &args), "Connected to h:1, agent version 0.1.0.0, as ssh:me");
        assert_eq!(fill(text(Language::ZhTw, "conn.connected_as"), &args), "已連線到 h:1，agent 版本 0.1.0.0，身分 ssh:me");
        // Braces in an argument are not read as names; unknown names stay.
        assert_eq!(fill("{a} {b}", &[("a", "{b}".into())]), "{b} {b}");
        assert_eq!(
            format_pairs(Language::EnUs, "confirm.discard", &["file".into(), "x.yml".into()]),
            "Discard the unsaved changes to 'x.yml'?"
        );
        assert_eq!(text(Language::EnUs, "no_such.key"), "no_such.key");
        assert_eq!(resolve("en"), Language::EnUs);
        assert_eq!(resolve("zh-TW"), Language::ZhTw);
        assert_eq!(Language::from_index(Language::ZhTw.index()), Language::ZhTw);
    }
}
