//! The settings page of the main window: the sources (each with its connection and core
//! jars), preferences and about; plus the passphrase prompt. Runs on the UI thread; the worker gets commands.

use std::{cell::RefCell, collections::HashMap, path::{Path, PathBuf}, rc::Rc};

use slint::{ComponentHandle, Model, SharedString, Weak};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    AppWindow, SettingsState, T, Theme, WindowCtl,
    config::{self, Settings, Source, WindowSize},
    model,
    msg::{Cmd, ConnectReq, SourceInfo},
    ssh,
    text::i18n::{self, tr, trf},
};

/// Index of the project combo box -> PaperMC project.
const PROJECTS: [&str; 3] = ["paper", "folia", "velocity"];

#[derive(Clone)]
pub struct Ctx {
    pub ui: Weak<AppWindow>,
    pub prefs: Rc<RefCell<Settings>>,
    pub tx: UnboundedSender<Cmd>,
    /// Passphrases typed this run, by key file; never saved.
    pub passphrases: Rc<RefCell<HashMap<String, String>>>,
    /// Sources waiting for the passphrase prompt (one is shown at a time).
    pub waiting: Rc<RefCell<Vec<String>>>,
}

impl Ctx {
    pub fn new(ui: &AppWindow, prefs: Rc<RefCell<Settings>>, tx: UnboundedSender<Cmd>) -> Self {
        Self { ui: ui.as_weak(), prefs, tx, passphrases: Rc::default(), waiting: Rc::default() }
    }
}

pub fn apply_theme(ui: &AppWindow, s: &Settings) {
    let theme = ui.global::<Theme>();
    theme.set_skin(config::index_of(&config::SKINS, &s.skin));
    theme.set_appearance(config::index_of(&config::APPEARANCES, &s.appearance));
    theme.set_font(config::index_of(&config::FONTS, &s.font));
}

/// Answer the window's `T.get` / `T.format` from the JSON catalogs. Once, at start.
pub fn install_text(ui: &AppWindow) {
    let t = ui.global::<T>();
    t.on_lookup(|key, language| i18n::text(i18n::Language::from_index(language), &key).into());
    t.on_lookup_format(|key, language, args| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        i18n::format_pairs(i18n::Language::from_index(language), &key, &args).into()
    });
}

/// Switch the window and the Rust texts to the language of the preferences.
pub fn apply_language(ui: &AppWindow, code: &str) {
    ui.global::<T>().set_language(i18n::apply(code).index());
}

/// Switch the main window to the settings (at `page`, if given).
pub fn show(ui: &AppWindow, page: Option<i32>) {
    if let Some(p) = page {
        ui.global::<SettingsState>().set_page(p);
    }
    ui.global::<WindowCtl>().set_view(1);
}

fn size_of(w: &slint::Window, old: Option<WindowSize>) -> WindowSize {
    let maximized = w.is_maximized();
    // A maximized window keeps the size it had before, so restoring brings that back.
    let size = w.size().to_logical(w.scale_factor());
    match (maximized, old) {
        (true, Some(old)) => WindowSize { maximized: true, ..old },
        _ => WindowSize { width: size.width.round(), height: size.height.round(), maximized },
    }
}

impl Ctx {
    pub fn open_settings(&self, page: Option<i32>) {
        if let Some(ui) = self.ui.upgrade() {
            show(&ui, page);
        }
    }

    /// Called when the main window closes.
    pub fn save_window_sizes(&self) {
        let mut s = self.prefs.borrow_mut();
        if let Some(ui) = self.ui.upgrade() {
            s.window = Some(size_of(ui.window(), s.window));
        }
        let _ = config::save(&s);
    }

    fn save(&self) {
        let s = self.prefs.borrow();
        if let Err(e) = config::save(&s)
            && let Some(ui) = self.ui.upgrade()
        {
            ui.set_message(trf("settings.save_failed", &[("error", &format!("{e:#}"))]).into());
        }
    }

    /// Tell the worker the sources as they are now.
    pub fn sync_sources(&self) {
        let list = self
            .prefs
            .borrow()
            .sources
            .iter()
            .map(|s| SourceInfo { id: s.id.clone(), name: s.label(), address: s.host_id(), visible: s.visible })
            .collect();
        let _ = self.tx.send(Cmd::Sources(list));
    }

    fn source(&self, id: &str) -> Option<Source> {
        self.prefs.borrow().source(id).cloned()
    }

