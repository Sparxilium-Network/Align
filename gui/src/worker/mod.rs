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
pub mod settings;
pub mod snapshots;
mod sources;

use std::time::Duration;

use serde_json::{Value, json};
use slint::Weak;
use tokio::sync::mpsc;

use crate::{
    AppWindow, LogLine,
    msg::{Cmd, Event, Events, Polled, split_key},
    state::{Conn, Src, State},
    text::i18n::{tr, trf},
    ui::{push::push_ui, view},
};

/// Seconds between two status reads.
const POLL: Duration = Duration::from_secs(3);
/// Time a source has to answer a status read.
const ANSWER: Duration = Duration::from_secs(20);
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
            // Browsing files changes nothing the refresh reads, so it is skipped for that.
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return };
                let quick = matches!(cmd, Cmd::FilesLoad(..) | Cmd::FileOpen(..) | Cmd::FileSave(..) | Cmd::PropsLoad(..) | Cmd::Download(..)) || market::quick(&cmd);
                handle_cmd(&mut st, cmd, &ev_tx);
                if !quick {
                    refresh(&mut st, &ev_tx, false);
                }
            }
            Some(ev) = ev_rx.recv() => {
                let quick = matches!(ev, Event::Files(..) | Event::FileLoaded(..) | Event::FileSaved(..) | Event::Props(..) | Event::Downloaded(..) | Event::Polled(..) | Event::LogPolled(..)) || market::quick_event(&ev);
                handle_event(&mut st, ev, &ev_tx);
                if !quick {
                    refresh(&mut st, &ev_tx, false);
                }
            }
            _ = tick.tick() => refresh(&mut st, &ev_tx, true),
        }
        market::load_projects(&mut st, &ev_tx);
        market::load_fits(&mut st, &ev_tx);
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
        Cmd::Snap(c) => snapshots::command(st, ev, c),
        Cmd::Setup(c) => settings::command(st, ev, c),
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
        Event::Polled(id, attempt, p) => polled(st, tx, id, attempt, p),
        Event::LogPolled(key, log, plugins) => log_polled(st, tx, key, log, plugins),
        Event::ActionDone(key, msg) => instances::action_done(st, key, msg),
        Event::Deleted(key, r) => instances::deleted(st, key, r),
        Event::ConsoleDone(key, id, r) => console::done(st, key, id, r),
        Event::PluginsUploaded(key, r) => plugins::uploaded(st, tx, key, r),
        Event::PluginDone(r) => plugins::done(st, r),
        Event::Jars(key, r) => settings::listed(st, key, r),
        Event::SetupSaved(key, r) => settings::saved(st, key, r),
        Event::Snaps(key, r) => snapshots::listed(st, key, r),
        Event::SnapDone(key, r) => snapshots::done(st, tx, key, r),
        Event::Market(e) => market::event(st, tx, e),
        Event::Files(key, dir, r) => files::loaded(st, key, dir, r),
        Event::FileLoaded(key, path, r) => files::opened(st, key, path, r),
        Event::FileSaved(key, path, r) => files::saved(st, key, path, r),
        Event::Downloaded(r) => files::downloaded(st, r),
        Event::Props(key, r) => props::loaded(st, key, r),
        Event::PropsSaved(key, r) => props::saved(st, tx, key, r),
    }
}

/// Start reading every connected source's list and stats, and the selected instance's log. The
/// answers come back as events, so a source that does not answer holds up nothing else. `sample`
/// adds a chart point.
fn refresh(st: &mut State, ev: &Events, sample: bool) {
    for src in &mut st.srcs {
        poll(src, ev, sample);
    }
    poll_log(st, ev);
}

fn poll(src: &mut Src, ev: &Events, sample: bool) {
    let Some(h) = src.handle.clone() else { return };
    if src.polling {
        // The next tick comes anyway; a change must be seen.
        src.poll_again |= !sample;
        return;
    }
    (src.polling, src.poll_again) = (true, false);
    let (ev, id, attempt) = (ev.clone(), src.id.clone(), src.attempt);
    tokio::spawn(async move {
        let (list, stats) = tokio::join!(
            in_time(h.call_json("instance_list", json!({}))),
            in_time(h.call_json("instance_stats", json!({})))
        );
        let _ = ev.send(Event::Polled(id, attempt, Polled { closed: h.is_closed(), sample, list, stats }));
    });
}

async fn in_time<T>(call: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::time::timeout(ANSWER, call).await.unwrap_or_else(|_| Err(tr("conn.no_answer").into()))
}

fn polled(st: &mut State, ev: &Events, id: String, attempt: u64, p: Polled) {
    // An answer to an earlier connection says nothing about this one.
    let Some((i, mut src)) = st.take_src(&id).filter(|(_, s)| s.attempt == attempt && s.handle.is_some()) else { return };
    src.polling = false;
    match p.list {
        Ok(Value::Array(a)) => src.list = a,
        Ok(_) => {}
        Err(e) if p.closed => {
            let text = trf("conn.lost", &[("error", &e)]);
            st.message = format!("{}: {text}", src.name);
            st.drop_session(&mut src);
            src.conn = Conn::Failed(text);
            st.put_src((i, src));
            return;
        }
        Err(e) => st.message = format!("{}: {}", src.name, trf("conn.list_failed", &[("error", &e)])),
    }
    if let Ok(s) = p.stats {
        src.stats = s;
    }
    if p.sample {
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
    let again = src.poll_again;
    if again {
        poll(&mut src, ev, false);
    }
    st.put_src((i, src));
    // The list may be older than the change that asked for another read (such as a new instance).
    if !again && st.selected.as_ref().is_some_and(|k| split_key(k).0 == id && st.instance(k).is_none()) {
        st.clear_selection();
    }
    if st.console.logs.is_empty() {
        poll_log(st, ev);
    }
}

fn poll_log(st: &mut State, ev: &Events) {
    let Some(key) = st.selected.clone().filter(|k| st.instance(k).is_some()) else { return };
    let Some((h, name)) = st.target(&key) else { return };
    if st.log_poll.as_ref() == Some(&key) {
        st.log_again = true;
        return;
    }
    st.log_poll = Some(key.clone());
    st.log_again = false;
    let ev = ev.clone();
    tokio::spawn(async move {
        // Polled like the log: plugin_list from the GUI is not audited.
        let (log, plugins) = tokio::join!(
            in_time(h.call("logs_tail", json!({"name": name, "lines": LOG_LINES, "colors": true}))),
            in_time(h.call_json("plugin_list", json!({"name": name})))
        );
        let _ = ev.send(Event::LogPolled(key, log, plugins));
    });
}

fn log_polled(st: &mut State, ev: &Events, key: String, log: Result<String, String>, plugins: Result<Value, String>) {
    if st.log_poll.as_ref() == Some(&key) {
        st.log_poll = None;
    }
    if !st.is_selected(&key) {
        return;
    }
    if let Ok(p) = plugins {
        st.plugins.list = p;
    }
    let lines = match log {
        Ok(t) => view::log_lines(&t),
        Err(e) => vec![LogLine { text: e.into(), level: 1 }],
    };
    let changed = lines.len() != st.console.logs.len() || lines.last().map(|l| &l.text) != st.console.logs.last().map(|l| &l.text);
    if changed {
        st.console.logs = lines;
        st.console.serial += 1;
    }
    if std::mem::take(&mut st.log_again) {
        poll_log(st, ev);
    }
}
