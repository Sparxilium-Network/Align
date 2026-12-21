//! Align desktop GUI: live status of every instance, resource charts, log and console.
//! Logs in to each Align agent over SSH (the `align-rpc` subsystem) with an admin key.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "capture")]
mod capture;
mod ansi;
mod config;
mod highlight;
mod i18n;
mod settings_ui;
mod ssh;
mod view;
mod window;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};
use tokio::sync::mpsc;

use config::Settings;
use i18n::{tr, trf};
use ssh::{Client, ConnectError, Handle};

slint::include_modules!();

/// Seconds between two status reads; charts keep `HISTORY` points (6 minutes).
const POLL: Duration = Duration::from_secs(3);
const HISTORY: usize = 120;
const LOG_LINES: usize = 300;
/// Command result lines kept per instance.
const TRANSCRIPT_MAX: usize = 500;

pub struct ConnectReq {
    pub source: String,
    pub host: String,
    pub port: u16,
    pub key_path: PathBuf,
    pub passphrase: String,
    pub known: Option<String>,
}

pub struct CreateReq {
    pub source: String,
    pub name: String,
    pub core_jar: String,
    pub memory: String,
    /// Game port written into the new server's config; `None` = the server's default.
    pub port: Option<u16>,
    pub autostart: bool,
    /// "" = auto
    pub java: String,
}

/// What the worker needs to know about a configured source.
pub struct SourceInfo {
    pub id: String,
    pub name: String,
    pub address: String,
    pub visible: bool,
}

/// Instance commands name the instance by its key, `<source id>/<instance>`.
pub enum Cmd {
    /// The configured sources, in list order (sent after every change).
    Sources(Vec<SourceInfo>),
    Connect(ConnectReq),
    /// Source, why the connection could not even be tried (missing address, bad port).
    ConnectInvalid(String, String),
    Disconnect(String),
    /// Fold or unfold a source in the instance list.
    ToggleSource(String),
    /// The source shown on the settings page (its connection and core jars).
    Admin(String),
    /// The source chosen in the create dialog: read its core jars.
    CreateFor(String),
    Select(String),
    Action(String, String),
    /// Instance, command (written to the server's console input).
    Console(String, String),
    ClearTranscript(String),
    Notice(String),
    /// Push everything again (language changed).
    Repaint,
    /// The window switched between the dark and light palette (console colors depend on it).
    Dark(bool),
    /// Upload a jar and deploy it to the instance (never restarts).
    PluginUpload(String, PathBuf),
    /// instance, "remove" | "rollback", plugin
    PluginOp(String, String, String),
    /// instance, folder
    FilesLoad(String, String),
    /// instance, path
    FileOpen(String, String),
    /// instance, path, content
    FileSave(String, String, String),
    CoreJars,
    /// jar file, name
    CoreJarUpload(PathBuf, String),
    CoreJarDelete(String),
    /// project ("paper" | "folia" | "velocity"), include unstable builds
    CoreVersions(String, bool),
    /// project, version, allow unstable, name ("" = default)
    CoreDownload(String, String, bool, String),
    Create(CreateReq),
    /// instance, dimensions (empty = whole world), new seed
    WorldReset(String, Vec<String>, Option<String>),
    Delete(String),
    PropsLoad(String),
    PropsSave(String, serde_json::Map<String, Value>),
    /// instance, paths, destination file
    Download(String, Vec<String>, PathBuf),
}

/// Instance events carry the instance key; source events the source id.
enum Event {
    /// source, attempt, host, result
    Connected(String, u64, String, Box<Result<Client, ConnectError>>),
    ActionDone(String),
    /// Instance, command id, result.
    ConsoleDone(String, u64, Result<String, String>),
    PluginDone(Result<String, String>),
    /// instance, folder, file_list reply
    Files(String, String, Result<Value, String>),
    /// instance, path, content
    FileLoaded(String, String, Result<String, String>),
    FileSaved(String, String, Result<String, String>),
    CoreJars(String, Result<Value, String>),
    CoreJarDone(String, Result<String, String>),
    /// source, versions reply, include unstable builds
    CoreVersions(String, Result<Value, String>, bool),
    /// core jar names for the create dialog
    CreateCores(String, Result<Value, String>),
    /// source, instance name, reply
    Created(String, String, Result<Value, String>),
    /// instance, reply
    Deleted(String, Result<String, String>),
    Props(String, Result<Value, String>),
    PropsSaved(String, Result<Value, String>),
    Downloaded(Result<String, String>),
}

/// `<source id>/<instance>` → (source id, instance). Instance names never contain '/'.
fn split_key(key: &str) -> (&str, &str) {
    key.split_once('/').unwrap_or(("", key))
}

fn key_of(source: &str, name: &str) -> String {
    format!("{source}/{name}")
}

#[derive(Default)]
pub struct Hist {
    pub cpu: VecDeque<f64>,
    pub rss: VecDeque<f64>,
    pub players: VecDeque<f64>,
}

