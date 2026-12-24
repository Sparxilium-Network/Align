//! Copies the worker's state into the window.

use serde_json::Value;
use slint::{ComponentHandle, Model, SharedString, Weak};

use crate::{
    AppWindow, InstRow, MarketRow, MarketState, PlanRow, ReplaceRow, SettingsState,
    InstanceSettings, SnapState, SourceRow, UploadState,
    market::{api::{Confidence, Project}, plan::Plan},
    model,
    msg::{key_of, split_key},
    pending::Changes,
    state::State,
    text::{highlight, i18n::{self, tr, trf}},
    ui::{cart::Cart, settings_ui, view},
};

/// One part of the window's content, taken from the state; applied on the UI thread, where
/// models must be created.
type Part = Box<dyn FnOnce(&AppWindow) + Send>;

fn strings(v: Vec<String>) -> slint::ModelRc<SharedString> {
    model(v.into_iter().map(SharedString::from).collect())
}

pub fn push_ui(st: &mut State, ui: &Weak<AppWindow>) {
    // In this order: `create` and `selection` set the selected instance the later parts belong to.
    let parts = [list(st), detail(st), create(st), selection(st), props(st), core_jars(st), plugins(st), snapshots(st), setup(st), market(st), files(st), log(st), status(st), settings(st)];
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
    let changes = Changes::of(detail);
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
        changes.show(ui);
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

fn plugins(st: &mut State) -> Part {
    let ask = std::mem::take(&mut st.plugins.ask);
    let question = st.plugins.uploaded.as_ref().filter(|_| ask).map(|(key, jars)| {
        let file = |f: &str, v: &str| if v.is_empty() { f.to_string() } else { format!("{f} ({v})") };
        let rows: Vec<ReplaceRow> = jars
            .iter()
            .filter(|j| !j.old.is_empty())
            .map(|j| ReplaceRow {
                plugin: j.plugin.as_str().into(),
                old: j.old.iter().map(|(f, v)| file(f, v)).collect::<Vec<_>>().join(", ").into(),
                new: file(&j.file, &j.version).into(),
            })
            .collect();
        let fresh: Vec<&str> = jars.iter().filter(|j| j.old.is_empty()).map(|j| j.file.as_str()).collect();
        (split_key(key).1.to_string(), rows, fresh.join(", "))
    });
    let list = crate::worker::market::annotated(st);
    let pictures: Vec<_> = list["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| p["icon"].as_str().and_then(|u| st.market.images.get(u)).cloned())
        .collect();
    let busy = st.plugins.busy;
    Box::new(move |ui| {
        let mut rows = view::plugin_rows(&list);
        for (row, picture) in rows.iter_mut().zip(pictures) {
            row.has_picture = picture.is_some();
            row.picture = picture.map(slint::Image::from_rgba8).unwrap_or_default();
        }
        ui.set_plugins(model(rows));
        ui.set_plugin_busy(busy);
        if let Some((name, rows, fresh)) = question {
            let g = ui.global::<UploadState>();
            g.set_instance(name.into());
            g.set_rows(model(rows));
            g.set_fresh(fresh.into());
            ui.set_dialog("replace".into());
        }
    })
}

/// The snapshot dialog; sent only when something changed, so its scroll position stays.
fn snapshots(st: &mut State) -> Part {
    if !std::mem::take(&mut st.snaps.dirty) {
        return Box::new(|_| {});
    }
    let s = &st.snaps;
    let (list, busy, note, error) = (s.list.clone(), s.busy, s.note.clone(), s.error);
    Box::new(move |ui| {
        let g = ui.global::<SnapState>();
        g.set_rows(model(view::snapshot_rows(&list)));
        g.set_busy(busy);
        g.set_note(note.into());
        g.set_error(error);
        ui.set_snapshot_list(model(list.iter().map(|v| v.to_string().into()).collect()));
    })
}

/// The instance's settings; the fields are filled once and then belong to the user.
fn setup(st: &mut State) -> Part {
    let s = &mut st.setup;
    if !std::mem::take(&mut s.dirty) {
        return Box::new(|_| {});
    }
    let (fill, jvm, done) = (s.fill.take(), s.jvm.take(), std::mem::take(&mut s.done));
    let (busy, note, error, ready) = (s.busy, s.note.clone(), s.error, !s.jars.is_empty());
    let warnings = s.warnings.clone();
    let jars: Vec<String> = s.jars.iter().map(view::jar_choice).collect();
    Box::new(move |ui| {
        let g = ui.global::<InstanceSettings>();
        g.set_busy(busy);
        g.set_note(note.into());
        g.set_error(error);
        g.set_ready(ready);
        g.set_warnings(strings(warnings));
        if let Some(f) = fill {
            let mut javas = vec![tr("create.java_auto").to_string()];
            javas.extend(crate::worker::settings::JAVAS.map(String::from));
            if !javas.contains(&f.java) {
                javas.push(f.java.clone());
            }
            g.set_jars(strings(jars));
            g.set_jar(f.jar as i32);
            g.set_memory(f.memory.into());
            g.set_java(javas.iter().position(|j| *j == f.java).unwrap_or(0) as i32);
            g.set_javas(strings(javas));
            g.set_jvm_args(f.jvm_args.into());
            g.set_autostart(f.autostart);
        }
        if let Some(args) = jvm {
            g.set_jvm_args(args.into());
        }
        if done && ui.get_dialog() == "instance-settings" {
            ui.set_dialog("".into());
        }
    })
}

/// The dialog to find plugins and the plan; sent only when something changed, so the chosen
/// version stays chosen.
fn market(st: &mut State) -> Part {
    let updates = view::plugin_rows(&crate::worker::market::annotated(st)).iter().filter(|p| !p.update.is_empty()).count() as i32;
    let busy = st.market.busy;
    if !std::mem::take(&mut st.market.dirty) {
        return Box::new(move |ui| {
            let g = ui.global::<MarketState>();
            g.set_updates(updates);
            g.set_busy(busy);
        });
    }
    let target = st.selected.as_ref().and_then(|k| st.instance(k)).map(|i| {
        let (name, version) = view::software(i);
        format!("{name} {version}")
    });
    let show_plan = std::mem::take(&mut st.market.show_plan);
    let cart_view = Cart::of(st);
    let m = &st.market;
    let cart = st.selected.as_ref().and_then(|k| m.carts.get(k)).map(Vec::as_slice).unwrap_or_default();
    let in_cart = |p: &Project| cart.iter().find(|c| c.release.provider_id == p.provider_id && c.release.project_id == p.id);
    let rows: Vec<_> = m.rows.iter().map(|p| (p.clone(), p.icon.as_ref().and_then(|u| m.images.get(u)).cloned(), in_cart(p).is_some())).collect();
    let selected = m.open.as_ref().map_or(-1, |(i, _)| *i as i32);
    let releases = m.open.as_ref().map(|(_, r)| r.as_slice()).unwrap_or_default();
    let picked = m.open.as_ref().and_then(|(i, _)| in_cart(m.rows.get(*i)?));
    let cart_version = picked.and_then(|c| releases.iter().position(|r| r.id == c.release.id)).map_or(-1, |i| i as i32);
    let versions: Vec<String> = releases
        .iter()
        .map(|r| {
            let parts = [r.version.clone(), view::fmt_date(r.published_at), crate::worker::market::channel(r.channel).into()];
            parts.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ")
        })
        .collect();
    let notes: Vec<String> = releases
        .iter()
        .map(|r| {
            let mut n = Vec::new();
            let other = m.target.as_ref().filter(|t| !t.fits(&r.game_versions)).map(|t| view::other_version(r, t));
            n.extend(other.as_deref());
            if r.download.is_none() {
                n.push(tr("market.website_only"));
            }
            if r.confidence != Confidence::Verified {
                n.push(tr("market.unverified"));
            }
            n.join(" ")
        })
        .collect();
    let twin = m.twin.clone();
    let (note, error, page, more) = (m.note.clone(), m.error, m.page as i32, m.more);
    let plan = m.plan.as_ref().filter(|_| show_plan).map(|(_, p)| (plan_rows(p), plan_notes(p), p.needs_confirmation()));
    Box::new(move |ui| {
        let g = ui.global::<MarketState>();
        g.set_updates(updates);
        g.set_busy(busy);
        g.set_target(target.unwrap_or_default().into());
        g.set_rows(model(
            rows.into_iter()
                .map(|(p, picture, in_cart)| MarketRow {
                    in_cart,
                    letter: p.title.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
                    title: p.title.into(),
                    author: p.author.into(),
                    // Some sites send line breaks; a row has room for one line.
                    description: p.description.split_whitespace().collect::<Vec<_>>().join(" ").into(),
                    page: p.page.into(),
                    has_picture: picture.is_some(),
                    picture: picture.map(slint::Image::from_rgba8).unwrap_or_default(),
                })
                .collect(),
        ));
        // Another picture arriving must not reset the version picked meanwhile.
        let same = g.get_selected() == selected && g.get_versions().iter().map(String::from).eq(versions.iter().cloned());
        if !same {
            g.set_version_notes(strings(notes));
            g.set_versions(strings(versions));
            g.set_version(0);
        }
        g.set_selected(selected);
        g.set_cart_version(cart_version);
        g.set_twin(twin.into());
        g.set_cart(model(cart_view.rows()));
        g.set_note(note.into());
        g.set_error(error);
        g.set_page(page);
        g.set_more(more);
        if let Some((rows, notes, confirm)) = plan {
            g.set_plan(model(rows));
            g.set_plan_notes(strings(notes));
            g.set_plan_confirm(confirm);
            g.set_plan_confirmed(false);
            ui.set_dialog("plan".into());
        }
    })
}

fn plan_rows(p: &Plan) -> Vec<PlanRow> {
    p.items
        .iter()
        .map(|i| {
            let unverified = i.release.confidence != Confidence::Verified;
            let mut note = Vec::new();
            if i.dependency {
                note.push(tr("market.dependency"));
            }
            let channel = crate::worker::market::channel(i.release.channel);
            if !channel.is_empty() {
                note.push(channel);
            }
            let other = trf("market.made_for", &[("versions", &i.release.versions())]);
            if !i.fits {
                note.push(&other);
            } else if unverified {
                note.push(tr("market.unverified"));
            }
            PlanRow {
                title: i.title.as_str().into(),
                change: match &i.replaces {
                    Some((_, old)) => format!("{old} → {}", i.release.version),
                    None => trf("market.new", &[("version", &i.release.version)]),
                }
                .into(),
                note: note.join(" · ").into(),
                warn: unverified || !i.fits,
            }
        })
        .collect()
}

fn plan_notes(p: &Plan) -> Vec<String> {
    let manual = p.manual.iter().map(|m| {
        let key = if m.unfit { "market.manual_unfit" } else { "market.manual_required" };
        trf(key, &[("plugin", &m.name), ("url", &m.url)])
    });
    let kept = (!p.kept.is_empty()).then(|| trf("market.kept", &[("plugins", &p.kept.join(", "))]));
    let failed = p.failed.iter().map(|(n, e)| trf("market.left_out", &[("file", n), ("error", e)]));
    manual.chain(kept).chain(failed).collect()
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
    let (running, message) = (st.selected.as_ref().is_some_and(|k| st.actions.contains(k)), st.message.clone());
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
