//! What the window's buttons and fields do: most turn into a [`Cmd`] for the worker.

use std::{cell::RefCell, rc::Rc};

use serde_json::Value;
use slint::{ComponentHandle, Model, SharedString};
use tokio::sync::mpsc;

use crate::{
    AppWindow, FileRow, MarketState, InstanceSettings, SnapPick, SnapState, UploadState,
    config::{self, Settings},
    market::{self, http},
    model,
    msg::{Cmd, CreateReq, split_key},
    text::{highlight, i18n::{tr, trf}},
    ui::view,
    worker::{cart::{CartCmd, Twin}, market::MarketCmd, settings::{Form, SetupCmd}, snapshots::SnapCmd},
};

type Cmds = mpsc::UnboundedSender<Cmd>;

pub fn init(ui: &AppWindow, tx: &Cmds, prefs: &Rc<RefCell<Settings>>) {
    list(ui, tx);
    console(ui, tx, prefs);
    plugins(ui, tx);
    snapshots(ui, tx);
    market(ui, tx);
    files(ui, tx);
    file_tree(ui, prefs);
    editor_colors(ui);
    props(ui, tx);
    create(ui, tx);
    instance_settings(ui, tx);
    palette(ui, tx);
}

/// The instance list and the buttons of the selected instance.
fn list(ui: &AppWindow, tx: &Cmds) {
    let t = tx.clone();
    ui.on_select(move |key| {
        let _ = t.send(Cmd::Select(key.to_string()));
    });
    let t = tx.clone();
    ui.on_toggle_source(move |id| {
        let _ = t.send(Cmd::ToggleSource(id.to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_action(move |a| {
        let name = w.unwrap().get_selected().to_string();
        let _ = t.send(Cmd::Action(name, a.to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_reset_world(move |dims, new_seed, seed| {
        let dims = dims.split(',').filter(|d| !d.is_empty()).map(String::from).collect();
        let seed = new_seed.then(|| seed.trim().to_string());
        let _ = t.send(Cmd::WorldReset(w.unwrap().get_selected().to_string(), dims, seed));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_delete_instance(move || {
        let _ = t.send(Cmd::Delete(w.unwrap().get_selected().to_string()));
    });
}

/// Console tab.
fn console(ui: &AppWindow, tx: &Cmds, prefs: &Rc<RefCell<Settings>>) {
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_send_command(move |c| {
        let ui = w.unwrap();
        let _ = t.send(Cmd::Console(ui.get_selected().to_string(), c.trim().to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_clear_transcript(move || {
        let name = w.unwrap().get_selected().to_string();
        let _ = t.send(Cmd::ClearTranscript(name));
    });
    let (w, p) = (ui.as_weak(), prefs.clone());
    ui.on_prefs_changed(move || {
        let ui = w.unwrap();
        let mut s = p.borrow_mut();
        s.follow_log = ui.get_follow_log();
        save_quietly(&s, &ui);
    });
}

/// Plugins tab.
fn plugins(ui: &AppWindow, tx: &Cmds) {
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_upload_plugin(move || {
        let ui = w.unwrap();
        let key = ui.get_selected().to_string();
        // The capture run picks its jars without a dialog.
        #[cfg(feature = "capture")]
        if let Some(jar) = std::env::var_os("ALIGN_GUI_CAPTURE_PLUGIN") {
            let _ = t.send(Cmd::PluginUpload(key, std::env::split_paths(&jar).collect()));
            return;
        }
        let picked = rfd::FileDialog::new()
            .set_title(trf("plugins.upload_dialog", &[("name", &ui.get_selected_name())]))
            .add_filter("Plugin (.jar)", &["jar"])
            .pick_files();
        if let Some(paths) = picked.filter(|p| !p.is_empty()) {
            let _ = t.send(Cmd::PluginUpload(key, paths));
        }
    });
    let t = tx.clone();
    ui.global::<UploadState>().on_decide(move |answer| {
        let _ = t.send(Cmd::PluginDecide(answer.into()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_plugin_op(move |op, plugin| {
        let name = w.unwrap().get_selected().to_string();
        let _ = t.send(Cmd::PluginOp(name, op.to_string(), plugin.to_string()));
    });
}

/// Plugin snapshots.
fn snapshots(ui: &AppWindow, tx: &Cmds) {
    let g = ui.global::<SnapState>();
    /// The chosen plugins; `None` = all.
    fn chosen(ui: &AppWindow) -> Option<Vec<String>> {
        let g = ui.global::<SnapState>();
        (!g.get_whole()).then(|| g.get_picks().iter().filter(|p| p.picked).map(|p| p.name.into()).collect())
    }
    macro_rules! send {
        ($on:ident, |$ui:ident, $key:ident| $cmd:expr) => {{
            let (t, w) = (tx.clone(), ui.as_weak());
            g.$on(move || {
                let $ui = w.unwrap();
                let $key = $ui.get_selected().to_string();
                let _ = t.send(Cmd::Snap($cmd));
            });
        }};
    }
    send!(on_load, |ui, key| SnapCmd::Load(key));
    send!(on_create, |ui, key| SnapCmd::Create(key, chosen(&ui), ui.global::<SnapState>().get_label().into()));
    send!(on_restore, |ui, key| SnapCmd::Restore(key, ui.global::<SnapState>().get_shown().id.into(), chosen(&ui)));
    send!(on_delete, |ui, key| SnapCmd::Delete(key, ui.global::<SnapState>().get_shown().id.into()));
    let set = |ui: &AppWindow, picks: Vec<SnapPick>| {
        let g = ui.global::<SnapState>();
        g.set_picked(0);
        g.set_picks(model(picks));
    };
    let w = ui.as_weak();
    g.on_pick_installed(move || {
        let ui = w.unwrap();
        let mut picks: Vec<SnapPick> = Vec::new();
        for p in ui.get_plugins().iter() {
            // Two jars of one plugin are one choice.
            if !picks.iter().any(|q| q.name.eq_ignore_ascii_case(&p.name)) {
                picks.push(SnapPick { name: p.name, detail: p.version, picked: false });
            }
        }
        set(&ui, picks);
    });
    let w = ui.as_weak();
    g.on_pick_shown(move || {
        let ui = w.unwrap();
        let id = ui.global::<SnapState>().get_shown().id;
        let snap = ui.get_snapshot_list().iter().filter_map(|s| serde_json::from_str::<Value>(&s).ok()).find(|s| s["id"] == id.as_str());
        set(&ui, snap.map(|s| view::snapshot_picks(&s)).unwrap_or_default());
    });
    let w = ui.as_weak();
    g.on_recount(move || {
        let ui = w.unwrap();
        let g = ui.global::<SnapState>();
        g.set_picked(g.get_picks().iter().filter(|p| p.picked).count() as i32);
    });
}

/// Finding, updating and exporting plugins.
fn market(ui: &AppWindow, tx: &Cmds) {
    let g = ui.global::<MarketState>();
    g.set_sites(model(market::sites().iter().map(|s| s.name().into()).collect()));
    /// A callback that sends the command made from the window and the callback's arguments.
    macro_rules! send {
        ($on:ident, |$ui:ident, $key:ident $(, $a:ident)*| $cmd:expr) => {{
            let (t, w) = (tx.clone(), ui.as_weak());
            g.$on(move |$($a),*| {
                let $ui = w.unwrap();
                let $key = $ui.get_selected().to_string();
                let _ = t.send(Cmd::Market($cmd));
            });
        }};
    }
    send!(on_search, |ui, key, page| {
        let g = ui.global::<MarketState>();
        let site = market::sites()[(g.get_site().max(0) as usize).min(market::sites().len() - 1)].id();
        MarketCmd::Search(key, site.into(), g.get_query().into(), page.max(0) as u32, g.get_tests(), g.get_any_version())
    });
    send!(on_open, |_ui, _key, row| MarketCmd::Open(row.max(0) as usize));
    send!(on_cart_add, |ui, _key, twin| {
        let g = ui.global::<MarketState>();
        let twin = match twin.as_str() {
            "replace" => Twin::Replace,
            "both" => Twin::Both,
            _ => Twin::Ask,
        };
        MarketCmd::Cart(CartCmd::Add(g.get_version().max(0) as usize, twin))
    });
    send!(on_cart_remove, |_ui, _key, i| MarketCmd::Cart(CartCmd::Remove(i.max(0) as usize)));
    send!(on_cart_remove_open, |_ui, _key| MarketCmd::Cart(CartCmd::RemoveOpen));
    send!(on_cart_clear, |_ui, _key| MarketCmd::Cart(CartCmd::Clear));
    send!(on_cart_look, |_ui, _key| MarketCmd::Cart(CartCmd::Look));
    send!(on_cart_optional, |_ui, _key, i, dep, on| MarketCmd::Cart(CartCmd::Optional(i.max(0) as usize, dep.into(), on)));
    send!(on_review, |_ui, _key| MarketCmd::Cart(CartCmd::Review));
    send!(on_apply, |_ui, _key| MarketCmd::Apply);
    send!(on_check_updates, |_ui, key| MarketCmd::CheckUpdates(key));
    send!(on_review_updates, |_ui, key, sha512| MarketCmd::ReviewUpdates(key, sha512.into()));
    send!(on_identify, |_ui, key| MarketCmd::Identify(key));
    send!(on_set_enabled, |_ui, key, plugin, on| MarketCmd::SetEnabled(key, plugin.into(), on));
    send!(on_set_tests, |_ui, key, sha512, on| MarketCmd::SetTests(key, sha512.into(), on));
    send!(on_details, |_ui, _key, sha512| MarketCmd::Details(sha512.into()));
    let w = ui.as_weak();
    g.on_open_page(move |url| {
        // The address comes from the site: only HTTPS pages go to the browser.
        let opened = http::validate_url(&url).map_err(|e| e.to_string()).and_then(|u| open::that_detached(u.as_str()).map_err(|e| e.to_string()));
        if let Err(e) = opened {
            w.unwrap().set_message(e.into());
        }
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    g.on_export(move |kind| {
        let ui = w.unwrap();
        let script = kind == "script";
        let file = format!("{}-plugins.{}", ui.get_selected_name(), if script { "sh" } else { "zip" });
        #[cfg(feature = "capture")]
        let picked = std::env::var_os("ALIGN_GUI_CAPTURE_EXPORT").map(|d| std::path::PathBuf::from(d).join(&file));
        #[cfg(not(feature = "capture"))]
        let picked = rfd::FileDialog::new()
            .set_title(trf("market.export_title", &[("name", &ui.get_selected_name())]))
            .set_file_name(&file)
            .save_file();
        if let Some(dest) = picked {
            let _ = t.send(Cmd::Market(MarketCmd::Export(ui.get_selected().into(), script, dest)));
        }
    });
}

/// Config files tab: listing, opening and saving.
fn files(ui: &AppWindow, tx: &Cmds) {
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_load_files(move || {
        let ui = w.unwrap();
        let _ = t.send(Cmd::FilesLoad(ui.get_selected().to_string(), ui.get_files_dir().trim().trim_matches('/').to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_open_file(move |path| {
        let _ = t.send(Cmd::FileOpen(w.unwrap().get_selected().to_string(), path.to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_save_file(move || {
        let ui = w.unwrap();
        let _ = t.send(Cmd::FileSave(ui.get_selected().to_string(), ui.get_edit_path().to_string(), ui.get_edit_text().to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_download(move |what| {
        let ui = w.unwrap();
        let key = ui.get_selected().to_string();
        let name = ui.get_selected_name().to_string();
        let (path, default) = if what == "file" {
            let p = ui.get_edit_path().to_string();
            let file = p.rsplit('/').next().unwrap_or("file").to_string();
            (p, file)
        } else {
            let dir = ui.get_files_dir().trim().trim_matches('/').to_string();
            let label = if dir.is_empty() { name.clone() } else { format!("{name}-{}", dir.replace('/', "-")) };
            (dir, format!("{label}.zip"))
        };
        #[cfg(feature = "capture")]
        let dest = std::env::var_os("ALIGN_GUI_CAPTURE_DOWNLOAD").map(|d| std::path::PathBuf::from(d).join(&default));
        #[cfg(not(feature = "capture"))]
        let dest = rfd::FileDialog::new().set_title(tr("download.dialog")).set_file_name(&default).save_file();
        if let Some(dest) = dest {
            let _ = t.send(Cmd::Download(key, vec![path], dest));
        }
    });
}

/// The folder tree of the config files tab: rows rebuilt here from the listing and the open
/// folders (saved).
fn file_tree(ui: &AppWindow, prefs: &Rc<RefCell<Settings>>) {
    // The folder of the last listing: the folder box may be edited after it.
    let (w, p, listed) = (ui.as_weak(), prefs.clone(), Rc::new(RefCell::new(String::new())));
    ui.on_rebuild_files(move |fresh| {
        let ui = w.unwrap();
        if fresh {
            *listed.borrow_mut() = ui.get_files_dir().trim().trim_matches('/').to_string();
        }
        let (key, dir) = (ui.get_files_for().to_string(), listed.borrow().clone());
        let entries: Vec<FileRow> = ui.get_file_entries().iter().collect();
        let mut s = p.borrow_mut();
        // A new listing opens the folders of the file being edited.
        let edit = ui.get_edit_path().to_string();
        if fresh && entries.iter().any(|f| f.path == edit) {
            let open = s.file_tree_open.entry(key.clone()).or_default();
            let before = open.len();
            for a in view::ancestors(&edit, &dir) {
                if !open.contains(&a) {
                    open.push(a);
                }
            }
            if open.len() != before {
                save_quietly(&s, &ui);
            }
        }
        let open = s.file_tree_open.get(&key).cloned().unwrap_or_default();
        ui.set_files(model(view::file_tree(&entries, &dir, &open)));
    });
    let (w, p) = (ui.as_weak(), prefs.clone());
    ui.on_toggle_folder(move |path| {
        let ui = w.unwrap();
        let key = ui.get_files_for().to_string();
        if key.is_empty() {
            return;
        }
        {
            let mut s = p.borrow_mut();
            let open = s.file_tree_open.entry(key.clone()).or_default();
            let path = path.to_string();
            if let Some(i) = open.iter().position(|f| *f == path) {
                // Closing a folder also forgets the folders inside it.
                let inner = format!("{path}/");
                open.remove(i);
                open.retain(|f| !f.starts_with(&inner));
            } else {
                open.push(path);
            }
            if open.is_empty() {
                s.file_tree_open.remove(&key);
            }
            save_quietly(&s, &ui);
        }
        ui.invoke_rebuild_files(false);
    });
}

/// Syntax colors of the config file editor: made off the UI thread a moment after the text
/// stops changing; a result for text that has changed since is dropped (see CodeEditor).
fn editor_colors(ui: &AppWindow) {
    let (w, timer) = (ui.as_weak(), Rc::new(slint::Timer::default()));
    ui.on_edit_text_changed(move || {
        let w = w.clone();
        let delay = std::time::Duration::from_millis(if w.unwrap().get_edit_text().len() > 64 * 1024 { 400 } else { 150 });
        timer.start(slint::TimerMode::SingleShot, delay, move || {
            let ui = w.unwrap();
            let text = ui.get_edit_text();
            if ui.get_edit_colored_source() == text {
                return;
            }
            let lang = highlight::lang_for(&ui.get_edit_path());
            let dark = ui.get_dark_colors();
            let Some(lang) = lang.filter(|_| !text.is_empty()) else {
                ui.set_edit_colored_source(SharedString::new());
                return;
            };
            let w = w.clone();
            std::thread::spawn(move || {
                let styled = highlight::markdown(&text, lang, dark).and_then(|md| slint::StyledText::from_markdown(&md).ok());
                let _ = w.upgrade_in_event_loop(move |ui| {
                    if ui.get_edit_text() != text {
                        return;
                    }
                    match styled {
                        Some(st) => {
                            ui.set_edit_colored(st);
                            ui.set_edit_colored_source(text);
                        }
                        None => ui.set_edit_colored_source(SharedString::new()),
                    }
                });
            });
        });
    });
}

/// server.properties tab.
fn props(ui: &AppWindow, tx: &Cmds) {
    // Edited server.properties values, sent on Save; cleared when the form is (re)loaded.
    let prop_edits: Rc<RefCell<serde_json::Map<String, Value>>> = Rc::default();
    let (t, w, e) = (tx.clone(), ui.as_weak(), prop_edits.clone());
    ui.on_load_props(move || {
        e.borrow_mut().clear();
        let ui = w.unwrap();
        ui.set_props_dirty(false);
        let _ = t.send(Cmd::PropsLoad(ui.get_selected().to_string()));
    });
    let (w, e) = (ui.as_weak(), prop_edits.clone());
    ui.on_prop_edited(move |key, kind, value| {
        e.borrow_mut().insert(key.to_string(), view::prop_value(kind, &value));
        w.unwrap().set_props_dirty(true);
    });
    let (t, w, e) = (tx.clone(), ui.as_weak(), prop_edits.clone());
    ui.on_save_props(move || {
        let values = std::mem::take(&mut *e.borrow_mut());
        let _ = t.send(Cmd::PropsSave(w.unwrap().get_selected().to_string(), values));
    });
}

/// The settings of the selected instance.
fn instance_settings(ui: &AppWindow, tx: &Cmds) {
    let g = ui.global::<InstanceSettings>();
    fn form(ui: &AppWindow) -> Form {
        let g = ui.global::<InstanceSettings>();
        let java = match g.get_java() {
            i if i > 0 => g.get_javas().row_data(i as usize).unwrap_or_default().to_string(),
            _ => "auto".into(),
        };
        Form {
            // -1 = none: no such place in the list
            jar: g.get_jar() as usize,
            memory: g.get_memory().into(),
            java,
            jvm_args: g.get_jvm_args().into(),
            autostart: g.get_autostart(),
        }
    }
    macro_rules! send {
        ($on:ident, |$ui:ident, $key:ident| $cmd:expr) => {{
            let (t, w) = (tx.clone(), ui.as_weak());
            g.$on(move || {
                let $ui = w.unwrap();
                let $key = $ui.get_selected().to_string();
                let _ = t.send(Cmd::Setup($cmd));
            });
        }};
    }
    send!(on_load, |_ui, key| SetupCmd::Load(key));
    send!(on_picked, |ui, key| {
        let f = form(&ui);
        SetupCmd::Pick(key, f.jar, f.java)
    });
    send!(on_save, |ui, key| SetupCmd::Save(key, form(&ui)));
    let (t, w) = (tx.clone(), ui.as_weak());
    g.on_preset(move |name| {
        let ui = w.unwrap();
        let _ = t.send(Cmd::Setup(SetupCmd::Preset(ui.get_selected().into(), name.into(), form(&ui))));
    });
}

/// The create dialog.
fn create(ui: &AppWindow, tx: &Cmds) {
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_open_create(move || {
        let ui = w.unwrap();
        ui.set_create_error("".into());
        ui.set_create_core(-1);
        ui.set_create_port("".into());
        // The source of the selected instance, else the first connected one.
        let ids = ui.get_create_source_ids();
        let sel = ui.get_selected();
        let here = split_key(&sel).0.to_string();
        let i = ids.iter().position(|id| id.as_str() == here).unwrap_or(0);
        ui.set_create_source(i as i32);
        if let Some(id) = ids.row_data(i) {
            let _ = t.send(Cmd::CreateFor(id.to_string()));
        }
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_create_source_changed(move |id| {
        let ui = w.unwrap();
        ui.set_create_core(-1);
        let _ = t.send(Cmd::CreateFor(id.to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_create_instance(move |source, name, core, memory, port, autostart, java| {
        let port = match port.trim() {
            "" => None,
            p => match p.parse::<u16>() {
                Ok(p) if p > 0 => Some(p),
                _ => {
                    w.unwrap().set_create_error(tr("create.bad_port").into());
                    return;
                }
            },
        };
        let _ = t.send(Cmd::Create(CreateReq {
            source: source.to_string(),
            name: name.trim().to_string(),
            core_jar: core.to_string(),
            memory: memory.trim().to_string(),
            port,
            autostart,
            java: java.to_string(),
        }));
    });
}

/// The window switched between the dark and light palette.
fn palette(ui: &AppWindow, tx: &Cmds) {
    let t = tx.clone();
    ui.on_palette_changed(move |dark| {
        let _ = t.send(Cmd::Dark(dark));
    });
    let _ = tx.send(Cmd::Dark(ui.get_dark_colors()));
}

/// Save after a preference changed; a failure shows in the status bar instead of a dialog.
fn save_quietly(s: &Settings, ui: &AppWindow) {
    if let Err(e) = config::save(s) {
        ui.set_message(trf("settings.save_failed", &[("error", &format!("{e:#}"))]).into());
    }
}
