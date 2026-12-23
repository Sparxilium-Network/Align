//! Typed access to server.properties settings.
//!
//! `properties_get` shows every supported key with its type and current value;
//! `properties_set` validates values before writing (with a backup), so a typo cannot leave
//! the server with an unparsable setting. Align owns no key: ports, addresses and RCON are the
//! operator's.

use std::sync::Arc;

use anyhow::{Result, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{BootReport, Instance, Manager, StopReport, world};
use crate::{text::{mask, props}, util};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    /// Read at server start.
    Restart,
    /// Only used when a world is first generated (see world_reset).
    NewWorld,
}

#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Int(i64, i64),
    Enum(&'static [&'static str]),
    /// Single line, max length; optional extra check.
    Text(usize, Option<fn(&str) -> Result<()>>),
}

struct Spec {
    key: &'static str,
    kind: Kind,
    effect: Effect,
    desc: &'static str,
}

use Effect::{NewWorld, Restart};
use Kind::{Bool, Enum, Int, Text};

const fn s(key: &'static str, kind: Kind, effect: Effect, desc: &'static str) -> Spec {
    Spec { key, kind, effect, desc }
}

const I32: i64 = i32::MAX as i64;

fn check_level_type(v: &str) -> Result<()> {
    let ok = v.split_once(':').is_some_and(|(ns, p)| {
        !ns.is_empty()
            && !p.is_empty()
            && ns.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_.-".contains(c))
            && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_./-".contains(c))
    });
    if !ok {
        bail!("expected a namespaced id such as minecraft:normal, minecraft:flat, minecraft:large_biomes or minecraft:amplified");
    }
    Ok(())
}

fn check_json(v: &str) -> Result<()> {
    if !v.is_empty() {
        serde_json::from_str::<Value>(v).map_err(|e| anyhow::anyhow!("not valid JSON: {e}"))?;
    }
    Ok(())
}

fn check_sha1(v: &str) -> Result<()> {
    if !v.is_empty() && !(v.len() == 40 && v.chars().all(|c| c.is_ascii_hexdigit())) {
        bail!("expected 40 hex characters or an empty string");
    }
    Ok(())
}

fn check_uuid(v: &str) -> Result<()> {
    if !v.is_empty() && uuid::Uuid::parse_str(v).is_err() {
        bail!("expected a UUID or an empty string");
    }
    Ok(())
}

fn check_url(v: &str) -> Result<()> {
    if !v.is_empty() && !(v.starts_with("http://") || v.starts_with("https://")) {
        bail!("expected an http(s) URL or an empty string");
    }
    Ok(())
}

fn check_level_name(v: &str) -> Result<()> {
    world::check_level_name(v)
}

