//! The worker: owns the state, runs commands from the window against the agents, and polls them.
//! Each submodule holds the commands of one tab or dialog and what happens with their results.

mod console;
mod core_jars;
mod files;
mod instances;
pub mod cart;
pub mod market;
pub mod plugins;
mod props;
mod sources;

use std::time::Duration;

use serde_json::{Value, json};
use slint::Weak;
use tokio::sync::mpsc;

use crate::{
    AppWindow, LogLine,
    msg::{Cmd, Event, Events},
    state::{Conn, State},
    text::i18n::trf,
    ui::{push::push_ui, view},
};

/// Seconds between two status reads.
const POLL: Duration = Duration::from_secs(3);
const LOG_LINES: usize = 300;

pub async fn run(mut rx: mpsc::UnboundedReceiver<Cmd>, ui: Weak<AppWindow>) {
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
    let mut st = State::default();
    let (links, notice) = crate::market::links::Links::load();
    st.market.links = links;
    if let Some(n) = notice {
        st.message = n;
    }
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            // Browsing files changes nothing the refresh reads, and the refresh waits for every
            // source's list and stats and the selected log: while it runs the next click or reply
            // waits too, so it is skipped for those.
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return };
                let quick = matches!(cmd, Cmd::FilesLoad(..) | Cmd::FileOpen(..) | Cmd::FileSave(..) | Cmd::PropsLoad(..) | Cmd::Download(..)) || market::quick(&cmd);
                handle_cmd(&mut st, cmd, &ev_tx);
                if !quick {
                    refresh(&mut st, false).await;
                }
            }
            Some(ev) = ev_rx.recv() => {
                let quick = matches!(ev, Event::Files(..) | Event::FileLoaded(..) | Event::FileSaved(..) | Event::Props(..) | Event::Downloaded(..)) || market::quick_event(&ev);
                handle_event(&mut st, ev, &ev_tx);
                if !quick {
                    refresh(&mut st, false).await;
                }
            }
            _ = tick.tick() => refresh(&mut st, true).await,
        }
        market::load_projects(&mut st, &ev_tx);
        push_ui(&mut st, &ui);
    }
}

fn handle_cmd(st: &mut State, cmd: Cmd, ev: &Events) {
    match cmd {
        Cmd::Sources(list) => sources::configure(st, list),
        Cmd::Connect(req) => sources::connect(st, ev, req),
        Cmd::ConnectInvalid(id, text) => sources::connect_invalid(st, id, text),
        Cmd::Disconnect(id) => sources::disconnect(st, id),
        Cmd::ToggleSource(id) => sources::toggle(st, id),
        Cmd::Admin(id) => sources::show_in_settings(st, id),
        Cmd::Select(key) => st.select(key),
        Cmd::CoreJars => core_jars::list(st, ev),
        Cmd::CoreJarUpload(path, name) => core_jars::upload(st, ev, path, name),
        Cmd::CoreJarDelete(name) => core_jars::delete(st, ev, name),
        Cmd::CoreVersions(project, unstable) => core_jars::load_versions(st, ev, project, unstable),
        Cmd::CoreDownload(project, version, unstable, name) => core_jars::download(st, ev, project, version, unstable, name),
        Cmd::CreateFor(id) => instances::load_create_cores(st, ev, id),
        Cmd::Create(req) => instances::create(st, ev, req),
        Cmd::Action(key, action) => instances::action(st, ev, key, action),
        Cmd::WorldReset(key, dims, seed) => instances::world_reset(st, ev, key, dims, seed),
        Cmd::Delete(key) => instances::delete(st, ev, key),
        Cmd::Console(key, command) => console::send(st, ev, key, command),
        Cmd::ClearTranscript(key) => console::clear(st, key),
        Cmd::Dark(dark) => console::set_dark(st, dark),
        Cmd::PluginUpload(key, paths) => plugins::upload(st, ev, key, paths),
        Cmd::PluginDecide(answer) => plugins::decide(st, ev, &answer),
        Cmd::Market(c) => market::command(st, ev, c),
        Cmd::PluginOp(key, op, plugin) => plugins::op(st, ev, key, op, plugin),
        Cmd::FilesLoad(key, dir) => files::load(st, ev, key, dir),
        Cmd::FileOpen(key, path) => files::open(st, ev, key, path),
        Cmd::FileSave(key, path, content) => files::save(st, ev, key, path, content),
        Cmd::Download(key, paths, dest) => files::download(st, ev, key, paths, dest),
        Cmd::PropsLoad(key) => props::load(st, ev, key),
        Cmd::PropsSave(key, values) => props::save(st, ev, key, values),
        Cmd::Notice(n) => st.message = n,
        // The loop pushes everything after each command.
        Cmd::Repaint => {}
    }
}

