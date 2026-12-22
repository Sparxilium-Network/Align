//! Copies the worker's state into the window.

use serde_json::Value;
use slint::{ComponentHandle, SharedString, Weak};

use crate::{
    AppWindow, InstRow, SettingsState, SourceRow, highlight, i18n,
    i18n::{tr, trf},
    model,
    msg::{key_of, split_key},
    settings_ui,
    state::State,
    view,
};

/// One part of the window's content, taken from the state; applied on the UI thread, where
/// models must be created.
type Part = Box<dyn FnOnce(&AppWindow) + Send>;

fn strings(v: Vec<String>) -> slint::ModelRc<SharedString> {
    model(v.into_iter().map(SharedString::from).collect())
}

pub fn push_ui(st: &mut State, ui: &Weak<AppWindow>) {
    // In this order: `create` and `selection` set the selected instance the later parts belong to.
    let parts = [list(st), detail(st), create(st), selection(st), props(st), core_jars(st), plugins(st), files(st), log(st), status(st), settings(st)];
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = ui.upgrade() else { return };
        for part in parts {
            part(&ui);
        }
    });
}

/// The instance list.
fn list(st: &State) -> Part {
    let connected = st.any_connected();
    let rows = tree_rows(st);
    let shown = st.srcs.iter().filter(|s| s.visible).count();
    let up = st.srcs.iter().filter(|s| s.visible && s.handle.is_some()).count();
    let summary = if shown == 0 { String::new() } else { trf("source.summary", &[("up", &up), ("count", &shown)]) };
    Box::new(move |ui| {
        ui.set_connected(connected);
        ui.set_host_text(summary.into());
        ui.set_instances(model(rows));
    })
}

/// Header, status tab and charts of the selected instance.
fn detail(st: &State) -> Part {
    let sel = st.selected.clone().unwrap_or_default();
    let (sel_src, sel_name) = split_key(&sel);
    let src = st.src(sel_src);
    let source_name = src.map(|s| s.name.clone()).unwrap_or_default();
    let detail = st.instance(&sel);
    let no_stats = Value::Null;
    let stats = view::stats_of(src.map_or(&no_stats, |s| &s.stats), sel_name);
    let charts = detail.map(|d| view::charts(d, src.and_then(|s| s.hist.get(sel_name)), stats)).unwrap_or_default();
    let facts = detail.map(|d| view::facts(d, stats)).unwrap_or_default();
    let text = |key: &str| detail.and_then(|d| d[key].as_str()).unwrap_or("").to_string();
    let (kind, status) = (text("kind"), text("status"));
    let (software, version) = detail.map(|d| { let (n, v) = view::software(d); (n, v.to_string()) }).unwrap_or_default();
    Box::new(move |ui| {
        ui.set_selected_source_name(source_name.into());
        ui.set_d_status(status.clone().into());
        ui.set_d_status_text(i18n::status(&status).into());
        ui.set_d_status_color(view::status_color(&status));
        ui.set_facts(model(facts));
        ui.set_d_kind(kind.into());
        ui.set_d_software(software.into());
        ui.set_d_software_version(version.into());
        ui.set_charts(model(charts));
    })
}

/// The create dialog: connected sources and the chosen one's core jars.
fn create(st: &mut State) -> Part {
    let (ids, names): (Vec<String>, Vec<String>) =
        st.srcs.iter().filter(|s| s.handle.is_some()).map(|s| (s.id.clone(), s.name.clone())).unzip();
    let c = &mut st.create;
    let (cores, busy, error, done) = (c.cores.clone(), c.busy, c.error.clone(), c.done.take());
    Box::new(move |ui| {
        ui.set_core_names(strings(cores));
        ui.set_create_source_ids(strings(ids));
        ui.set_create_source_names(strings(names));
        ui.set_create_busy(busy);
        ui.set_create_error(error.into());
        if let Some(key) = done {
            ui.set_dialog("".into());
            let name = split_key(&key).1.to_string();
            ui.set_selected(key.into());
            ui.set_selected_name(name.into());
        }
    })
}

fn selection(st: &mut State) -> Part {
    let deselect = std::mem::take(&mut st.deselect);
    Box::new(move |ui| {
        if deselect {
            ui.set_selected("".into());
            ui.set_selected_name("".into());
        }
    })
}

fn props(st: &mut State) -> Part {
    let p = &mut st.props;
    let (loaded, saved) = (p.loaded.take(), std::mem::take(&mut p.saved));
    let (busy, note, error) = (p.busy, p.note.clone(), p.error);
    Box::new(move |ui| {
        if let Some((key, v)) = loaded {
            ui.set_props_for(key.into());
            ui.set_props(model(view::prop_rows(&v)));
            ui.set_props_dirty(false);
        }
        if saved {
            ui.set_props_dirty(false);
        }
        ui.set_props_busy(busy);
        ui.set_props_note(note.into());
        ui.set_props_note_error(error);
    })
}

fn core_jars(st: &mut State) -> Part {
    let c = &mut st.core;
    let (rows, versions) = (c.rows.take(), c.versions.take());
    let (message, error, busy) = (c.message.clone(), c.error, c.busy);
    Box::new(move |ui| {
        let sw = ui.global::<SettingsState>();
        if let Some(rows) = rows {
            sw.set_core_jars(model(rows));
        }
        sw.set_core_message(message.into());
        sw.set_core_message_error(error);
        sw.set_core_busy(busy);
        if let Some((versions, hints)) = versions {
            sw.set_dl_versions(strings(versions));
            sw.set_dl_hints(strings(hints));
            sw.set_dl_version(0);
        }
    })
}