const SPECS: &[Spec] = &[
    // gameplay
    s("server-port", Int(1, 65535), Restart, "Port players (or the proxy) connect to. Every server on the host needs its own port."),
    s("server-ip", Text(64, None), Restart, "Address to listen on. Empty = every address of the host; set a LAN address for a backend that only the proxy should reach."),
    s("enable-rcon", Bool, Restart, "Remote console. Align does not need it (the console uses the server's input); if enabled, keep rcon.port firewalled."),
    s("rcon.port", Int(1, 65535), Restart, "RCON port (only with enable-rcon)."),
    s("enable-query", Bool, Restart, "GameSpy4 query protocol on query.port (UDP)."),
    s("query.port", Int(1, 65535), Restart, "Query port (only with enable-query)."),
    s("motd", Text(512, None), Restart, "Server list message."),
    s("difficulty", Enum(&["peaceful", "easy", "normal", "hard"]), NewWorld, "Difficulty. Minecraft 26.x stores it in the world, so this only applies to a new world; change an existing world with the /difficulty console command (older versions read it at every start)."),
    s("gamemode", Enum(&["survival", "creative", "adventure", "spectator"]), Restart, "Default game mode for new players."),
    s("force-gamemode", Bool, Restart, "Put players into the default game mode every time they join."),
    s("hardcore", Bool, NewWorld, "Hardcore mode; stored in the world when it is created."),
    s("pvp", Bool, Restart, "Players can damage each other. Removed in 1.21.9; use the pvp game rule."),
    s("allow-flight", Bool, Restart, "Do not kick players for flying (needed by many fly/movement plugins)."),
    s("allow-nether", Bool, Restart, "Allow entering the Nether. Removed in 1.21.9; use the allowEnteringNetherUsingPortals game rule."),
    s("spawn-animals", Bool, Restart, "Spawn animals. Removed in 1.21.2."),
    s("spawn-monsters", Bool, Restart, "Spawn hostile mobs. Removed in 1.21.9; use the spawnMonsters game rule."),
    s("spawn-npcs", Bool, Restart, "Spawn villagers. Removed in 1.21.2."),
    s("spawn-protection", Int(0, 29_999_984), Restart, "Radius around spawn that only operators can build in; 0 disables. Also off while the server has no operators."),
    s("enable-command-block", Bool, Restart, "Allow command blocks. Removed in 1.21.9; use the enableCommandBlocks game rule."),
    s("max-players", Int(0, 100_000), Restart, "Player limit."),
    s("player-idle-timeout", Int(0, 1_000_000), Restart, "Minutes before idle players are kicked; 0 disables."),
    s("op-permission-level", Int(0, 4), Restart, "Permission level given by /op."),
    s("function-permission-level", Int(1, 4), Restart, "Permission level of functions."),
    // access
    s("online-mode", Bool, Restart, "Verify accounts with Mojang. false lets test clients join with any name (offline mode); only for trusted networks."),
    s("white-list", Bool, Restart, "Only whitelisted players may join (can also be changed live with /whitelist on|off). On by default since 26.3."),
    s("enforce-whitelist", Bool, Restart, "Kick players not on the whitelist when it is reloaded."),
    s("enforce-secure-profile", Bool, Restart, "Require signed chat profiles."),
    s("prevent-proxy-connections", Bool, Restart, "Kick players whose ISP/AS differs from the one Mojang's authentication server saw."),
    s("accepts-transfers", Bool, Restart, "Accept players transferred from other servers."),
    s("hide-online-players", Bool, Restart, "Hide the player list in the server list ping."),
    s("enable-status", Bool, Restart, "Show the server as online in the server list."),
    s("log-ips", Bool, Restart, "Log player IP addresses."),
    s("broadcast-console-to-ops", Bool, Restart, "Send console command output to online operators."),
    s("broadcast-rcon-to-ops", Bool, Restart, "Send RCON command output to online operators."),
    s("rate-limit", Int(0, I32), Restart, "Max packets per second per player before kick; 0 disables."),
    // performance
    s("view-distance", Int(3, 32), Restart, "Chunks sent to clients."),
    s("simulation-distance", Int(3, 32), Restart, "Chunks around players that are ticked."),
    s("entity-broadcast-range-percentage", Int(10, 1000), Restart, "Entity visibility range in percent."),
    s("max-tick-time", Int(-1, I32), Restart, "Milliseconds a tick may take before the watchdog stops the server; -1 disables (useful when debugging)."),
    s("network-compression-threshold", Int(-1, I32), Restart, "Packet size from which packets are compressed; -1 disables."),
    s("max-chained-neighbor-updates", Int(-1, I32), Restart, "Limit of chained block updates; negative disables."),
    s("sync-chunk-writes", Bool, Restart, "Write chunks synchronously."),
    s("region-file-compression", Enum(&["deflate", "lz4", "none"]), Restart, "Compression of newly written region data."),
    s("use-native-transport", Bool, Restart, "Use Linux native networking."),
    s("pause-when-empty-seconds", Int(-1, I32), Restart, "Seconds without players before the server pauses ticking (1.21.2 and later)."),
    s("max-world-size", Int(1, 29_999_984), Restart, "World border radius limit in blocks."),
    // world generation
    s("level-name", Text(128, Some(check_level_name)), Restart, "World folder name; a new name loads (or generates) that world on the next start."),
    s("level-seed", Text(64, None), NewWorld, "Seed for a newly generated world; empty = random."),
    s("level-type", Text(128, Some(check_level_type)), NewWorld, "World preset, e.g. minecraft:normal, minecraft:flat, minecraft:large_biomes, minecraft:amplified."),
    s("generator-settings", Text(8192, Some(check_json)), NewWorld, "JSON settings for the world preset (e.g. flat layers)."),
    s("generate-structures", Bool, NewWorld, "Generate structures (villages, ...)."),
    s("initial-enabled-packs", Text(1024, None), NewWorld, "Comma separated data packs enabled when the world is created."),
    s("initial-disabled-packs", Text(1024, None), NewWorld, "Comma separated data packs disabled when the world is created."),
    // resource pack
    s("resource-pack", Text(2048, Some(check_url)), Restart, "Resource pack download URL; empty for none."),
    s("resource-pack-sha1", Text(40, Some(check_sha1)), Restart, "SHA-1 of the resource pack."),
    s("resource-pack-id", Text(36, Some(check_uuid)), Restart, "UUID of the resource pack."),
    s("resource-pack-prompt", Text(1024, None), Restart, "Message shown when asking players to accept the pack."),
    s("require-resource-pack", Bool, Restart, "Kick players who decline the resource pack."),
    // misc
    s("text-filtering-config", Text(1024, None), Restart, "Chat text filtering configuration."),
    s("bug-report-link", Text(2048, Some(check_url)), Restart, "Link shown in the client's report screen."),
];