fn push(q: &mut VecDeque<f64>, v: f64) {
    if q.len() >= HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

#[derive(Default, Clone)]
enum Conn {
    #[default]
    Idle,
    Connecting(String),
    Connected {
        host: String,
        identity: String,
    },
    Failed(String),
}

impl Conn {
    pub fn state(&self) -> i32 {
        match self {
            Conn::Idle => 0,
            Conn::Connecting(_) => 1,
            Conn::Connected { .. } => 2,
            Conn::Failed(_) => 3,
        }
    }

    fn text(&self) -> String {
        match self {
            Conn::Idle => tr("conn.not_connected").into(),
            Conn::Connecting(h) => trf("conn.connecting", &[("host", h)]),
            Conn::Connected { host, identity } => trf("conn.connected_as", &[("host", host), ("agent", identity)]),
            Conn::Failed(t) => t.clone(),
        }
    }
}

#[derive(Default)]
struct Core {
    rows: Option<Vec<CoreJarRow>>,
    /// Versions to offer for a download and a hint for each; pushed once.
    versions: Option<(Vec<String>, Vec<String>)>,
    busy: bool,
    message: String,
    error: bool,
}

#[derive(Default)]
struct CreateState {
    busy: bool,
    error: String,
    /// Created: close the dialog and select this key.
    done: Option<String>,
    /// The source chosen in the dialog and its core jars.
    source: String,
    cores: Vec<String>,
}

/// One configured source and its connection.
#[derive(Default)]
struct Src {
    id: String,
    name: String,
    address: String,
    visible: bool,
    client: Option<Client>,
    handle: Option<Handle>,
    conn: Conn,
    /// Counts connection attempts; a late result of an older attempt is dropped.
    attempt: u64,
    list: Vec<Value>,
    stats: Value,
    hist: HashMap<String, Hist>,
}

#[derive(Default)]
struct PropsState {
    /// instance, properties_get reply; pushed once
    loaded: Option<(String, Value)>,
    saved: bool,
    busy: bool,
    /// a reload after a save is running: keep the save's note
    reloading: bool,
    note: String,
    error: bool,
}

/// The Files tab: the list and the open file. `Option` fields are pushed once, so the
/// window keeps what the user typed until something new arrives.
#[derive(Default)]
struct Files {
    /// instance, folder, rows, note
    list: Option<(String, String, Vec<FileRow>, String)>,
    /// path, content
    open: Option<(String, String)>,
    /// The editor content was saved.
    saved: bool,
    busy: bool,
    note: String,
    note_error: bool,
}

#[derive(Default)]
struct State {
    srcs: Vec<Src>,
    /// Sources folded in the instance list.
    collapsed: HashSet<String>,
    /// Key of the selected instance.
    selected: Option<String>,
    /// The source shown on the settings page; the core jars belong to it.
    admin: String,
    logs: Vec<LogLine>,
    log_serial: i32,
    /// Console commands sent per instance, shown inside the log.
    transcripts: HashMap<String, Vec<view::CmdBlock>>,
    next_cmd: u64,
    /// `log_serial` of the log last sent to the window.
    shown_serial: i32,
    /// The window uses the dark palette (console colors are made readable on it).
    dark: bool,
    action_running: bool,
    message: String,
    /// `plugin_list` of the selected instance.
    plugins: Value,
    plugin_busy: bool,
    files: Files,
    core: Core,
    create: CreateState,
    props: PropsState,
    /// Clear the selection in the window (the instance was deleted).
    deselect: bool,
    /// Host key to confirm: (source, shown now, trusted before if it changed).
    trust: Option<(String, String, String)>,
    /// Show this source in the settings (its connection failed).
    open_settings: Option<String>,
    /// Ask for the passphrase of this source's key (true: the last one was wrong).
    ask_passphrase: Option<(String, bool)>,
}

impl State {
    fn src(&self, id: &str) -> Option<&Src> {
        self.srcs.iter().find(|s| s.id == id)
    }

    fn handle_of(&self, id: &str) -> Option<Handle> {
        self.src(id)?.handle.clone()
    }

    /// The session and instance name an instance key points at.
    fn target(&self, key: &str) -> Option<(Handle, String)> {
        let (src, name) = split_key(key);
        Some((self.handle_of(src)?, name.to_string()))
    }

    /// The listed instance a key points at.
    fn instance(&self, key: &str) -> Option<&Value> {
        let (src, name) = split_key(key);
        self.src(src)?.list.iter().find(|i| i["name"] == name)
    }

    fn any_connected(&self) -> bool {
        self.srcs.iter().any(|s| s.handle.is_some())
    }
}

fn main() -> anyhow::Result<()> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        // Skia draws text more sharply than femtovg's grayscale-only antialiasing.
        .renderer_name("skia".into())
        .select()?;
    let (s, notice) = config::load();
    let ui = AppWindow::new()?;
    settings_ui::install_text(&ui);
    settings_ui::apply_language(&ui, &s.language);
    let prefs = Rc::new(RefCell::new(s.clone()));

    let (tx, rx) = mpsc::unbounded_channel::<Cmd>();
    if let Some(n) = notice {
        let _ = tx.send(Cmd::Notice(n));
    }

    ui.set_follow_log(s.follow_log);
    settings_ui::apply_theme(&ui, &s);
    let ctx = settings_ui::Ctx::new(&ui, prefs.clone(), tx.clone());
    settings_ui::init(&ctx, &ui, &s);

    let c = ctx.clone();
    window::init(&ui, move || {
        c.save_window_sizes();
        let _ = slint::quit_event_loop();
    });

    let (w, p) = (ui.as_weak(), prefs.clone());
    ui.on_prefs_changed(move || {
        let ui = w.unwrap();
        let mut s = p.borrow_mut();
        s.follow_log = ui.get_follow_log();
        save_quietly(&s, &ui);
    });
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
    ui.on_send_command(move |c| {
        let ui = w.unwrap();
        let _ = t.send(Cmd::Console(ui.get_selected().to_string(), c.trim().to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_upload_plugin(move || {
        let ui = w.unwrap();
        let key = ui.get_selected().to_string();
        // The capture run picks its jar without a dialog.
        #[cfg(feature = "capture")]
        if let Some(jar) = std::env::var_os("ALIGN_GUI_CAPTURE_PLUGIN") {
            let _ = t.send(Cmd::PluginUpload(key, jar.into()));
            return;
        }
        let picked = rfd::FileDialog::new()
            .set_title(trf("plugins.upload_dialog", &[("name", &ui.get_selected_name())]))
            .add_filter("Plugin (.jar)", &["jar"])
            .pick_file();
        if let Some(path) = picked {
            let _ = t.send(Cmd::PluginUpload(key, path));
        }
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_plugin_op(move |op, plugin| {
        let name = w.unwrap().get_selected().to_string();
        let _ = t.send(Cmd::PluginOp(name, op.to_string(), plugin.to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_load_files(move || {
        let ui = w.unwrap();
        let _ = t.send(Cmd::FilesLoad(ui.get_selected().to_string(), ui.get_files_dir().trim().trim_matches('/').to_string()));
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_open_file(move |path| {
        let _ = t.send(Cmd::FileOpen(w.unwrap().get_selected().to_string(), path.to_string()));
    });
    let t = tx.clone();
    ui.on_palette_changed(move |dark| {
        let _ = t.send(Cmd::Dark(dark));
    });
    let _ = tx.send(Cmd::Dark(ui.get_dark_colors()));
    // Syntax colors of the config file editor: made off the UI thread a moment after the text
    // stops changing; a result for text that has changed since is dropped (see CodeEditor).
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
    // Config files tree: rows rebuilt here from the listing and the open folders (saved).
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
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_save_file(move || {
        let ui = w.unwrap();
        let _ = t.send(Cmd::FileSave(ui.get_selected().to_string(), ui.get_edit_path().to_string(), ui.get_edit_text().to_string()));
    });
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
        let dest = std::env::var_os("ALIGN_GUI_CAPTURE_DOWNLOAD").map(|d| PathBuf::from(d).join(&default));
        #[cfg(not(feature = "capture"))]
        let dest = rfd::FileDialog::new().set_title(tr("download.dialog")).set_file_name(&default).save_file();
        if let Some(dest) = dest {
            let _ = t.send(Cmd::Download(key, vec![path], dest));
        }
    });
    let (t, w) = (tx.clone(), ui.as_weak());
    ui.on_clear_transcript(move || {
        let name = w.unwrap().get_selected().to_string();
        let _ = t.send(Cmd::ClearTranscript(name));
    });

    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(worker(rx, weak));
    });

    let window = s.window.and_then(|w| w.usable(config::WindowSize::MAIN_MIN));
    if let Some(w) = window {
        ui.window().set_size(slint::LogicalSize::new(w.width, w.height));
    }
    ui.show()?;
    if window.is_some_and(|w| w.maximized) {
        ui.window().set_maximized(true);
        ui.global::<WindowCtl>().set_maximized(true);
    }
    // Connect the shown sources; with none configured, show the settings.
    if !ctx.auto_connect() {
        ctx.open_settings(Some(0));
    }
    #[cfg(feature = "capture")]
    capture::start(&ui);
    slint::run_event_loop()?;
    Ok(())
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

/// Save after a preference changed; a failure shows in the status bar instead of a dialog.
fn save_quietly(s: &Settings, ui: &AppWindow) {
    if let Err(e) = config::save(s) {
        ui.set_message(trf("settings.save_failed", &[("error", &format!("{e:#}"))]).into());
    }
}

async fn worker(mut rx: mpsc::UnboundedReceiver<Cmd>, ui: Weak<AppWindow>) {
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
    let mut st = State::default();
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            // Browsing files changes nothing the refresh reads, and the refresh waits for every
            // source's list and stats and the selected log: while it runs the next click or reply
            // waits too, so it is skipped for those.
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return };
                let quick = matches!(cmd, Cmd::FilesLoad(..) | Cmd::FileOpen(..) | Cmd::FileSave(..) | Cmd::PropsLoad(..) | Cmd::Download(..));
                handle_cmd(&mut st, cmd, &ev_tx);
                if !quick {
                    refresh(&mut st, false).await;
                }
            }
            Some(ev) = ev_rx.recv() => {
                let quick = matches!(ev, Event::Files(..) | Event::FileLoaded(..) | Event::FileSaved(..) | Event::Props(..) | Event::Downloaded(..));
                handle_event(&mut st, ev, &ev_tx);
                if !quick {
                    refresh(&mut st, false).await;
                }
            }
            _ = tick.tick() => refresh(&mut st, true).await,
        }
        push_ui(&mut st, &ui);
    }
}

fn handle_cmd(st: &mut State, cmd: Cmd, ev: &mpsc::UnboundedSender<Event>) {
    match cmd {
        Cmd::Sources(list) => {
            let mut old = std::mem::take(&mut st.srcs);
            for info in list {
                let mut src = match old.iter().position(|s| s.id == info.id) {
                    Some(i) => old.remove(i),
                    None => Src { id: info.id.clone(), ..Default::default() },
                };
                // A hidden source is not used: its session (or attempt) ends.
                if !info.visible && src.visible {
                    src.attempt += 1;
                    drop_session(st, &mut src);
                    src.conn = Conn::Idle;
                }
                (src.name, src.address, src.visible) = (info.name, info.address, info.visible);
                st.srcs.push(src);
            }
            // Removed sources.
            for mut src in old {
                drop_session(st, &mut src);
            }
            st.collapsed.retain(|id| st.srcs.iter().any(|s| &s.id == id));
        }
        Cmd::Connect(req) => {
            let id = req.source.clone();
            let Some((i, mut src)) = take_src(st, &id) else { return };
            drop_session(st, &mut src);
            src.attempt += 1;
            let host = config::host_id(&req.host, req.port);
            src.conn = Conn::Connecting(host.clone());
            st.message = format!("{}: {}", src.name, src.conn.text());
            let (ev, attempt) = (ev.clone(), src.attempt);
            put_src(st, (i, src));
            tokio::spawn(async move {
                let r = async {
                    let key = ssh::load_key(&req.key_path, &req.passphrase)?;
                    let o = ssh::ConnectOptions {
                        host: req.host,
                        port: req.port,
                        key,
                        known_fingerprint: req.known,
                    };
                    Client::connect(o).await
                }
                .await;
                let _ = ev.send(Event::Connected(id, attempt, host, Box::new(r)));
            });
        }
        Cmd::ConnectInvalid(id, text) => {
            let Some((i, mut src)) = take_src(st, &id) else { return };
            src.attempt += 1;
            drop_session(st, &mut src);
            src.conn = Conn::Failed(text);
            put_src(st, (i, src));
        }
        Cmd::Disconnect(id) => {
            let Some((i, mut src)) = take_src(st, &id) else { return };
            src.attempt += 1;
            drop_session(st, &mut src);
            src.conn = Conn::Idle;
            st.message = format!("{}: {}", src.name, tr("conn.disconnected"));
            put_src(st, (i, src));
        }
        Cmd::ToggleSource(id) => {
            if !st.collapsed.remove(&id) {
                st.collapsed.insert(id);
            }
        }
        Cmd::Admin(id) => {
            if st.admin != id {
                st.admin = id;
                st.core = Core { rows: Some(Vec::new()), versions: Some(Default::default()), ..Default::default() };
            }
        }
        Cmd::CreateFor(id) => {
            st.create.source = id.clone();
            st.create.cores.clear();
            let Some(h) = st.handle_of(&id) else { return };
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call_json("core_jar_list", json!({})).await;
                let _ = ev.send(Event::CreateCores(id, r));
            });
        }
        Cmd::Select(key) => select(st, key),
        Cmd::CoreJars => list_core_jars(st, ev),
        Cmd::CoreJarUpload(path, name) => {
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
        Cmd::CoreJarDelete(name) => {
            let Some(h) = st.handle_of(&st.admin) else { return };
            let src = st.admin.clone();
            st.core.busy = true;
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call("core_jar_delete", json!({"name": name})).await.map(|_| trf("core.deleted", &[("name", &name)]));
                let _ = ev.send(Event::CoreJarDone(src, r));
            });
        }
        Cmd::CoreVersions(project, unstable) => {
            let Some(h) = st.handle_of(&st.admin) else { return };
            let src = st.admin.clone();
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call_json("core_jar_versions", json!({"project": project})).await;
                let _ = ev.send(Event::CoreVersions(src, r, unstable));
            });
        }
        Cmd::CoreDownload(project, version, unstable, name) => {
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
        Cmd::Create(req) => {
            let Some(h) = st.handle_of(&req.source) else { return };
            st.create = CreateState { busy: true, ..Default::default() };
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
        Cmd::WorldReset(key, dims, seed) => {
            let Some((h, name)) = st.target(&key) else { return };
            st.action_running = true;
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
                let _ = ev.send(Event::ActionDone(msg));
            });
        }
        Cmd::Delete(key) => {
            let Some((h, name)) = st.target(&key) else { return };
            st.action_running = true;
            st.message = trf("delete.running", &[("name", &name)]);
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call("instance_delete", json!({"name": name, "confirm": true})).await;
                let _ = ev.send(Event::Deleted(key, r));
            });
        }
        Cmd::PropsLoad(key) => {
            let Some((h, name)) = st.target(&key) else { return };
            st.props.busy = true;
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call_json("properties_get", json!({"name": name})).await;
                let _ = ev.send(Event::Props(key, r));
            });
        }
        Cmd::PropsSave(key, values) => {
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
        Cmd::Download(key, paths, dest) => {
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
        Cmd::Action(key, action) => {
            let Some((h, name)) = st.target(&key) else { return };
            let tool = match action.as_str() {
                "start" => "instance_start",
                "stop" => "instance_stop",
                "restart" => "instance_restart",
                _ => return,
            };
            st.action_running = true;
            st.message = trf("action.running", &[("action", &view::action_word(&action)), ("name", &name)]);
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call(tool, json!({"name": name})).await;
                let _ = ev.send(Event::ActionDone(view::action_summary(&action, &name, r)));
            });
        }
        Cmd::Console(key, command) => {
            let Some((h, name)) = st.target(&key) else { return };
            if command.is_empty() {
                return;
            }
            st.next_cmd += 1;
            let id = st.next_cmd;
            // Placed after the log line that was last when the command was sent.
            let anchor = if is_selected(st, &key) { st.logs.last().map(|l| l.text.to_string()) } else { None };
            // The output arrives in the log itself, so only the command is shown.
            let echo = LogLine { text: format!("» {command}").into(), level: 3 };
            let blocks = st.transcripts.entry(key.clone()).or_default();
            blocks.push(view::CmdBlock { id, anchor, lines: vec![echo] });
            trim_transcript(blocks);
            st.log_serial += 1;
            let ev = ev.clone();
            tokio::spawn(async move {
                // The agent's "sent" note is not shown; errors are.
                let r = h.call("console_command", json!({"name": name, "command": command})).await.map(|_| String::new());
                let _ = ev.send(Event::ConsoleDone(key, id, r));
            });
        }
        Cmd::ClearTranscript(name) => {
            st.transcripts.remove(&name);
            st.log_serial += 1;
        }
        Cmd::Notice(n) => st.message = n,
        // The loop pushes everything after each command.
        Cmd::Repaint => {}
        Cmd::Dark(dark) => {
            st.dark = dark;
            // Lay the console out again with colors for the new palette.
            st.shown_serial = st.log_serial.wrapping_add(1);
        }
        Cmd::PluginUpload(key, path) => {
            let Some((h, name)) = st.target(&key) else { return };
            st.plugin_busy = true;
            let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            st.message = trf("upload.uploading", &[("file", &file)]);
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = async {
                    let up = h.upload(&path).await?;
                    if up["plugin"].is_null() {
                        return Err(trf("plugins.not_a_plugin", &[("file", &file)]));
                    }
                    let id = up["upload_id"].as_str().unwrap_or_default();
                    let v = h
                        .call_json("plugin_deploy", json!({"name": name, "upload_id": id, "restart": false}))
                        .await?;
                    Ok(view::deploy_summary(&name, &v))
                }
                .await;
                let _ = ev.send(Event::PluginDone(r));
            });
        }
        Cmd::PluginOp(key, op, plugin) => {
            let Some((h, name)) = st.target(&key) else { return };
            let tool = match op.as_str() {
                "remove" => "plugin_remove",
                "rollback" => "plugin_rollback",
                _ => return,
            };
            st.plugin_busy = true;
            let ev = ev.clone();
            tokio::spawn(async move {
                let args = if op == "rollback" {
                    json!({"name": name, "plugin": plugin, "restart": false})
                } else {
                    json!({"name": name, "plugin": plugin})
                };
                let r = h.call(tool, args).await.map(|_| {
                    if op == "rollback" {
                        trf("plugins.rolled_back", &[("plugin", &plugin)])
                    } else {
                        trf("plugins.removed", &[("plugin", &plugin)])
                    }
                });
                let _ = ev.send(Event::PluginDone(r));
            });
        }
        Cmd::FilesLoad(key, dir) => {
            let Some((h, name)) = st.target(&key) else { return };
            st.files.busy = true;
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call_json("file_list", json!({"name": name, "path": dir, "depth": 5})).await;
                let _ = ev.send(Event::Files(key, dir, r));
            });
        }
        Cmd::FileOpen(key, path) => {
            let Some((h, name)) = st.target(&key) else { return };
            st.files.busy = true;
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call("file_read", json!({"name": name, "path": path})).await;
                let _ = ev.send(Event::FileLoaded(key, path, r));
            });
        }
        Cmd::FileSave(key, path, content) => {
            let Some((h, name)) = st.target(&key) else { return };
            st.files.busy = true;
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call("file_write", json!({"name": name, "path": path, "content": content})).await;
                let _ = ev.send(Event::FileSaved(key, path, r));
            });
        }
    }
}

