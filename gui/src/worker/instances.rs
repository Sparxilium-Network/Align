//! Instances: create, start and stop, world reset, delete.

use serde_json::{Value, json};

use crate::{
    msg::{CreateReq, Event, Events, key_of, split_key},
    state::State,
    text::i18n::trf,
    ui::view,
};

/// The source chosen in the create dialog: read its core jars.
pub fn load_create_cores(st: &mut State, ev: &Events, id: String) {
    st.create.source = id.clone();
    st.create.cores.clear();
    st.create.error.clear();
    let Some(h) = st.handle_of(&id) else { return };
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("core_jar_list", json!({})).await;
        let _ = ev.send(Event::CreateCores(id, r));
    });
}

pub fn create_cores(st: &mut State, id: String, r: Result<Value, String>) {
    if st.create.source == id
        && let Ok(v) = r
    {
        st.create.cores = v.as_array().into_iter().flatten().filter_map(|j| j["name"].as_str().map(String::from)).collect();
    }
}

pub fn create(st: &mut State, ev: &Events, req: CreateReq) {
    let Some(h) = st.handle_of(&req.source) else { return };
    // The dialog stays open on an error: keep its source and core jars.
    st.create.busy = true;
    st.create.error.clear();
    let ev = ev.clone();
    tokio::spawn(async move {
        let mut args = json!({"name": req.name, "core_jar": req.core_jar, "memory": req.memory, "autostart": req.autostart});
        if let Some(port) = req.port {
            args["port"] = json!(port);
        }
        if !req.java.is_empty() {
            args["java"] = json!(req.java);
        }
        let r = h.call_json("instance_create", args).await;
        let _ = ev.send(Event::Created(req.source, req.name, r));
    });
}

pub fn created(st: &mut State, src: String, name: String, r: Result<Value, String>) {
    st.create.busy = false;
    match r {
        Ok(v) => {
            st.message = view::create_summary(&name, &v);
            let key = key_of(&src, &name);
            st.select(key.clone());
            st.create.done = Some(key);
        }
        Err(e) => st.create.error = e,
    }
}

/// Start, stop or restart.
pub fn action(st: &mut State, ev: &Events, key: String, action: String) {
    let Some((h, name)) = st.target(&key) else { return };
    let tool = match action.as_str() {
        "start" => "instance_start",
        "stop" | "force-stop" => "instance_stop",
        "restart" => "instance_restart",
        _ => return,
    };
    st.actions.push(key.clone());
    st.message = trf("action.running", &[("action", &view::action_word(&action)), ("name", &name)]);
    let ev = ev.clone();
    tokio::spawn(async move {
        let mut args = json!({"name": name});
        if action == "force-stop" {
            args["force"] = json!(true);
        }
        let r = h.call(tool, args).await;
        let _ = ev.send(Event::ActionDone(key, view::action_summary(&action, &name, r)));
    });
}

pub fn world_reset(st: &mut State, ev: &Events, key: String, dims: Vec<String>, seed: Option<String>) {
    let Some((h, name)) = st.target(&key) else { return };
    st.actions.push(key.clone());
    st.message = trf("reset.running", &[("name", &name)]);
    let ev = ev.clone();
    tokio::spawn(async move {
        let mut args = json!({"name": name, "confirm": true});
        if !dims.is_empty() {
            args["dimensions"] = json!(dims);
        }
        if let Some(seed) = seed {
            args["seed"] = json!(seed);
        }
        let msg = match h.call("world_reset", args).await {
            Ok(_) if dims.is_empty() => trf("reset.done", &[("name", &name)]),
            Ok(_) => trf("reset.done_partial", &[("dimensions", &dims.join(", ")), ("name", &name)]),
            Err(e) => trf("reset.failed", &[("error", &e)]),
        };
        let _ = ev.send(Event::ActionDone(key, msg));
    });
}

fn ended(st: &mut State, key: &str) {
    if let Some(i) = st.actions.iter().position(|k| k == key) {
        st.actions.remove(i);
    }
}

pub fn action_done(st: &mut State, key: String, msg: String) {
    ended(st, &key);
    st.message = msg;
}

pub fn delete(st: &mut State, ev: &Events, key: String) {
    let Some((h, name)) = st.target(&key) else { return };
    st.actions.push(key.clone());
    st.message = trf("delete.running", &[("name", &name)]);
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call("instance_delete", json!({"name": name, "confirm": true})).await;
        let _ = ev.send(Event::Deleted(key, r));
    });
}

pub fn deleted(st: &mut State, key: String, r: Result<String, String>) {
    ended(st, &key);
    let name = split_key(&key).1.to_string();
    match r {
        Ok(_) => {
            st.message = trf("delete.done", &[("name", &name)]);
            st.market.carts.remove(&key);
            if st.is_selected(&key) {
                st.selected = None;
                st.console.logs.clear();
                st.console.serial += 1;
                st.deselect = true;
            }
        }
        Err(e) => st.message = trf("delete.failed", &[("error", &e)]),
    }
}