/// Keys Align would refuse to change. Empty: the operator owns every setting. Kept so the
/// shared code paths (file_write checks, properties_get's "managed" group) stay in one place.
pub const MANAGED_PROPS: &[&str] = &[];
pub const FORCED_PROPS: &[(&str, &str)] = &[];

fn spec(key: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.key == key)
}

/// Settings the server reads at every start.
pub(super) fn restart_keys() -> impl Iterator<Item = &'static str> {
    SPECS.iter().filter(|s| s.effect == Effect::Restart).map(|s| s.key)
}

fn managed(key: &str) -> bool {
    MANAGED_PROPS.contains(&key) || FORCED_PROPS.iter().any(|(k, _)| *k == key)
}

fn type_label(k: Kind) -> String {
    match k {
        Bool => "boolean".into(),
        Int(lo, hi) => format!("integer {lo}..{hi}"),
        Enum(v) => format!("one of: {}", v.join(", ")),
        Text(n, _) => format!("text (single line, max {n} chars)"),
    }
}

/// Java .properties value unescaping (the subset Minecraft writes).
pub fn unescape(v: &str) -> String {
    let mut out = String::new();
    let mut it = v.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('f') => out.push('\x0c'),
            Some('u') => {
                let hex: String = it.by_ref().take(4).collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(ch) => out.push(ch),
                    None => out.push_str(&hex),
                }
            }
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Java .properties value escaping (non-ASCII is kept as UTF-8, which the server reads).
pub fn escape(v: &str) -> String {
    let mut out = String::new();
    for (i, c) in v.chars().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            ':' | '=' | '#' | '!' => {
                out.push('\\');
                out.push(c);
            }
            ' ' if i == 0 => out.push_str("\\ "),
            _ => out.push(c),
        }
    }
    out
}