fn select(st: &mut State, name: String) {
    st.selected = Some(name);
    st.logs.clear();
    st.log_serial += 1;
    st.plugins = Value::Null;
    // An empty owner makes the Config files tab list again when it is shown.
    st.files = Files { list: Some(Default::default()), open: Some(Default::default()), ..Default::default() };
    st.props = PropsState { loaded: Some((String::new(), Value::Null)), ..Default::default() };
}

fn list_core_jars(st: &mut State, ev: &mpsc::UnboundedSender<Event>) {
    let Some(h) = st.handle_of(&st.admin) else { return };
    let src = st.admin.clone();
    st.core.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call_json("core_jar_list", json!({})).await;
        let _ = ev.send(Event::CoreJars(src, r));
    });
}

/// Take a source out of the list to change it next to the rest of the state; `None` when it
/// is not configured (any more).
fn take_src(st: &mut State, id: &str) -> Option<(usize, Src)> {
    let i = st.srcs.iter().position(|s| s.id == id)?;
    Some((i, st.srcs.remove(i)))
}

/// Put a source back at its place.
fn put_src(st: &mut State, (i, src): (usize, Src)) {
    st.srcs.insert(i.min(st.srcs.len()), src);
}

/// Text for a failed connection; asks for trust when the host key is new or changed, or
/// for the key's passphrase.
fn connect_failed(st: &mut State, src: &mut Src, e: ConnectError) {
    let id = src.id.clone();
    let text = match e {
        ConnectError::UnknownHost { fingerprint } => {
            st.trust = Some((id.clone(), fingerprint, String::new()));
            tr("trust.first_status").into()
        }
        ConnectError::HostKeyChanged { expected, actual } => {
            let t = trf("trust.changed_status", &[("expected", &expected), ("actual", &actual)]);
            st.trust = Some((id.clone(), actual, expected));
            t
        }
        ConnectError::AuthRejected => tr("conn.key_refused").into(),
        ConnectError::NeedsPassphrase => {
            st.ask_passphrase = Some((id.clone(), false));
            tr("conn.needs_passphrase").into()
        }
        ConnectError::WrongPassphrase => {
            st.ask_passphrase = Some((id.clone(), true));
            tr("conn.wrong_passphrase").into()
        }
        ConnectError::NotPrivateKey => trf("conn.key_error", &[("error", &tr("key.not_openssh"))]),
        ConnectError::Unsupported(alg) => {
            trf("conn.key_error", &[("error", &format!("{alg} {}", tr("key.unsupported_hint")))])
        }
        ConnectError::Key(e) => trf("conn.key_error", &[("error", &e)]),
        ConnectError::Network(e) => trf("conn.failed", &[("error", &e)]),
        ConnectError::Timeout => trf("conn.failed", &[("error", &tr("conn.timeout"))]),
        ConnectError::SubsystemRefused(name) => trf("conn.subsystem_refused", &[("name", &name)]),
    };
    st.message = format!("{}: {text}", src.name);
    src.conn = Conn::Failed(text);
    // A passphrase prompt is enough; anything else is shown on the source's settings.
    if st.ask_passphrase.is_none() {
        st.open_settings = Some(id);
    }
}

