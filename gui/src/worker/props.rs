//! server.properties tab.

use serde_json::{Map, Value, json};

use crate::{
    msg::{Event, Events},
    state::State,
    text::i18n::trf,
    ui::view,
};

pub fn load(st: &mut State, ev: &Events, key: String) {
    let Some((h, name)) = st.target(&key) else { return };
    st.props.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("properties_get", json!({"name": name})).await;
        let _ = ev.send(Event::Props(key, r));
    });
}

pub fn loaded(st: &mut State, name: String, r: Result<Value, String>) {
    st.props.busy = false;
    let reloading = std::mem::take(&mut st.props.reloading);
    if !st.is_selected(&name) {
        return;
    }
    match r {
        Ok(v) => {
            st.props.loaded = Some((name, v));
            if !reloading {
                st.props.note = String::new();
                st.props.error = false;
            }
        }
        Err(e) => {
            st.props.note = e;
            st.props.error = true;
        }
    }
}

pub fn save(st: &mut State, ev: &Events, key: String, values: Map<String, Value>) {
    let Some((h, name)) = st.target(&key) else { return };
    if values.is_empty() {
        return;
    }
    st.props.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("properties_set", json!({"name": name, "values": values, "restart": false})).await;
        let _ = ev.send(Event::PropsSaved(key, r));
    });
}

pub fn saved(st: &mut State, tx: &Events, name: String, r: Result<Value, String>) {
    st.props.busy = false;
    if !st.is_selected(&name) {
        return;
    }
    match r {
        Ok(v) => {
            st.props.note = view::props_summary(&v);
            st.props.error = false;
            st.props.saved = true;
            // Show the values as the agent stored them.
            if let Some((h, inst)) = st.target(&name) {
                st.props.busy = true;
                st.props.reloading = true;
                let tx = tx.clone();
                tokio::spawn(async move {
                    let r = h.call_json("properties_get", json!({"name": inst})).await;
                    let _ = tx.send(Event::Props(name, r));
                });
            }
        }
        Err(e) => {
            st.props.note = trf("props.not_saved", &[("error", &e)]);
            st.props.error = true;
        }
    }
}