/// Normalize and validate a value for `spec`; returns the plain (unescaped) string.
fn normalize(sp: &Spec, v: &Value) -> Result<String> {
    let as_text = || -> Result<String> {
        Ok(match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => bail!("expected {}", type_label(sp.kind)),
        })
    };
    match sp.kind {
        Bool => match v {
            Value::Bool(b) => Ok(b.to_string()),
            Value::String(s) if s.eq_ignore_ascii_case("true") => Ok("true".into()),
            Value::String(s) if s.eq_ignore_ascii_case("false") => Ok("false".into()),
            _ => bail!("expected true or false"),
        },
        Int(lo, hi) => {
            let n: i64 = match v {
                Value::Number(n) => n.as_i64().ok_or_else(|| anyhow::anyhow!("expected an integer"))?,
                Value::String(s) => s.trim().parse().map_err(|_| anyhow::anyhow!("expected an integer"))?,
                _ => bail!("expected an integer"),
            };
            if n < lo || n > hi {
                bail!("must be between {lo} and {hi}");
            }
            Ok(n.to_string())
        }
        Enum(allowed) => {
            let t = as_text()?.trim().to_ascii_lowercase();
            if !allowed.contains(&t.as_str()) {
                bail!("must be one of: {}", allowed.join(", "));
            }
            Ok(t)
        }
        Text(max, check) => {
            let t = as_text()?;
            if t.contains(mask::PLACEHOLDER) {
                bail!("contains {}; pass the real value", mask::PLACEHOLDER);
            }
            if t.chars().count() > max {
                bail!("longer than {max} characters");
            }
            if t.chars().any(|c| c == '\n' || c == '\r' || c == '\0') {
                bail!("must be a single line");
            }
            if let Some(f) = check {
                f(&t)?;
            }
            Ok(t)
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Change {
    pub key: String,
    pub old: Option<String>,
    pub new: String,
    pub effect: Effect,
}

#[derive(Debug, Serialize)]
pub struct SetReport {
    pub changed: Vec<Change>,
    pub unchanged: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<RestartReport>,
    pub notes: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RestartReport {
    pub stop: StopReport,
    pub boot: BootReport,
}

impl Manager {
    pub fn properties_get(&self, inst: &Arc<Instance>, mask_secrets: bool) -> Result<Value> {
        Self::require_server(inst, "server.properties")?;
        let text = props::PropsFile::read(&self.dir(&inst.name).join("server.properties"))?.text;
        let current: Vec<(String, String)> = props::parse(&text);
        // Values go through the same masking as file_read (secrets, URL credentials).
        let shown = |k: &str, v: &str| -> String {
            if !mask_secrets {
                return unescape(v);
            }
            let line = mask::mask_line(&format!("{k}={}", unescape(v)));
            line[k.len() + 1..].to_string()
        };
        let get = |k: &str| current.iter().rfind(|(kk, _)| kk == k).map(|(_, v)| shown(k, v));

        let settable: Vec<Value> = SPECS
            .iter()
            .map(|sp| {
                json!({
                    "key": sp.key,
                    "value": get(sp.key),
                    "type": type_label(sp.kind),
                    "effect": sp.effect,
                    "description": sp.desc,
                })
            })
            .collect();
        let mut managed_v = Map::new();
        for k in MANAGED_PROPS.iter().copied().chain(FORCED_PROPS.iter().map(|(k, _)| *k)) {
            let v = if k == "rcon.password" { Some("(hidden)".to_string()) } else { get(k) };
            managed_v.insert(k.to_string(), json!(v));
        }
        let mut other = Map::new();
        for (k, v) in &current {
            if spec(k).is_none() && !managed(k) {
                other.insert(k.clone(), json!(shown(k, v)));
            }
        }
        Ok(json!({
            "settable": settable,
            "managed": managed_v,
            "other": other,
            "note": "Change settable keys with properties_set (validated, backed up). value null = not in the file (server default). \
                     'managed' keys belong to the MCP service and cannot be changed. 'other' keys are not validated here; \
                     edit them with file_edit if really needed. effect=new_world keys only apply to a newly generated world (world_reset).",
        }))
    }

    pub async fn properties_set(
        &self,
        inst: &Arc<Instance>,
        values: &Map<String, Value>,
        restart: bool,
    ) -> Result<SetReport> {
        Self::require_server(inst, "server.properties")?;
        if values.is_empty() {
            bail!("values is empty");
        }
        let mut errors = vec![];
        let mut wanted: Vec<(&'static Spec, String)> = vec![];
        for (k, v) in values {
            if managed(k) {
                errors.push(format!("{k}: managed by the MCP service, cannot be changed"));
                continue;
            }
            let Some(sp) = spec(k) else {
                errors.push(format!(
                    "{k}: not a supported key (see properties_get; unlisted keys can be edited with file_edit)"
                ));
                continue;
            };
            match normalize(sp, v) {
                Ok(n) => wanted.push((sp, n)),
                Err(e) => errors.push(format!("{k}: {e}")),
            }
        }
        if !errors.is_empty() {
            bail!("nothing was written:\n- {}", errors.join("\n- "));
        }

        let path = self.dir(&inst.name).join("server.properties");
        let file = props::PropsFile::read(&path)?;
        let old_text = &file.text;
        let mut changed = vec![];
        let mut unchanged = vec![];
        let mut kv: Vec<(&str, String)> = vec![];
        for (sp, new) in &wanted {
            let old = props::get(old_text, sp.key).map(|v| unescape(&v));
            if old.as_deref() == Some(new.as_str()) {
                unchanged.push(sp.key.to_string());
                continue;
            }
            kv.push((sp.key, escape(new)));
            changed.push(Change {
                key: sp.key.to_string(),
                old,
                new: new.clone(),
                effect: sp.effect,
            });
        }

        let mut notes = vec![];
        let mut backup = None;
        if !changed.is_empty() {
            backup = self.backup_file(inst, "server.properties", &path)?;
            let new_text = props::set_many(old_text, &kv);
            util::write_atomic(&path, &file.encode(&new_text))?;
            self.note_write(inst, super::pending::PROPERTIES, Some(old_text), &new_text);
        }
        if changed.iter().any(|c| c.effect == Effect::NewWorld) {
            notes.push(
                "new_world settings only apply when a world is generated: stop the instance and use world_reset to get a new world."
                    .to_string(),
            );
        }
        let running = inst.proc().is_some();
        let mut restart_report = None;
        if !changed.is_empty() && running {
            if restart {
                let (stop, boot) = self.restart(inst).await?;
                restart_report = Some(RestartReport { stop, boot });
            } else {
                notes.push(
                    "The instance is running: changes apply after a restart (instance_restart, or properties_set with restart=true)."
                        .to_string(),
                );
            }
        } else if !changed.is_empty() {
            notes.push("Changes apply on the next instance_start.".to_string());
        }
        Ok(SetReport {
            changed,
            unchanged,
            backup,
            restart: restart_report,
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_round_trip() {
        assert_eq!(unescape("minecraft\\:normal"), "minecraft:normal");
        assert_eq!(escape("minecraft:normal"), "minecraft\\:normal");
        assert_eq!(unescape("\\u00e9t\\u00e9"), "été");
        for s in ["a=b:c#d!e\\f", " lead", "中文 motd", "{\"layers\":[]}"] {
            assert_eq!(unescape(&escape(s)), s);
        }
    }

    #[test]
    fn validation() {
        let v = |k: &str, j: Value| normalize(spec(k).unwrap(), &j);
        assert_eq!(v("pvp", json!(false)).unwrap(), "false");
        assert_eq!(v("pvp", json!("TRUE")).unwrap(), "true");
        assert!(v("pvp", json!(1)).is_err());
        assert_eq!(v("view-distance", json!("12")).unwrap(), "12");
        assert!(v("view-distance", json!(64)).is_err());
        assert_eq!(v("difficulty", json!("Hard")).unwrap(), "hard");
        assert!(v("difficulty", json!("insane")).is_err());
        assert!(v("motd", json!("a\nb")).is_err());
        assert_eq!(v("level-seed", json!(12345)).unwrap(), "12345");
        assert!(v("level-type", json!("flat")).is_err());
        assert!(v("level-type", json!("minecraft:flat")).is_ok());
        assert!(v("generator-settings", json!("{bad")).is_err());
        assert!(v("level-name", json!("../x")).is_err());
        assert!(v("resource-pack-sha1", json!("xyz")).is_err());
        assert!(v("max-tick-time", json!(-1)).is_ok());
        assert!(v("resource-pack", json!("https://u:__ALIGN_REDACTED__@x/p.zip")).is_err());
    }

    #[test]
    fn catalog_is_consistent() {
        for sp in SPECS {
            assert!(!managed(sp.key), "{} is both settable and managed", sp.key);
        }
        let mut keys: Vec<_> = SPECS.iter().map(|s| s.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), SPECS.len(), "duplicate key in SPECS");
    }
}
