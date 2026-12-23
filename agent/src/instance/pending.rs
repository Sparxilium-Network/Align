//! What was changed since a running instance started and is not in effect yet.
//!
//! At every start the plugins and server.properties are remembered as the server reads them;
//! listings compare them with what is on disk now. Other config files are only known to have
//! been edited through Align: whether a plugin has reloaded one cannot be seen from outside.

use std::collections::BTreeMap;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{Instance, Manager, properties};
use crate::text::props;

pub const PROPERTIES: &str = "server.properties";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Plugin,
    Property,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    /// Not loaded yet.
    Added,
    Changed,
    /// Still loaded although its jar is gone.
    Removed,
    /// Still loaded although turned off.
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pending {
    pub kind: What,
    /// Plugin name, settings key, or path in the instance folder.
    pub name: String,
    pub change: How,
    /// The settings value the server is running with (absent when it was not in the file).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<String>,
}

/// Plugin name -> SHA-512 of its jar (`None`: unreadable at that moment) and whether it is off.
type Plugins = BTreeMap<String, (Option<String>, bool)>;
type Props = BTreeMap<String, String>;

#[derive(Debug, Default)]
pub struct Baseline {
    plugins: Plugins,
    props: Props,
    /// Files written since the start -> hash of what they held at the start (`None`: no file).
    edited: BTreeMap<String, Option<String>>,
}

fn hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

impl Baseline {
    fn note_write(&mut self, rel: &str, old: Option<&str>, new: &str) {
        // Until Align writes this file, only /whitelist changed this setting, at once.
        if rel == PROPERTIES && !self.edited.contains_key(rel) {
            match old.and_then(|t| props::get(t, "white-list")) {
                Some(v) => self.props.insert("white-list".into(), v),
                None => self.props.remove("white-list"),
            };
        }
        let first = self.edited.entry(rel.to_string()).or_insert_with(|| old.map(hash));
        if first.as_deref() == Some(hash(new).as_str()) {
            self.edited.remove(rel);
        }
    }

    fn compare(&self, plugins: &Plugins, props: &Props) -> Vec<Pending> {
        let mut out = Vec::new();
        let mut add = |kind, name: &str, change, running| {
            out.push(Pending { kind, name: name.to_string(), change, running });
        };
        for (name, (sha, off)) in plugins {
            let before = self.plugins.get(name).filter(|(_, off)| !off);
            match (before, off) {
                (Some(_), true) => add(What::Plugin, name, How::Disabled, None),
                (None, false) => add(What::Plugin, name, How::Added, None),
                (Some((Some(old), _)), false) if sha.as_ref().is_some_and(|s| s != old) => {
                    add(What::Plugin, name, How::Changed, None);
                }
                _ => {}
            }
        }
        for (name, (_, off)) in &self.plugins {
            if !off && !plugins.contains_key(name) {
                add(What::Plugin, name, How::Removed, None);
            }
        }
        for key in properties::restart_keys() {
            // The server writes this one itself when /whitelist on|off is used.
            if key == "white-list" && !self.edited.contains_key(PROPERTIES) {
                continue;
            }
            let (old, new) = (self.props.get(key), props.get(key));
            if old != new {
                add(What::Property, key, How::Changed, old.cloned());
            }
        }
        for rel in self.edited.keys().filter(|r| *r != PROPERTIES) {
            add(What::File, rel, How::Changed, None);
        }
        out
    }
}

impl Manager {
    fn plugins_now(&self, name: &str) -> Plugins {
        self.installed_plugins(name)
            .into_iter()
            .map(|p| {
                let sha = self.plugin_identity(name, &p.file).ok().map(|i| i.sha512);
                (p.name, (sha, p.disabled))
            })
            .collect()
    }

    fn props_now(&self, name: &str) -> Props {
        let text = props::PropsFile::read(&self.dir(name).join(PROPERTIES)).map(|f| f.text).unwrap_or_default();
        props::parse(&text).into_iter().map(|(k, v)| (k, properties::unescape(&v))).collect()
    }

    /// Remember what the server is about to load. Call right before starting it.
    pub(super) fn baseline(&self, name: &str) -> Baseline {
        Baseline { plugins: self.plugins_now(name), props: self.props_now(name), edited: BTreeMap::new() }
    }

    /// Jars in plugins/update/ replace the installed ones while the server starts.
    pub(super) fn has_update_folder(&self, name: &str) -> bool {
        std::fs::read_dir(self.dir(name).join("plugins/update")).is_ok_and(|mut d| d.next().is_some())
    }

