//! Config files tab, and downloads.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{
    msg::{Event, Events},
    state::State,
    text::i18n::{tr, trf},
    ui::view,
};

pub fn load(st: &mut State, ev: &Events, key: String, dir: String) {
    let Some((h, name)) = st.target(&key) else { return };
    st.files.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("file_list", json!({"name": name, "path": dir, "depth": 5, "editable": true})).await;
        let _ = ev.send(Event::Files(key, dir, r));
    });
}

pub fn loaded(st: &mut State, name: String, dir: String, r: Result<Value, String>) {
    st.files.busy = false;
    if !st.is_selected(&name) {
        return;
    }
    match r {
        Ok(v) => {
            let (rows, cut) = view::file_rows(&v);
            let note = if let Some(folders) = cut {
                match folders.len() {
                    0 => tr("files.too_many").to_string(),
                    n => {
                        let more = if n > 3 { ", …" } else { "" };
                        let names = folders[..n.min(3)].join(", ") + more;
                        trf("files.cut", &[("folders", &names)])
                    }
                }
            } else if rows.is_empty() {
                tr("files.none").to_string()
            } else {
                String::new()
            };
            st.files.list = Some((name, dir, rows, note));
        }
        Err(e) => st.files.list = Some((name, dir, Vec::new(), e)),
    }
}

pub fn open(st: &mut State, ev: &Events, key: String, path: String) {
    let Some((h, name)) = st.target(&key) else { return };
    st.files.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call("file_read", json!({"name": name, "path": path})).await;
        let _ = ev.send(Event::FileLoaded(key, path, r));
    });
}

pub fn opened(st: &mut State, name: String, path: String, r: Result<String, String>) {
    st.files.busy = false;
    if !st.is_selected(&name) {
        return;
    }
    match r {
        Ok(text) => {
            st.files.open = Some((path, view::strip_read_note(text)));
            set_note(st, String::new(), false);
        }
        Err(e) => set_note(st, trf("files.open_failed", &[("file", &path), ("error", &e)]), true),
    }
}

pub fn save(st: &mut State, ev: &Events, key: String, path: String, content: String) {
    let Some((h, name)) = st.target(&key) else { return };
    st.files.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call("file_write", json!({"name": name, "path": path, "content": content})).await;
        let _ = ev.send(Event::FileSaved(key, path, r));
    });
}

pub fn saved(st: &mut State, name: String, path: String, r: Result<String, String>) {
    st.files.busy = false;
    if !st.is_selected(&name) {
        return;
    }
    match r {
        Ok(_) => {
            st.files.saved = true;
            set_note(st, trf("files.saved", &[("file", &path)]), false);
        }
        Err(e) => set_note(st, trf("props.not_saved", &[("error", &e)]), true),
    }
}

fn set_note(st: &mut State, text: String, error: bool) {
    st.files.note = text;
    st.files.note_error = error;
}

pub fn download(st: &mut State, ev: &Events, key: String, paths: Vec<String>, dest: PathBuf) {
    let Some((h, name)) = st.target(&key) else { return };
    st.message = trf("download.preparing", &[("name", &name)]);
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = async {
            let v = h.call_json("file_download", json!({"name": name, "paths": paths})).await?;
            let id = v["download_id"].as_str().unwrap_or_default();
            let size = h.download(id, &dest).await?;
            Ok(trf("download.done", &[("size", &view::fmt_size(size)), ("path", &dest.display())]))
        }
        .await;
        let _ = ev.send(Event::Downloaded(r));
    });
}

pub fn downloaded(st: &mut State, r: Result<String, String>) {
    st.message = match r {
        Ok(t) => t,
        Err(e) => trf("download.failed", &[("error", &e)]),
    };
}
