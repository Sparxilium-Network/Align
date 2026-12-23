//! Plugins tab.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{
    msg::{Event, Events, split_key},
    state::State,
    text::i18n::{tr, trf},
    ui::view,
    worker::market::MarketEvent,
};

/// An uploaded jar, waiting on the agent to be deployed.
#[derive(Debug, Clone, PartialEq)]
pub struct Ready {
    pub upload_id: String,
    pub file: String,
    pub plugin: String,
    pub version: String,
    /// Installed jars of the same plugin, which deploying removes: file and version.
    pub old: Vec<(String, String)>,
}

/// Upload the jars and compare them with what is installed. Nothing on the server changes yet;
/// one unusable jar stops the whole upload, naming every such jar.
pub fn upload(st: &mut State, ev: &Events, key: String, paths: Vec<PathBuf>) {
    let Some((h, name)) = st.target(&key) else { return };
    st.plugins.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = async {
            let (mut ups, mut bad) = (Vec::new(), Vec::new());
            for (i, path) in paths.iter().enumerate() {
                let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                let text = trf("upload.uploading_n", &[("file", &file), ("n", &(i + 1)), ("total", &paths.len())]);
                let _ = ev.send(Event::Market(MarketEvent::Progress(text)));
                match h.upload(path).await {
                    Ok(up) if up["plugin"].is_null() => bad.push(trf("plugins.not_a_plugin", &[("file", &file)])),
                    Ok(up) => ups.push(up),
                    Err(e) => bad.push(format!("{file}: {e}")),
                }
            }
            if !bad.is_empty() {
                return Err(bad.join(" "));
            }
            let list = h.call_json("plugin_list", json!({"name": name})).await?;
            compare(&ups, &list)
        }
        .await;
        let _ = ev.send(Event::PluginsUploaded(key, r));
    });
}

fn compare(ups: &[Value], list: &Value) -> Result<Vec<Ready>, String> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let mut out: Vec<Ready> = Vec::new();
    for up in ups {
        let plugin = text(&up["plugin"]["name"]);
        let file = text(&up["filename"]);
        if let Some(o) = out.iter().find(|o| o.plugin.eq_ignore_ascii_case(&plugin)) {
            return Err(trf("upload.twice", &[("plugin", &plugin), ("files", &format!("{}, {file}", o.file))]));
        }
        let old = list["installed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(&plugin)))
            .map(|p| (text(&p["file"]), text(&p["version"])))
            .collect();
        out.push(Ready { upload_id: text(&up["upload_id"]), file, version: text(&up["plugin"]["version"]), plugin, old });
    }
    Ok(out)
}

pub fn uploaded(st: &mut State, ev: &Events, key: String, r: Result<Vec<Ready>, String>) {
    match r {
        Err(e) => done(st, Err(e)),
        Ok(jars) if jars.iter().all(|j| j.old.is_empty()) => deploy(st, ev, key, jars),
        Ok(jars) => {
            st.plugins.busy = false;
            st.message = trf("upload.waiting", &[("name", &split_key(&key).1)]);
            st.plugins.uploaded = Some((key, jars));
            st.plugins.ask = true;
        }
    }
}

/// The user's answer: "all", "new" (only plugins not installed yet) or "cancel".
pub fn decide(st: &mut State, ev: &Events, answer: &str) {
    let Some((key, mut jars)) = st.plugins.uploaded.take() else { return };
    match answer {
        "all" => {}
        "new" => jars.retain(|j| j.old.is_empty()),
        _ => jars.clear(),
    }
    if jars.is_empty() {
        st.message = tr("upload.cancelled").into();
        return;
    }
    deploy(st, ev, key, jars);
}

/// Never restarts. The jars do not depend on each other, so one that fails does not stop the rest.
fn deploy(st: &mut State, ev: &Events, key: String, jars: Vec<Ready>) {
    let Some((h, name)) = st.target(&key) else {
        st.plugins.busy = false;
        return;
    };
    st.plugins.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let (mut done, mut failed) = (Vec::new(), Vec::new());
        for j in jars {
            match h.call_json("plugin_deploy", json!({"name": name, "upload_id": j.upload_id, "restart": false})).await {
                Ok(v) => done.push(v),
                Err(e) => failed.push(format!("{}: {e}", j.file)),
            }
        }
        let text = view::deploy_summary(&name, &done);
        let r = if failed.is_empty() { Ok(text) } else { Err(format!("{} {text}", failed.join("; ")).trim_end().to_string()) };
        let _ = ev.send(Event::PluginDone(r));
    });
}

pub fn op(st: &mut State, ev: &Events, key: String, op: String, plugin: String) {
    let Some((h, name)) = st.target(&key) else { return };
    let tool = match op.as_str() {
        "remove" => "plugin_remove",
        "rollback" => "plugin_rollback",
        _ => return,
    };
    st.plugins.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let args = if op == "rollback" {
            json!({"name": name, "plugin": plugin, "restart": false})
        } else {
            json!({"name": name, "plugin": plugin})
        };
        let r = h.call(tool, args).await.map(|_| {
            if op == "rollback" {
                trf("plugins.rolled_back", &[("plugin", &plugin)])
            } else {
                trf("plugins.removed", &[("plugin", &plugin)])
            }
        });
        let _ = ev.send(Event::PluginDone(r));
    });
}

pub fn done(st: &mut State, r: Result<String, String>) {
    st.plugins.busy = false;
    st.message = match r {
        Ok(t) => t,
        Err(e) => trf("plugins.failed", &[("error", &e)]),
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(plugin: &str, file: &str) -> Value {
        json!({"upload_id": file, "filename": file, "plugin": {"name": plugin, "version": "2"}})
    }

    #[test]
    fn uploads_name_the_jars_they_replace() {
        let list = json!({"installed": [
            {"name": "Vault", "file": "Vault-1.jar", "version": "1"},
            {"name": "vault", "file": "Vault-0.jar.disabled", "version": "0"},
            {"name": "Other", "file": "Other.jar", "version": "1"}]});
        let r = compare(&[up("Vault", "Vault-2.jar"), up("New", "New.jar")], &list).unwrap();
        assert_eq!(r[0].old, [("Vault-1.jar".into(), "1".into()), ("Vault-0.jar.disabled".into(), "0".into())]);
        assert!(r[1].old.is_empty() && r[1].upload_id == "New.jar");
        // Two versions of one plugin picked together: which one is meant is not guessed.
        assert!(compare(&[up("A", "A-1.jar"), up("a", "A-2.jar")], &list).is_err());
    }

    #[test]
    fn replacing_waits_for_the_answer() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut st = State::default();
        let jars = compare(&[up("A", "A-2.jar")], &json!({"installed": [{"name": "A", "file": "A-1.jar"}]}));
        st.plugins.busy = true;
        uploaded(&mut st, &tx, "s/one".into(), jars);
        assert!(st.plugins.ask && !st.plugins.busy);
        // Nothing new among them: "new" leaves nothing to do.
        decide(&mut st, &tx, "new");
        assert!(st.plugins.uploaded.is_none() && !st.plugins.busy);
    }
}