fn plugins(st: &State) -> Part {
    let (rows, busy) = (view::plugin_rows(&st.plugins.list), st.plugins.busy);
    Box::new(move |ui| {
        ui.set_plugins(model(rows));
        ui.set_plugin_busy(busy);
    })
}

fn files(st: &mut State) -> Part {
    let f = &mut st.files;
    let (list, open, saved) = (f.list.take(), f.open.take(), std::mem::take(&mut f.saved));
    let (busy, note, error) = (f.busy, f.note.clone(), f.note_error);
    Box::new(move |ui| {
        if let Some((key, dir, rows, note)) = list {
            ui.set_files_for(key.into());
            ui.set_files_dir(dir.into());
            ui.set_file_entries(model(rows));
            ui.invoke_rebuild_files(true);
            ui.set_files_list_note(note.into());
        }
        if let Some((path, text)) = open {
            ui.set_edit_path(path.into());
            ui.set_edit_text(text.into());
            ui.set_edit_dirty(false);
            color_now(ui);
        }
        if saved {
            ui.set_edit_dirty(false);
        }
        ui.set_files_busy(busy);
        ui.set_files_note(note.into());
        ui.set_files_note_error(error);
    })
}

/// The console text, merged again only when something changed: the window lays it out again.
fn log(st: &mut State) -> Part {
    let sel = st.selected.as_deref().unwrap_or_default();
    let c = &mut st.console;
    let merged = (c.shown != c.serial).then(|| {
        let blocks = c.transcripts.get(sel).map(Vec::as_slice).unwrap_or_default();
        view::log_markdown(&view::merge_log(&c.logs, blocks), c.dark)
    });
    c.shown = c.serial;
    let serial = c.serial;
    Box::new(move |ui| {
        if let Some(md) = merged {
            // Escaped, so it always parses; plain text is only a fallback.
            ui.set_log_text(slint::StyledText::from_markdown(&md).unwrap_or_else(|_| slint::StyledText::from_plain_text(&md)));
        }
        if ui.get_log_serial() != serial {
            ui.set_log_serial(serial);
        }
    })
}

/// The status line.
fn status(st: &State) -> Part {
    let (running, message) = (st.action_running, st.message.clone());
    Box::new(move |ui| {
        ui.set_action_running(running);
        ui.set_message(message.into());
    })
}

/// The sources on the settings page, and questions about them.
fn settings(st: &mut State) -> Part {
    let sources = source_rows(st);
    let (state, text) =
        st.src(&st.admin).map(|s| (s.conn.state(), s.conn.text())).unwrap_or((0, tr("conn.not_connected").into()));
    let p = std::mem::take(&mut st.prompts);
    Box::new(move |ui| {
        let sw = ui.global::<SettingsState>();
        sw.set_sources(model(sources));
        sw.set_conn_state(state);
        sw.set_conn_text(text.into());
        settings_ui::after_push(ui, p.trust, p.open_settings, p.passphrase);
    })
}

/// The instance list: a header row per shown source, its instances below unless folded.
fn tree_rows(st: &State) -> Vec<InstRow> {
    let mut rows = Vec::new();
    for src in st.srcs.iter().filter(|s| s.visible) {
        let folded = st.collapsed.contains(&src.id);
        let note = if src.handle.is_some() {
            let host = view::host_text(&src.stats);
            if host.is_empty() { trf("source.instances", &[("count", &src.list.len())]) } else { host }
        } else {
            src.conn.text()
        };
        rows.push(InstRow {
            key: src.id.clone().into(),
            name: src.name.clone().into(),
            source: src.name.clone().into(),
            header: true,
            folded,
            status: note.into(),
            status_color: view::conn_color(src.conn.state()),
            ..Default::default()
        });
        if folded {
            continue;
        }
        if src.handle.is_some() && src.list.is_empty() {
            rows.push(InstRow { empty: true, status: tr("list.empty").into(), ..Default::default() });
        }
        for mut r in view::rows(&src.list, &src.stats) {
            r.key = key_of(&src.id, &r.name).into();
            r.source = src.name.clone().into();
            rows.push(r);
        }
    }
    rows
}

/// The sources as the settings page lists them.
fn source_rows(st: &State) -> Vec<SourceRow> {
    st.srcs
        .iter()
        .map(|s| SourceRow {
            id: s.id.clone().into(),
            name: s.name.clone().into(),
            address: s.address.clone().into(),
            visible: s.visible,
            state: s.conn.state(),
            color: view::conn_color(s.conn.state()),
        })
        .collect()
}

/// Syntax colors for a file just opened, made right away when it is small (a few ms) so it
/// does not show without them first; larger ones get them from the editor's timer.
fn color_now(ui: &AppWindow) {
    let text = ui.get_edit_text();
    let lang = highlight::lang_for(&ui.get_edit_path());
    let styled = match lang {
        Some(lang) if !text.is_empty() && text.len() <= 64 * 1024 => highlight::markdown(&text, lang, ui.get_dark_colors())
            .and_then(|md| slint::StyledText::from_markdown(&md).ok()),
        _ => None,
    };
    match styled {
        Some(st) => {
            ui.set_edit_colored(st);
            ui.set_edit_colored_source(text);
        }
        None => ui.set_edit_colored_source(SharedString::new()),
    }
}