    /// Show a source on the settings page (its form and core jars).
    pub fn select_source(&self, id: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let sw = ui.global::<SettingsState>();
        let src = self.source(id).unwrap_or_default();
        sw.set_cur_source(src.id.clone().into());
        sw.set_src_name(src.name.clone().into());
        sw.set_host(src.host.clone().into());
        sw.set_port(src.port.to_string().into());
        sw.set_key_path(src.key_path.clone().into());
        sw.set_trust_fingerprint("".into());
        sw.set_remove_pending(false);
        scan(&sw);
        self.show_known(&sw);
        let _ = self.tx.send(Cmd::Admin(src.id));
        // The core jar page reads its list again for the new source.
        if sw.get_page() == 1 {
            sw.invoke_refresh_core_jars();
        }
    }

    /// Host and port as typed; `Err` explains what is wrong.
    fn address(sw: &SettingsState) -> Result<(String, u16), String> {
        let host = sw.get_host().trim().to_string();
        let port = sw.get_port().trim().to_string();
        let port = if port.is_empty() { Ok(config::DEFAULT_PORT) } else { port.parse::<u16>().map_err(|_| ()) };
        match (host.is_empty(), port) {
            (false, Ok(p)) if p > 0 => Ok((host, p)),
            _ => Err(tr("conn.incomplete").into()),
        }
    }

    /// Store the form into the selected source. Nothing is stored when the address is invalid
    /// and something was typed there.
    fn save_form(&self) -> Result<(), String> {
        let Some(ui) = self.ui.upgrade() else { return Ok(()) };
        let sw = ui.global::<SettingsState>();
        let id = sw.get_cur_source().to_string();
        let addr = Self::address(&sw);
        {
            let mut s = self.prefs.borrow_mut();
            let Some(src) = s.sources.iter_mut().find(|s| s.id == id) else { return Ok(()) };
            src.name = sw.get_src_name().trim().to_string();
            src.key_path = sw.get_key_path().trim().trim_matches('"').to_string();
            match &addr {
                Ok((host, port)) => (src.host, src.port) = (host.clone(), *port),
                Err(_) if sw.get_host().trim().is_empty() => src.host.clear(),
                Err(_) => {}
            }
        }
        self.save();
        self.sync_sources();
        addr.map(|_| ())
    }

    /// Save the form, then connect the selected source.
    pub fn connect(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let id = ui.global::<SettingsState>().get_cur_source().to_string();
        if let Err(e) = self.save_form() {
            let _ = self.tx.send(Cmd::ConnectInvalid(id, e));
            return;
        }
        self.connect_source(&id);
    }

    /// Connect a source; asks for the key's passphrase first when it has one that was not typed yet.
    pub fn connect_source(&self, id: &str) {
        let Some(src) = self.source(id) else { return };
        if src.host.trim().is_empty() || src.key_path.trim().is_empty() {
            let _ = self.tx.send(Cmd::ConnectInvalid(src.id, tr("conn.incomplete").into()));
            return;
        }
        let encrypted = ssh::inspect_key(Path::new(&src.key_path)).is_ok_and(|k| k.encrypted);
        let passphrase = self.passphrases.borrow().get(&src.key_path).cloned();
        if encrypted && passphrase.is_none() {
            self.ask_passphrase(id, false);
            return;
        }
        let known = self.prefs.borrow().known_fingerprint(&src).map(str::to_string);
        let _ = self.tx.send(Cmd::Connect(ConnectReq {
            source: src.id.clone(),
            host: src.host.clone(),
            port: src.port,
            key_path: PathBuf::from(&src.key_path),
            passphrase: passphrase.unwrap_or_default(),
            known,
        }));
    }

    /// Show the passphrase prompt for a source, or queue it while another prompt is open.
    fn ask_passphrase(&self, id: &str, wrong: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let sw = ui.global::<SettingsState>();
        let Some(src) = self.source(id) else { return };
        if wrong {
            self.passphrases.borrow_mut().remove(&src.key_path);
        }
        let open = sw.get_pass_source();
        if !open.is_empty() && open.as_str() != id {
            let mut w = self.waiting.borrow_mut();
            if !w.iter().any(|x| x == id) {
                w.push(id.to_string());
            }
            return;
        }
        sw.set_pass_source(src.id.clone().into());
        sw.set_pass_source_name(src.label().into());
        sw.set_pass_key(src.key_path.clone().into());
        sw.set_pass_wrong(wrong);
        sw.set_passphrase("".into());
    }