    /// Take over what the server itself wrote while starting (missing settings, jars from the
    /// update folder), so that it does not count as a change.
    pub(super) fn settle_baseline(&self, inst: &Instance, updated_plugins: bool) {
        let props = self.props_now(&inst.name);
        let plugins = updated_plugins.then(|| self.plugins_now(&inst.name));
        if let Some(b) = inst.rt.lock().unwrap().baseline.as_mut() {
            if !b.edited.contains_key(PROPERTIES) {
                b.props = props;
            }
            if let Some(p) = plugins {
                b.plugins = p;
            }
        }
    }

    /// Call after Align changed a file of an instance.
    pub(super) fn note_write(&self, inst: &Instance, rel: &str, old: Option<&str>, new: &str) {
        let mut rt = inst.rt.lock().unwrap();
        if rt.proc.is_some()
            && let Some(b) = rt.baseline.as_mut()
        {
            b.note_write(rel, old, new);
        }
    }

    /// Changes that take effect with the next restart; empty while the instance is not running.
    pub(super) fn pending(&self, inst: &Instance) -> Vec<Pending> {
        if inst.proc().is_none() {
            return Vec::new();
        }
        let (plugins, props) = (self.plugins_now(&inst.name), self.props_now(&inst.name));
        let root = self.dir(&inst.name);
        let mut out = match inst.rt.lock().unwrap().baseline.as_ref() {
            Some(b) => b.compare(&plugins, &props),
            None => Vec::new(),
        };
        out.retain(|p| p.kind != What::File || root.join(&p.name).exists());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugins(list: &[(&str, &str, bool)]) -> Plugins {
        list.iter().map(|(n, s, off)| (n.to_string(), (Some(s.to_string()), *off))).collect()
    }

    fn props(list: &[(&str, &str)]) -> Props {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn shown(v: &[Pending]) -> Vec<(String, How)> {
        v.iter().map(|p| (p.name.clone(), p.change)).collect()
    }

    #[test]
    fn plugin_changes() {
        let b = Baseline {
            plugins: plugins(&[("Same", "1", false), ("New", "1", false), ("Off", "1", false), ("Gone", "1", false), ("WasOff", "1", true), ("On", "1", true)]),
            ..Default::default()
        };
        let now = plugins(&[("Same", "1", false), ("New", "2", false), ("Off", "1", true), ("WasOff", "2", true), ("On", "1", false), ("Fresh", "1", false)]);
        let mut got = shown(&b.compare(&now, &Props::new()));
        got.sort_by(|a, b| a.0.cmp(&b.0));
        let want = [("Fresh", How::Added), ("Gone", How::Removed), ("New", How::Changed), ("Off", How::Disabled), ("On", How::Added)];
        assert_eq!(got, want.map(|(n, h)| (n.to_string(), h)));
        // A jar that cannot be read at this moment is not reported as changed.
        let mut now = b.plugins.clone();
        now.get_mut("Same").unwrap().0 = None;
        assert!(b.compare(&now, &Props::new()).is_empty());
    }

    #[test]
    fn property_changes() {
        let mut b = Baseline {
            props: props(&[("motd", "a"), ("white-list", "false"), ("level-seed", "1"), ("max-players", "20")]),
            ..Default::default()
        };
        // level-seed waits for a new world, not a restart; white-list was changed by the server.
        let now = props(&[("motd", "b"), ("white-list", "true"), ("level-seed", "2"), ("max-players", "20")]);
        let got = b.compare(&Plugins::new(), &now);
        assert_eq!(shown(&got), [("motd".to_string(), How::Changed)]);
        assert_eq!(got[0].running.as_deref(), Some("a"));
        // Another setting is edited after /whitelist on: still nothing to wait for.
        b.note_write(PROPERTIES, Some("white-list=true"), "white-list=true\nmotd=b");
        assert_eq!(b.compare(&Plugins::new(), &now).len(), 1);
        // Turned off in the file: that does need a restart.
        b.note_write(PROPERTIES, Some("white-list=true\nmotd=b"), "white-list=false\nmotd=b");
        let off = props(&[("motd", "a"), ("white-list", "false"), ("max-players", "20")]);
        assert_eq!(shown(&b.compare(&Plugins::new(), &off)), [("white-list".to_string(), How::Changed)]);
    }

    #[test]
    fn edited_files() {
        let mut b = Baseline::default();
        b.note_write("plugins/A/config.yml", Some("one"), "two");
        b.note_write("plugins/A/config.yml", Some("two"), "three");
        b.note_write("plugins/A/new.yml", None, "");
        let none = (Plugins::new(), Props::new());
        assert_eq!(b.compare(&none.0, &none.1).len(), 2);
        // Back to what the server started with: nothing is waiting.
        b.note_write("plugins/A/config.yml", Some("three"), "one");
        assert_eq!(shown(&b.compare(&none.0, &none.1)), [("plugins/A/new.yml".to_string(), How::Changed)]);
    }
}
