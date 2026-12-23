//! Changes of the selected instance that its running server has not taken over yet
//! (`pending` in the agent's `instance_list`). The rows of the plugin, settings and file tabs
//! look their own state up here, so a poll never rebuilds a row somebody is editing.

use std::{cell::RefCell, collections::BTreeMap};

use serde_json::Value;
use slint::ComponentHandle;

use crate::{
    AppWindow, Pending,
    text::i18n::trf,
};

/// (kind, name) -> how it changed; settings also have the value still in use.
#[derive(Default, PartialEq, Clone)]
pub struct Changes(BTreeMap<(String, String), (String, Option<String>)>);

thread_local! {
    static SHOWN: RefCell<Changes> = RefCell::default();
}

/// How many changes wait for a restart (0 for an agent too old to tell).
pub fn count(instance: &Value) -> usize {
    instance["pending"].as_array().map_or(0, Vec::len)
}

impl Changes {
    pub fn of(instance: Option<&Value>) -> Self {
        let list = instance.and_then(|i| i["pending"].as_array()).into_iter().flatten();
        Self(
            list.filter_map(|p| {
                let text = |k: &str| p[k].as_str().map(str::to_string);
                Some(((text("kind")?, text("name")?), (text("change")?, text("running"))))
            })
            .collect(),
        )
    }

    fn count(&self, kind: &str) -> i32 {
        self.0.keys().filter(|(k, _)| k == kind).count() as i32
    }

    /// The changed names for the banner, the first few of them.
    fn names(&self) -> String {
        const MAX: usize = 4;
        let mut names: Vec<&str> = self.0.keys().map(|(_, n)| n.as_str()).take(MAX).collect();
        if self.0.len() > MAX {
            names.push("…");
        }
        names.join(", ")
    }

    fn removed(&self) -> String {
        let gone = self.0.iter().filter(|((k, _), (how, _))| k == "plugin" && how == "removed");
        gone.map(|((_, n), _)| n.as_str()).collect::<Vec<_>>().join(", ")
    }

    /// "" when `name` is in effect. A folder is marked when a file below it is.
    fn change(&self, kind: &str, name: &str) -> String {
        let hit = match kind {
            "folder" => {
                let inside = format!("{name}/");
                self.0.iter().find(|((k, n), _)| k == "file" && n.starts_with(&inside))
            }
            // Its settings are listed one by one, not as an edited file.
            "file" if name == "server.properties" => self.0.iter().find(|((k, _), _)| k == "property"),
            _ => self.0.iter().find(|((k, n), _)| k == kind && n == name),
        };
        hit.map(|(_, (how, _))| how.clone()).unwrap_or_default()
    }

    fn running(&self, name: &str) -> String {
        self.0
            .get(&("property".to_string(), name.to_string()))
            .and_then(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    /// Show these changes. On the UI thread.
    pub fn show(self, ui: &AppWindow) {
        let p = ui.global::<Pending>();
        // Also when nothing changed: the banner's text follows the language.
        p.set_total(self.0.len() as i32);
        p.set_summary(if self.0.is_empty() { String::new() } else { trf("pending.summary", &[("names", &self.names())]) }.into());
        if SHOWN.with_borrow(|s| *s == self) {
            return;
        }
        p.set_plugins(self.count("plugin"));
        p.set_properties(self.count("property"));
        p.set_files(self.count("file"));
        p.set_removed(self.removed().into());
        SHOWN.set(self);
        p.set_rev(p.get_rev().wrapping_add(1));
    }
}

pub fn wire(ui: &AppWindow) {
    let p = ui.global::<Pending>();
    p.on_lookup(|kind, name, _| SHOWN.with_borrow(|s| s.change(&kind, &name)).into());
    p.on_lookup_running(|name, _| SHOWN.with_borrow(|s| s.running(&name)).into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lookups() {
        let inst = json!({"pending": [
            {"kind": "plugin", "name": "Gone", "change": "removed"},
            {"kind": "plugin", "name": "New", "change": "changed"},
            {"kind": "property", "name": "motd", "change": "changed", "running": "old"},
            {"kind": "file", "name": "plugins/A/config.yml", "change": "changed"},
        ]});
        let c = Changes::of(Some(&inst));
        assert_eq!((count(&inst), c.count("plugin"), c.count("property"), c.count("file")), (4, 2, 1, 1));
        assert_eq!(c.removed(), "Gone");
        assert_eq!(c.change("plugin", "New"), "changed");
        assert_eq!(c.change("plugin", "motd"), "");
        assert_eq!(c.running("motd"), "old");
        assert_eq!(c.change("folder", "plugins/A"), "changed");
        assert_eq!(c.change("folder", "plugins/AB"), "");
        assert_eq!(c.change("file", "server.properties"), "changed");
        // An agent from before this feature.
        assert!(Changes::of(Some(&json!({"name": "x"}))) == Changes::default());
        assert_eq!(count(&json!({})), 0);
    }
}