    /// The prompt was answered (`Some`) or cancelled: connect, then show the next waiting prompt.
    fn answer_passphrase(&self, typed: Option<String>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let sw = ui.global::<SettingsState>();
        let id = sw.get_pass_source().to_string();
        let key = sw.get_pass_key().to_string();
        sw.set_pass_source("".into());
        sw.set_passphrase("".into());
        let mut waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        if let Some(p) = typed {
            self.passphrases.borrow_mut().insert(key.clone(), p);
            self.connect_source(&id);
            // Sources with the same key need no prompt of their own.
            let (same, rest): (Vec<_>, Vec<_>) =
                waiting.into_iter().partition(|w| self.source(w).is_some_and(|s| s.key_path == key));
            for w in same {
                self.connect_source(&w);
            }
            waiting = rest;
        }
        if !waiting.is_empty() {
            let next = waiting.remove(0);
            *self.waiting.borrow_mut() = waiting;
            self.connect_source(&next);
        }
    }

    /// At start: connect every shown source whose host key is trusted. False when there is
    /// nothing to connect (no sources yet, or none ready), so the settings are shown.
    pub fn auto_connect(&self) -> bool {
        self.sync_sources();
        let ready: Vec<String> = {
            let s = self.prefs.borrow();
            s.sources
                .iter()
                .filter(|src| src.visible && !src.host.is_empty() && s.known_fingerprint(src).is_some())
                .map(|src| src.id.clone())
                .collect()
        };
        for id in &ready {
            self.connect_source(id);
        }
        !ready.is_empty()
    }

    /// The trusted fingerprint for the address in the window.
    fn show_known(&self, sw: &SettingsState) {
        let fp = Self::address(sw)
            .ok()
            .and_then(|(h, p)| self.prefs.borrow().known_hosts.get(&config::host_id(&h, p)).cloned())
            .filter(|f| !f.is_empty())
            .unwrap_or_default();
        sw.set_known_fingerprint(fp.into());
    }

    fn add_source(&self) {
        let id = {
            let mut s = self.prefs.borrow_mut();
            let id = config::new_source_id(&s.sources);
            let n = s.sources.len() + 1;
            s.sources.push(Source { id: id.clone(), name: trf("source.new_name", &[("n", &n)]), ..Default::default() });
            id
        };
        self.save();
        self.sync_sources();
        self.select_source(&id);
    }

    fn remove_source(&self, id: &str) {
        let next = {
            let mut s = self.prefs.borrow_mut();
            s.sources.retain(|x| x.id != id);
            s.sources.first().map(|x| x.id.clone()).unwrap_or_default()
        };
        self.waiting.borrow_mut().retain(|w| w != id);
        self.save();
        self.sync_sources();
        self.select_source(&next);
    }

    fn set_visible(&self, id: &str, visible: bool) {
        let connect = {
            let mut s = self.prefs.borrow_mut();
            let Some(src) = s.sources.iter_mut().find(|x| x.id == id) else { return };
            src.visible = visible;
            let src = src.clone();
            visible && !src.host.is_empty() && s.known_fingerprint(&src).is_some()
        };
        self.save();
        self.sync_sources();
        if connect {
            self.connect_source(id);
        }
    }
}

/// What the worker asks of the settings after a push: confirm a host key, show a source whose
/// connection failed, or ask for a passphrase.
pub fn after_push(
    ui: &AppWindow,
    trust: Option<(String, String, String)>,
    open_settings: Option<String>,
    ask_passphrase: Option<(String, bool)>,
) {
    let Some(ctx) = CTX.with(|c| c.borrow().clone()) else { return };
    let sw = ui.global::<SettingsState>();
    if let Some((id, now, old)) = trust {
        if sw.get_cur_source().as_str() != id {
            ctx.select_source(&id);
        }
        sw.set_trust_old(old.into());
        sw.set_trust_fingerprint(now.into());
        show(ui, Some(0));
    }
    if let Some(id) = open_settings
        && ui.global::<WindowCtl>().get_view() != 1
    {
        if sw.get_cur_source().as_str() != id {
            ctx.select_source(&id);
        }
        show(ui, Some(0));
    }
    if let Some((id, wrong)) = ask_passphrase {
        ctx.ask_passphrase(&id, wrong);
    }
}

thread_local! {
    /// The settings context, for `after_push` (called from the worker's pushes on the UI thread).
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
}

/// Facts about the key file in the window.
fn show_key_info(sw: &SettingsState) {
    let path = sw.get_key_path().trim().trim_matches('"').to_string();
    let (info, error, encrypted) = if path.is_empty() {
        (String::new(), false, false)
    } else {
        match ssh::inspect_key(std::path::Path::new(&path)) {
            Ok(k) => (key_description(&k), !k.supported, k.encrypted),
            Err(ssh::ConnectError::NotPrivateKey) => (tr("key.not_openssh").into(), true, false),
            Err(ssh::ConnectError::Key(e)) => (e, true, false),
            Err(_) => (String::new(), true, false),
        }
    };
    sw.set_key_info(info.into());
    sw.set_key_info_error(error);
    sw.set_key_encrypted(encrypted);
    let index = sw.get_key_paths().iter().position(|p| p.as_str() == path);
    sw.set_key_index(index.map_or(-1, |i| i as i32));
    sw.set_key_label(index.and_then(|i| sw.get_key_labels().row_data(i)).unwrap_or_default());
}