fn handle_event(st: &mut State, ev: Event, tx: &Events) {
    match ev {
        Event::Connected(id, attempt, host, r) => sources::connected(st, tx, id, attempt, host, r),
        // The settings page shows another source by now.
        Event::CoreJars(src, _) | Event::CoreJarDone(src, _) | Event::CoreVersions(src, ..) if src != st.admin => {}
        Event::CoreJars(_, r) => core_jars::listed(st, r),
        Event::CoreJarDone(_, r) => core_jars::done(st, tx, r),
        Event::CoreVersions(_, r, unstable) => core_jars::versions(st, r, unstable),
        Event::CreateCores(id, r) => instances::create_cores(st, id, r),
        Event::Created(src, name, r) => instances::created(st, src, name, r),
        Event::ActionDone(msg) => instances::action_done(st, msg),
        Event::Deleted(key, r) => instances::deleted(st, key, r),
        Event::ConsoleDone(key, id, r) => console::done(st, key, id, r),
        Event::PluginsUploaded(key, r) => plugins::uploaded(st, tx, key, r),
        Event::PluginDone(r) => plugins::done(st, r),
        Event::Market(e) => market::event(st, tx, e),
        Event::Files(key, dir, r) => files::loaded(st, key, dir, r),
        Event::FileLoaded(key, path, r) => files::opened(st, key, path, r),
        Event::FileSaved(key, path, r) => files::saved(st, key, path, r),
        Event::Downloaded(r) => files::downloaded(st, r),
        Event::Props(key, r) => props::loaded(st, key, r),
        Event::PropsSaved(key, r) => props::saved(st, tx, key, r),
    }
}

/// Read every connected source's list and stats, then the selected instance's log.
/// `sample` adds a chart point.
async fn refresh(st: &mut State, sample: bool) {
    let mut reads = tokio::task::JoinSet::new();
    for src in &st.srcs {
        if let Some(h) = src.handle.clone() {
            let id = src.id.clone();
            reads.spawn(async move {
                let (list, stats) = tokio::join!(h.call_json("instance_list", json!({})), h.call_json("instance_stats", json!({})));
                (id, h.is_closed(), list, stats)
            });
        }
    }
    while let Some(Ok((id, closed, list, stats))) = reads.join_next().await {
        let Some((i, mut src)) = st.take_src(&id) else { continue };
        if src.handle.is_none() {
            st.put_src((i, src));
            continue;
        }
        match list {
            Ok(Value::Array(a)) => src.list = a,
            Ok(_) => {}
            Err(e) if closed => {
                let text = trf("conn.lost", &[("error", &e)]);
                st.message = format!("{}: {text}", src.name);
                st.drop_session(&mut src);
                src.conn = Conn::Failed(text);
                st.put_src((i, src));
                continue;
            }
            Err(e) => st.message = format!("{}: {}", src.name, trf("conn.list_failed", &[("error", &e)])),
        }
        if let Ok(s) = stats {
            src.stats = s;
        }
        if sample {
            for inst in &src.list {
                let name = inst["name"].as_str().unwrap_or("").to_string();
                let s = view::stats_of(&src.stats, &name);
                let hist = src.hist.entry(name).or_default();
                hist.push(
                    s.and_then(|s| s["cpu_percent"].as_f64()).unwrap_or(0.0),
                    s.and_then(|s| s["rss_mb"].as_f64()).unwrap_or(0.0),
                    inst["online_players"].as_f64().unwrap_or(0.0),
                );
            }
            let names: Vec<String> = src.list.iter().filter_map(|i| i["name"].as_str().map(String::from)).collect();
            src.hist.retain(|k, _| names.contains(k));
        }
        st.put_src((i, src));
    }
    let Some(key) = st.selected.clone() else { return };
    if st.instance(&key).is_none() {
        // Gone, or its source disconnected.
        st.clear_selection();
        return;
    }
    let Some((h, name)) = st.target(&key) else { return };
    // Polled like the log: plugin_list from the GUI is not audited.
    let (r, plugins) = tokio::join!(
        h.call("logs_tail", json!({"name": name, "lines": LOG_LINES, "colors": true})),
        h.call_json("plugin_list", json!({"name": name}))
    );
    if !st.is_selected(&key) {
        return;
    }
    if let Ok(p) = plugins {
        st.plugins.list = p;
    }
    let lines = match r {
        Ok(t) => view::log_lines(&t),
        Err(e) => vec![LogLine { text: e.into(), level: 1 }],
    };
    let changed = lines.len() != st.console.logs.len() || lines.last().map(|l| &l.text) != st.console.logs.last().map(|l| &l.text);
    if changed {
        st.console.logs = lines;
        st.console.serial += 1;
    }
}
