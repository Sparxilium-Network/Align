//! Core jars of the source shown on the settings page.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{
    msg::{Event, Events},
    state::State,
    text::i18n::trf,
    ui::view,
};

pub fn list(st: &mut State, ev: &Events) {
    let Some(h) = st.handle_of(&st.admin) else { return };
    let src = st.admin.clone();
    st.core.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("core_jar_list", json!({})).await;
        let _ = ev.send(Event::CoreJars(src, r));
    });
}

pub fn listed(st: &mut State, r: Result<Value, String>) {
    st.core.busy = false;
    match r {
        Ok(v) => st.core.rows = Some(view::core_rows(&v)),
        Err(e) => {
            st.core.message = trf("core.list_failed", &[("error", &e)]);
            st.core.error = true;
        }
    }
}

pub fn upload(st: &mut State, ev: &Events, path: PathBuf, name: String) {
    let Some(h) = st.handle_of(&st.admin) else { return };
    let src = st.admin.clone();
    st.core.busy = true;
    st.core.message = trf("upload.uploading", &[("file", &path.file_name().unwrap_or_default().to_string_lossy())]);
    st.core.error = false;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = async {
            let up = h.upload(&path).await?;
            let id = up["upload_id"].as_str().unwrap_or_default();
            h.call("core_jar_import", json!({"upload_id": id, "name": name})).await?;
            Ok(trf("core.imported", &[("name", &name)]))
        }
        .await;
        let _ = ev.send(Event::CoreJarDone(src, r));
    });
}

pub fn download(st: &mut State, ev: &Events, project: String, version: String, unstable: bool, name: String) {
    let Some(h) = st.handle_of(&st.admin) else { return };
    let src = st.admin.clone();
    st.core.busy = true;
    st.core.message = trf("core.downloading", &[("project", &project), ("version", &version)]);
    st.core.error = false;
    let ev = ev.clone();
    tokio::spawn(async move {
        let mut args = json!({"project": project, "version": version, "allow_unstable": unstable});
        if !name.trim().is_empty() {
            args["name"] = json!(name.trim());
        }
        let r = h.call_json("core_jar_download", args).await.map(|v| view::core_download_summary(&v));
        let _ = ev.send(Event::CoreJarDone(src, r));
    });
}

pub fn delete(st: &mut State, ev: &Events, name: String) {
    let Some(h) = st.handle_of(&st.admin) else { return };
    let src = st.admin.clone();
    st.core.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call("core_jar_delete", json!({"name": name})).await.map(|_| trf("core.deleted", &[("name", &name)]));
        let _ = ev.send(Event::CoreJarDone(src, r));
    });
}

pub fn done(st: &mut State, tx: &Events, r: Result<String, String>) {
    st.core.busy = false;
    match r {
        Ok(t) => {
            st.core.message = t;
            st.core.error = false;
        }
        Err(e) => {
            st.core.message = e;
            st.core.error = true;
        }
    }
    list(st, tx);
}

pub fn load_versions(st: &mut State, ev: &Events, project: String, unstable: bool) {
    let Some(h) = st.handle_of(&st.admin) else { return };
    let src = st.admin.clone();
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("core_jar_versions", json!({"project": project})).await;
        let _ = ev.send(Event::CoreVersions(src, r, unstable));
    });
}

pub fn versions(st: &mut State, r: Result<Value, String>, unstable: bool) {
    match r {
        Ok(v) => st.core.versions = Some(view::core_versions(&v, unstable)),
        Err(e) => {
            st.core.message = trf("core.versions_failed", &[("error", &e)]);
            st.core.error = true;
        }
    }
}
