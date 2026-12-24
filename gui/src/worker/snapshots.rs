//! Plugin snapshots: listing, taking, restoring and deleting them. The agent does the work.

use serde_json::{Value, json};

use crate::{
    msg::{Event, Events, split_key},
    state::State,
    text::i18n::{tr, trf},
};

/// Each names the instance by its key. Plugins: `None` = all.
pub enum SnapCmd {
    Load(String),
    /// plugins, note
    Create(String, Option<Vec<String>>, String),
    /// snapshot id, plugins
    Restore(String, String, Option<Vec<String>>),
    /// snapshot id
    Delete(String, String),
}

pub fn command(st: &mut State, ev: &Events, cmd: SnapCmd) {
    let (key, tool, args) = match cmd {
        SnapCmd::Load(key) => {
            // Never the list of another instance.
            st.snaps = crate::state::Snaps { key: key.clone(), dirty: true, ..Default::default() };
            return load(st, ev, key);
        }
        SnapCmd::Create(key, plugins, label) => (key, "plugin_snapshot_create", json!({"plugins": plugins, "label": label})),
        SnapCmd::Restore(key, id, plugins) => (key, "plugin_snapshot_restore", json!({"id": id, "plugins": plugins, "confirm": true})),
        SnapCmd::Delete(key, id) => (key, "plugin_snapshot_delete", json!({"id": id, "confirm": true})),
    };
    let Some((h, name)) = st.target(&key) else { return };
    let mut args = args;
    args["name"] = json!(name);
    (st.snaps.busy, st.snaps.error, st.snaps.dirty) = (true, false, true);
    st.snaps.note = tr(match tool {
        "plugin_snapshot_create" => "snap.creating",
        "plugin_snapshot_restore" => "snap.restoring",
        _ => "snap.deleting",
    })
    .into();
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call(tool, args).await.map(|t| summary(tool, &serde_json::from_str(&t).unwrap_or(Value::Null)));
        let _ = ev.send(Event::SnapDone(key, r));
    });
}

fn load(st: &mut State, ev: &Events, key: String) {
    let Some((h, name)) = st.target(&key) else { return };
    st.snaps.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("plugin_snapshot_list", json!({"name": name})).await;
        let _ = ev.send(Event::Snaps(key, r));
    });
}

/// What happened, from the agent's reply.
fn summary(tool: &str, v: &Value) -> String {
    let count = |v: &Value| v.as_array().map_or(0, Vec::len);
    match tool {
        "plugin_snapshot_create" => trf("snap.created", &[("plugins", &count(&v["plugins"])), ("configs", &configs(v))]),
        "plugin_snapshot_restore" => {
            trf("snap.restored", &[("plugins", &count(&v["plugins"])), ("configs", &v["configs"].as_u64().unwrap_or(0))])
        }
        _ => tr("snap.deleted").into(),
    }
}

/// Config files in a snapshot.
pub fn configs(snap: &Value) -> u64 {
    snap["plugins"].as_array().into_iter().flatten().filter_map(|p| p["configs"].as_u64()).sum::<u64>()
        + snap["other_configs"].as_u64().unwrap_or(0)
}

pub fn listed(st: &mut State, key: String, r: Result<Value, String>) {
    if st.snaps.key != key {
        return;
    }
    (st.snaps.busy, st.snaps.dirty) = (false, true);
    match r {
        Ok(v) => st.snaps.list = v.as_array().cloned().unwrap_or_default(),
        Err(e) => {
            st.snaps.error = true;
            st.snaps.note = if e.contains("tool not found") { tr("market.old_agent").into() } else { e };
        }
    }
}

pub fn done(st: &mut State, ev: &Events, key: String, r: Result<String, String>) {
    let error = r.is_err();
    let note = r.unwrap_or_else(|e| trf("snap.failed", &[("error", &e)]));
    st.message = format!("{}: {note}", split_key(&key).1);
    if st.snaps.key != key {
        return;
    }
    (st.snaps.note, st.snaps.error, st.snaps.dirty) = (note, error, true);
    load(st, ev, key);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_for_another_instance_are_dropped() {
        let mut st = State::default();
        st.snaps.key = "s/one".into();
        listed(&mut st, "s/two".into(), Ok(json!([{"id": "1"}])));
        assert!(st.snaps.list.is_empty());
        listed(&mut st, "s/one".into(), Ok(json!([{"id": "1", "plugins": [{"configs": 2}, {"configs": 3}], "other_configs": 1}])));
        assert_eq!(configs(&st.snaps.list[0]), 6);
        listed(&mut st, "s/one".into(), Err("tool not found".into()));
        assert!(st.snaps.error && !st.snaps.busy);
    }
}