fn handle_event(st: &mut State, ev: Event, tx: &mpsc::UnboundedSender<Event>) {
    match ev {
        Event::Connected(id, attempt, host, r) => {
            let Some((i, mut src)) = take_src(st, &id).filter(|(_, s)| s.attempt == attempt) else {
                // Superseded (disconnect, a newer attempt, removed): close a late success quietly.
                if let Ok(c) = *r {
                    tokio::spawn(c.close());
                }
                return;
            };
            match *r {
                Ok(c) => {
                    src.handle = Some(c.handle());
                    src.conn = Conn::Connected { host: host.clone(), identity: c.identity.clone() };
                    src.client = Some(c);
                    st.message = format!("{}: {}", src.name, trf("conn.connected", &[("host", &host)]));
                    put_src(st, (i, src));
                    if st.admin == id {
                        list_core_jars(st, tx);
                    }
                }
                Err(e) => {
                    connect_failed(st, &mut src, e);
                    put_src(st, (i, src));
                }
            }
        }
        Event::CreateCores(id, r) => {
            if st.create.source == id
                && let Ok(v) = r
            {
                st.create.cores = v.as_array().into_iter().flatten().filter_map(|j| j["name"].as_str().map(String::from)).collect();
            }
        }
        Event::ActionDone(msg) => {
            st.action_running = false;
            st.message = msg;
        }
        Event::ConsoleDone(name, id, r) => {
            let (text, level) = match r {
                Ok(t) => (t, 0),
                Err(e) => (e, 2),
            };
            if let Some(blocks) = st.transcripts.get_mut(&name) {
                if let Some(b) = blocks.iter_mut().find(|b| b.id == id) {
                    b.lines.extend(text.lines().filter(|l| !l.is_empty()).map(|l| LogLine { text: l.into(), level }));
                }
                trim_transcript(blocks);
                st.log_serial += 1;
            }
        }
        Event::CoreJars(src, _) | Event::CoreJarDone(src, _) | Event::CoreVersions(src, ..) if src != st.admin => {}
        Event::CoreJars(_, r) => {
            st.core.busy = false;
            match r {
                Ok(v) => st.core.rows = Some(view::core_rows(&v)),
                Err(e) => {
                    st.core.message = trf("core.list_failed", &[("error", &e)]);
                    st.core.error = true;
                }
            }
        }
        Event::CoreVersions(_, r, unstable) => match r {
            Ok(v) => st.core.versions = Some(view::core_versions(&v, unstable)),
            Err(e) => {
                st.core.message = trf("core.versions_failed", &[("error", &e)]);
                st.core.error = true;
            }
        },
        Event::CoreJarDone(_, r) => {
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
            list_core_jars(st, tx);
        }
        Event::Created(src, name, r) => {
            st.create.busy = false;
            match r {
                Ok(v) => {
                    st.message = view::create_summary(&name, &v);
                    let key = key_of(&src, &name);
                    select(st, key.clone());
                    st.create.done = Some(key);
                }
                Err(e) => st.create.error = e,
            }
        }
        Event::Deleted(key, r) => {
            st.action_running = false;
            let name = split_key(&key).1.to_string();
            match r {
                Ok(_) => {
                    st.message = trf("delete.done", &[("name", &name)]);
                    if is_selected(st, &key) {
                        st.selected = None;
                        st.logs.clear();
                        st.log_serial += 1;
                        st.deselect = true;
                    }
                }
                Err(e) => st.message = trf("delete.failed", &[("error", &e)]),
            }
        }
        Event::Props(name, r) => {
            st.props.busy = false;
            let reloading = std::mem::take(&mut st.props.reloading);
            if !is_selected(st, &name) {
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
        Event::PropsSaved(name, r) => {
            st.props.busy = false;
            if !is_selected(st, &name) {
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
        Event::Downloaded(r) => {
            st.message = match r {
                Ok(t) => t,
                Err(e) => trf("download.failed", &[("error", &e)]),
            };
        }
        Event::PluginDone(r) => {
            st.plugin_busy = false;
            st.message = match r {
                Ok(t) => t,
                Err(e) => trf("plugins.failed", &[("error", &e)]),
            };
        }
        Event::Files(name, dir, r) => {
            st.files.busy = false;
            if !is_selected(st, &name) {
                return;
            }
            match r {
                Ok(v) => {
                    let (rows, cut) = view::file_rows(&v);
                    let note = if cut {
                        tr("files.too_many").to_string()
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
        Event::FileLoaded(name, path, r) => {
            st.files.busy = false;
            if !is_selected(st, &name) {
                return;
            }
            match r {
                Ok(text) => {
                    st.files.open = Some((path, view::strip_read_note(text)));
                    files_note(st, String::new(), false);
                }
                Err(e) => files_note(st, trf("files.open_failed", &[("file", &path), ("error", &e)]), true),
            }
        }
        Event::FileSaved(name, path, r) => {
            st.files.busy = false;
            if !is_selected(st, &name) {
                return;
            }
            match r {
                Ok(_) => {
                    st.files.saved = true;
                    files_note(st, trf("files.saved", &[("file", &path)]), false);
                }
                Err(e) => files_note(st, trf("props.not_saved", &[("error", &e)]), true),
            }
        }
    }
}

/// Results that belong to the instance shown now; a late reply for another one is dropped.
fn is_selected(st: &State, key: &str) -> bool {
    st.selected.as_deref() == Some(key)
}

fn files_note(st: &mut State, text: String, error: bool) {
    st.files.note = text;
    st.files.note_error = error;
}

/// Drop the oldest commands once their lines pass `TRANSCRIPT_MAX` (the newest is always kept).
fn trim_transcript(blocks: &mut Vec<view::CmdBlock>) {
    let mut total: usize = blocks.iter().map(|b| b.lines.len()).sum();
    while total > TRANSCRIPT_MAX && blocks.len() > 1 {
        total -= blocks.remove(0).lines.len();
    }
}

/// End a source's session and forget what came from it.
fn drop_session(st: &mut State, src: &mut Src) {
    src.handle = None;
    if let Some(c) = src.client.take() {
        tokio::spawn(c.close());
    }
    src.list.clear();
    src.stats = Value::Null;
    src.hist.clear();
    let id = src.id.as_str();
    if st.selected.as_deref().is_some_and(|k| split_key(k).0 == id) {
        clear_selection(st);
    }
    if st.admin == id {
        st.core = Core { rows: Some(Vec::new()), ..Default::default() };
    }
    if st.create.source == id {
        st.create = CreateState::default();
    }
}

fn clear_selection(st: &mut State) {
    st.selected = None;
    st.deselect = true;
    st.logs.clear();
    st.log_serial += 1;
    st.action_running = false;
    st.plugin_busy = false;
    st.plugins = Value::Null;
    st.props = PropsState { loaded: Some((String::new(), Value::Null)), ..Default::default() };
    st.files = Files { list: Some(Default::default()), open: Some(Default::default()), ..Default::default() };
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
        let Some((i, mut src)) = take_src(st, &id) else { continue };
        if src.handle.is_none() {
            put_src(st, (i, src));
            continue;
        }
        match list {
            Ok(Value::Array(a)) => src.list = a,
            Ok(_) => {}
            Err(e) if closed => {
                let text = trf("conn.lost", &[("error", &e)]);
                st.message = format!("{}: {text}", src.name);
                drop_session(st, &mut src);
                src.conn = Conn::Failed(text);
                put_src(st, (i, src));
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
                push(&mut hist.cpu, s.and_then(|s| s["cpu_percent"].as_f64()).unwrap_or(0.0));
                push(&mut hist.rss, s.and_then(|s| s["rss_mb"].as_f64()).unwrap_or(0.0));
                push(&mut hist.players, inst["online_players"].as_f64().unwrap_or(0.0));
            }
            let names: Vec<String> = src.list.iter().filter_map(|i| i["name"].as_str().map(String::from)).collect();
            src.hist.retain(|k, _| names.contains(k));
        }
        put_src(st, (i, src));
    }
    let Some(key) = st.selected.clone() else { return };
    if st.instance(&key).is_none() {
        // Gone, or its source disconnected.
        clear_selection(st);
        return;
    }
    let Some((h, name)) = st.target(&key) else { return };
    // Polled like the log: plugin_list from the GUI is not audited.
    let (r, plugins) = tokio::join!(
        h.call("logs_tail", json!({"name": name, "lines": LOG_LINES, "colors": true})),
        h.call_json("plugin_list", json!({"name": name}))
    );
    if !is_selected(st, &key) {
        return;
    }
    if let Ok(p) = plugins {
        st.plugins = p;
    }
    let lines = match r {
        Ok(t) => view::log_lines(&t),
        Err(e) => vec![LogLine { text: e.into(), level: 1 }],
    };
    let changed = lines.len() != st.logs.len() || lines.last().map(|l| &l.text) != st.logs.last().map(|l| &l.text);
    if changed {
        st.logs = lines;
        st.log_serial += 1;
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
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

/// Copy the state into the window (models must be created on the UI thread).
fn push_ui(st: &mut State, ui: &Weak<AppWindow>) {
    let connected = st.any_connected();
    let rows = tree_rows(st);
    let sources = source_rows(st);
    let shown = st.srcs.iter().filter(|s| s.visible).count();
    let up = st.srcs.iter().filter(|s| s.visible && s.handle.is_some()).count();
    let summary = if shown == 0 { String::new() } else { trf("source.summary", &[("up", &up), ("count", &shown)]) };
    let sel = st.selected.clone().unwrap_or_default();
    let (sel_src, sel_name) = split_key(&sel);
    let (sel_src, sel_name) = (sel_src.to_string(), sel_name.to_string());
    let src = st.src(&sel_src);
    let source_name = src.map(|s| s.name.clone()).unwrap_or_default();
    let detail = st.instance(&sel).cloned();
    let stats = src.map(|s| &s.stats).cloned().unwrap_or(Value::Null);
    let charts = detail
        .as_ref()
        .map(|d| view::charts(d, src.and_then(|s| s.hist.get(&sel_name)), view::stats_of(&stats, &sel_name)))
        .unwrap_or_default();
    let facts = detail.as_ref().map(|d| view::facts(d, view::stats_of(&stats, &sel_name))).unwrap_or_default();
    let plugins = view::plugin_rows(&st.plugins);
    let plugin_busy = st.plugin_busy;
    let kind = detail.as_ref().and_then(|d| d["kind"].as_str()).unwrap_or("").to_string();
    let software = detail.as_ref().map(|d| { let (n, v) = view::software(d); (n, v.to_string()) }).unwrap_or_default();
    let core_rows = st.core.rows.take();
    let (core_msg, core_err, core_busy) = (st.core.message.clone(), st.core.error, st.core.busy);
    let core_versions = st.core.versions.take();
    // The create dialog: connected sources and the chosen one's core jars.
    let create_sources: Vec<(String, String)> =
        st.srcs.iter().filter(|s| s.handle.is_some()).map(|s| (s.id.clone(), s.name.clone())).collect();
    let core_names = st.create.cores.clone();
    let (create_busy, create_err, create_done) = (st.create.busy, st.create.error.clone(), st.create.done.take());
    let props_loaded = st.props.loaded.take();
    let props_saved = std::mem::take(&mut st.props.saved);
    let (props_busy, props_note, props_err) = (st.props.busy, st.props.note.clone(), st.props.error);
    let deselect = std::mem::take(&mut st.deselect);
    let files_list = st.files.list.take();
    let files_open = st.files.open.take();
    let files_saved = std::mem::take(&mut st.files.saved);
    let (files_busy, files_note, files_err) = (st.files.busy, st.files.note.clone(), st.files.note_error);
    let status = detail.as_ref().and_then(|d| d["status"].as_str()).unwrap_or("").to_string();
    // Merged again only when something changed (the window lays the text out again).
    let merged = if st.shown_serial == st.log_serial {
        None
    } else {
        let blocks = st.transcripts.get(&sel).map(Vec::as_slice).unwrap_or_default();
        st.shown_serial = st.log_serial;
        Some(view::log_markdown(&view::merge_log(&st.logs, blocks), st.dark))
    };
    let (serial, running, message) = (st.log_serial, st.action_running, st.message.clone());
    let (conn_state, conn_text) =
        st.src(&st.admin).map(|s| (s.conn.state(), s.conn.text())).unwrap_or((0, tr("conn.not_connected").into()));
    let trust = st.trust.take();
    let open_settings = st.open_settings.take();
    let ask_passphrase = st.ask_passphrase.take();
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(ui) = ui.upgrade() else { return };
        let sw = ui.global::<SettingsState>();
        ui.set_connected(connected);
        ui.set_host_text(summary.into());
        ui.set_instances(model(rows));
        ui.set_selected_source_name(source_name.into());
        ui.set_d_status(status.clone().into());
        ui.set_d_status_text(i18n::status(&status).into());
        ui.set_d_status_color(view::status_color(&status));
        ui.set_facts(model(facts));
        ui.set_plugins(model(plugins));
        ui.set_d_kind(kind.into());
        ui.set_d_software(software.0.into());
        ui.set_d_software_version(software.1.into());
        ui.set_core_names(model(core_names.iter().map(SharedString::from).collect()));
        ui.set_create_source_ids(model(create_sources.iter().map(|(id, _)| SharedString::from(id)).collect()));
        ui.set_create_source_names(model(create_sources.iter().map(|(_, n)| SharedString::from(n)).collect()));
        ui.set_create_busy(create_busy);
        ui.set_create_error(create_err.into());
        if let Some(key) = create_done {
            ui.set_dialog("".into());
            let name = split_key(&key).1.to_string();
            ui.set_selected(key.into());
            ui.set_selected_name(name.into());
        }
        if deselect {
            ui.set_selected("".into());
            ui.set_selected_name("".into());
        }
        if let Some((key, v)) = props_loaded {
            ui.set_props_for(key.into());
            ui.set_props(model(view::prop_rows(&v)));
            ui.set_props_dirty(false);
        }
        if props_saved {
            ui.set_props_dirty(false);
        }
        ui.set_props_busy(props_busy);
        ui.set_props_note(props_note.into());
        ui.set_props_note_error(props_err);
        if let Some(rows) = core_rows {
            sw.set_core_jars(model(rows));
        }
        sw.set_core_message(core_msg.into());
        sw.set_core_message_error(core_err);
        sw.set_core_busy(core_busy);
        if let Some((versions, hints)) = core_versions {
            sw.set_dl_versions(model(versions.into_iter().map(SharedString::from).collect()));
            sw.set_dl_hints(model(hints.into_iter().map(SharedString::from).collect()));
            sw.set_dl_version(0);
        }
        ui.set_plugin_busy(plugin_busy);
        if let Some((key, dir, rows, note)) = files_list {
            ui.set_files_for(key.into());
            ui.set_files_dir(dir.into());
            ui.set_file_entries(model(rows));
            ui.invoke_rebuild_files(true);
            ui.set_files_list_note(note.into());
        }
        if let Some((path, text)) = files_open {
            ui.set_edit_path(path.into());
            ui.set_edit_text(text.into());
            ui.set_edit_dirty(false);
            color_now(&ui);
        }
        if files_saved {
            ui.set_edit_dirty(false);
        }
        ui.set_files_busy(files_busy);
        ui.set_files_note(files_note.into());
        ui.set_files_note_error(files_err);
        ui.set_charts(model(charts));
        // Replace the text only when it changed: the window lays it out again.
        if let Some(md) = merged {
            // Escaped, so it always parses; plain text is only a fallback.
            ui.set_log_text(slint::StyledText::from_markdown(&md).unwrap_or_else(|_| slint::StyledText::from_plain_text(&md)));
        }
        ui.set_action_running(running);
        ui.set_message(message.into());
        if ui.get_log_serial() != serial {
            ui.set_log_serial(serial);
        }

        sw.set_sources(model(sources));
        sw.set_conn_state(conn_state);
        sw.set_conn_text(conn_text.into());
        settings_ui::after_push(&ui, trust, open_settings, ask_passphrase);
    });
}
