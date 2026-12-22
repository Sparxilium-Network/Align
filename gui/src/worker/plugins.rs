//! Plugins tab.

use std::path::PathBuf;

use serde_json::json;

use crate::{
    i18n::trf,
    msg::{Event, Events},
    state::State,
    view,
};

/// Upload a jar and deploy it to the instance (never restarts).
pub fn upload(st: &mut State, ev: &Events, key: String, path: PathBuf) {
    let Some((h, name)) = st.target(&key) else { return };
    st.plugins.busy = true;
    let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    st.message = trf("upload.uploading", &[("file", &file)]);
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = async {
            let up = h.upload(&path).await?;
            if up["plugin"].is_null() {
                return Err(trf("plugins.not_a_plugin", &[("file", &file)]));
            }
            let id = up["upload_id"].as_str().unwrap_or_default();
            let v = h
                .call_json("plugin_deploy", json!({"name": name, "upload_id": id, "restart": false}))
                .await?;
            Ok(view::deploy_summary(&name, &v))
        }
        .await;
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