fn key_description(k: &ssh::FoundKey) -> String {
    let comment = if k.comment.is_empty() { tr("key.no_comment") } else { k.comment.as_str() };
    let mut parts = vec![k.algorithm.clone(), comment.to_string(), k.fingerprint.clone()];
    if k.encrypted {
        parts.push(tr("key.passphrase_protected").into());
    }
    if !k.supported {
        parts.push(tr("key.unsupported_hint").into());
    }
    parts.join(" · ")
}

/// Fill the key list from `~/.ssh`, plus the chosen file when it is elsewhere.
fn scan(sw: &SettingsState) {
    let mut keys = config::ssh_dir().map(|d| ssh::scan_keys(&d)).unwrap_or_default();
    let chosen = PathBuf::from(sw.get_key_path().trim().trim_matches('"'));
    if !keys.iter().any(|k| k.path == chosen)
        && let Ok(k) = ssh::inspect_key(&chosen)
    {
        keys.push(k);
    }
    let labels: Vec<SharedString> = keys
        .iter()
        .map(|k| {
            let file = k.path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
            let mut l = format!("{file}  ({} {})", k.algorithm, k.comment);
            if !k.supported {
                l.push_str(" — ");
                l.push_str(tr("key.unsupported"));
            }
            l.into()
        })
        .collect();
    let paths: Vec<SharedString> = keys.iter().map(|k| k.path.display().to_string().into()).collect();
    sw.set_key_labels(model(labels));
    sw.set_key_paths(model(paths));
    show_key_info(sw);
}

pub fn init(ctx: &Ctx, ui: &AppWindow, s: &Settings) {
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));
    let sw = &ui.global::<SettingsState>();
    sw.set_skin(config::index_of(&config::SKINS, &s.skin));
    sw.set_appearance(config::index_of(&config::APPEARANCES, &s.appearance));
    sw.set_font(config::index_of(&config::FONTS, &s.font));
    sw.set_language(config::index_of(&config::LANGUAGES, &s.language));
    sw.set_version(include_str!("../../../agent/src/version.txt").trim().into());
    sw.set_config_path(config::path().map(|p| p.display().to_string()).unwrap_or_default().into());
    sw.set_conn_text(tr("conn.not_connected").into());
    ctx.sync_sources();
    let first = s.sources.first().map(|x| x.id.clone()).unwrap_or_default();
    ctx.select_source(&first);

    let c = ctx.clone();
    sw.on_connect(move || c.connect());
    let w = ui.as_weak();
    let t = ctx.tx.clone();
    sw.on_disconnect(move || {
        let id = w.unwrap().global::<SettingsState>().get_cur_source().to_string();
        let _ = t.send(Cmd::Disconnect(id));
    });
    let c = ctx.clone();
    sw.on_pick_source(move |id| c.select_source(&id));
    let c = ctx.clone();
    sw.on_add_source(move || c.add_source());
    let c = ctx.clone();
    sw.on_remove_source(move |id| c.remove_source(&id));
    let c = ctx.clone();
    sw.on_set_visible(move |id, v| c.set_visible(&id, v));
    let c = ctx.clone();
    sw.on_save_source(move || {
        if let Err(e) = c.save_form()
            && let Some(ui) = c.ui.upgrade()
        {
            ui.global::<SettingsState>().set_conn_text(e.into());
        }
    });
    let (c, w) = (ctx.clone(), ui.as_weak());
    sw.on_passphrase_entered(move || {
        let p = w.unwrap().global::<SettingsState>().get_passphrase().to_string();
        c.answer_passphrase(Some(p));
    });
    let c = ctx.clone();
    sw.on_passphrase_cancelled(move || c.answer_passphrase(None));
    let w = ui.as_weak();
    sw.on_rescan_keys(move || scan(&w.unwrap().global::<SettingsState>()));
    let w = ui.as_weak();
    sw.on_key_path_edited(move || show_key_info(&w.unwrap().global::<SettingsState>()));
    let (c, w) = (ctx.clone(), ui.as_weak());
    sw.on_address_edited(move || c.show_known(&w.unwrap().global::<SettingsState>()));
    let w = ui.as_weak();
    sw.on_browse_key(move || {
        let ui = w.unwrap();
        let sw = ui.global::<SettingsState>();
        let mut dialog = rfd::FileDialog::new().set_title(tr("conn.private_key"));
        if let Some(d) = config::ssh_dir().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(d);
        }
        if let Some(p) = dialog.pick_file() {
            sw.set_key_path(p.display().to_string().into());
            scan(&sw);
        }
    });
    let (c, w) = (ctx.clone(), ui.as_weak());
    sw.on_trust(move || {
        let ui = w.unwrap();
        let sw = ui.global::<SettingsState>();
        let fp = sw.get_trust_fingerprint().to_string();
        sw.set_trust_fingerprint("".into());
        // The address the key came from, as saved (not what is typed now).
        let Some(src) = c.source(&sw.get_cur_source()) else { return };
        c.prefs.borrow_mut().known_hosts.insert(src.host_id(), fp);
        c.save();
        c.show_known(&sw);
        c.connect_source(&src.id);
    });
    let (c, w) = (ctx.clone(), ui.as_weak());
    sw.on_forget_fingerprint(move || {
        let ui = w.unwrap();
        let sw = ui.global::<SettingsState>();
        if let Ok((host, port)) = Ctx::address(&sw) {
            c.prefs.borrow_mut().known_hosts.remove(&config::host_id(&host, port));
            c.save();
        }
        c.show_known(&sw);
    });

    let (t, w) = (ctx.tx.clone(), ui.as_weak());
    sw.on_refresh_core_jars(move || {
        let _ = t.send(Cmd::CoreJars);
        // The download list is loaded the first time the page is shown.
        let ui = w.unwrap();
        let sw = ui.global::<SettingsState>();
        if sw.get_dl_versions().row_count() == 0 {
            let _ = t.send(Cmd::CoreVersions(PROJECTS[sw.get_dl_project().clamp(0, 2) as usize].into(), sw.get_dl_unstable()));
        }
    });
    let t = ctx.tx.clone();
    sw.on_load_versions(move |project, unstable| {
        let _ = t.send(Cmd::CoreVersions(PROJECTS[project.clamp(0, 2) as usize].into(), unstable));
    });
    let t = ctx.tx.clone();
    sw.on_download_core(move |project, version, unstable, name| {
        let _ = t.send(Cmd::CoreDownload(PROJECTS[project.clamp(0, 2) as usize].into(), version.to_string(), unstable, name.to_string()));
    });
    let (t, w) = (ctx.tx.clone(), ui.as_weak());
    sw.on_upload_core_jar(move |name| {
        let ui = w.unwrap();
        let sw = ui.global::<SettingsState>();
        #[cfg(feature = "capture")]
        let picked = std::env::var_os("ALIGN_GUI_CAPTURE_CORE").map(std::path::PathBuf::from);
        #[cfg(not(feature = "capture"))]
        let picked = rfd::FileDialog::new()
            .set_title(tr("core.upload_dialog"))
            .add_filter("Server jar (.jar)", &["jar"])
            .pick_file();
        let Some(path) = picked else { return };
        let mut name = name.trim().to_string();
        if name.is_empty() {
            name = crate::ui::view::jar_name_from_file(&path.file_name().unwrap_or_default().to_string_lossy());
        }
        sw.set_new_core_name(name.clone().into());
        let _ = t.send(Cmd::CoreJarUpload(path, name));
    });
    let t = ctx.tx.clone();
    sw.on_delete_core_jar(move |name| {
        let _ = t.send(Cmd::CoreJarDelete(name.to_string()));
    });

    let (c, w) = (ctx.clone(), ui.as_weak());
    sw.on_prefs_changed(move || {
        let Some(ui) = w.upgrade() else { return };
        let sw = ui.global::<SettingsState>();
        let language_changed = {
            let mut s = c.prefs.borrow_mut();
            s.skin = config::code_at(&config::SKINS, sw.get_skin()).into();
            s.appearance = config::code_at(&config::APPEARANCES, sw.get_appearance()).into();
            s.font = config::code_at(&config::FONTS, sw.get_font()).into();
            let language = config::code_at(&config::LANGUAGES, sw.get_language());
            let changed = s.language != language;
            s.language = language.into();
            apply_theme(&ui, &s);
            changed
        };
        if language_changed {
            apply_language(&ui, &c.prefs.borrow().language);
            // Texts made in Rust: key facts here, the rest from the worker.
            show_key_info(&sw);
            crate::ui::view::retranslate_props(&ui.get_props());
            let _ = c.tx.send(Cmd::Repaint);
        }
        c.save();
    });
}
