//! What the worker knows: the sources, the selected instance and one part per tab or dialog.
//! `Option` fields are pushed to the window once, so it keeps what the user typed until
//! something new arrives.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

use crate::{
    CoreJarRow, FileRow, LogLine,
    market::{Fit, api::{Project, Release, TargetEnvironment}, images::Pixels, links::Links, plan::{Choice, Plan}},
    msg::split_key,
    ssh::{Client, Handle},
    text::i18n::{tr, trf},
    ui::view,
    worker::plugins::Ready,
};

/// Chart points kept per instance (6 minutes at the worker's poll interval).
const HISTORY: usize = 120;
/// Command result lines kept per instance.
const TRANSCRIPT_MAX: usize = 500;

#[derive(Default)]
pub struct Hist {
    pub cpu: VecDeque<f64>,
    pub rss: VecDeque<f64>,
    pub players: VecDeque<f64>,
}

impl Hist {
    pub fn push(&mut self, cpu: f64, rss: f64, players: f64) {
        for (q, v) in [(&mut self.cpu, cpu), (&mut self.rss, rss), (&mut self.players, players)] {
            if q.len() >= HISTORY {
                q.pop_front();
            }
            q.push_back(v);
        }
    }
}

#[derive(Default, Clone)]
pub enum Conn {
    #[default]
    Idle,
    Connecting(String),
    Connected {
        host: String,
        identity: String,
        /// Of the agent.
        version: String,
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

    pub fn text(&self) -> String {
        match self {
            Conn::Idle => tr("conn.not_connected").into(),
            Conn::Connecting(h) => trf("conn.connecting", &[("host", h)]),
            Conn::Connected { host, identity, version } => {
                trf("conn.connected_as", &[("host", host), ("version", version), ("agent", identity)])
            },
            Conn::Failed(t) => t.clone(),
        }
    }
}

/// One configured source and its connection.
#[derive(Default)]
pub struct Src {
    pub id: String,
    pub name: String,
    pub address: String,
    pub visible: bool,
    pub client: Option<Client>,
    pub handle: Option<Handle>,
    pub conn: Conn,
    /// Counts connection attempts; a late result of an older attempt is dropped.
    pub attempt: u64,
    /// Its list and stats are being read.
    pub polling: bool,
    /// Something changed meanwhile: read them once more.
    pub poll_again: bool,
    pub list: Vec<Value>,
    pub stats: Value,
    pub hist: HashMap<String, Hist>,
}

#[derive(Default)]
pub struct Core {
    pub rows: Option<Vec<CoreJarRow>>,
    /// Versions to offer for a download and a hint for each; pushed once.
    pub versions: Option<(Vec<String>, Vec<String>)>,
    pub busy: bool,
    pub message: String,
    pub error: bool,
}

#[derive(Default)]
pub struct CreateState {
    pub busy: bool,
    pub error: String,
    /// Created: close the dialog and select this key.
    pub done: Option<String>,
    /// The source chosen in the dialog and its core jars.
    pub source: String,
    pub cores: Vec<String>,
}

#[derive(Default)]
pub struct PropsState {
    /// instance, properties_get reply; pushed once
    pub loaded: Option<(String, Value)>,
    pub saved: bool,
    pub busy: bool,
    /// a reload after a save is running: keep the save's note
    pub reloading: bool,
    pub note: String,
    pub error: bool,
}

/// The Files tab: the list and the open file. `Option` fields are pushed once, so the
/// window keeps what the user typed until something new arrives.
#[derive(Default)]
pub struct Files {
    /// instance, folder, rows, note
    pub list: Option<(String, String, Vec<FileRow>, String)>,
    /// path, content
    pub open: Option<(String, String)>,
    /// The editor content was saved.
    pub saved: bool,
    pub busy: bool,
    pub note: String,
    pub note_error: bool,
}

/// The log of the selected instance and the commands sent to it.
#[derive(Default)]
pub struct Console {
    pub logs: Vec<LogLine>,
    /// Counts changes of the log or the commands.
    pub serial: i32,
    /// `serial` of the log last sent to the window.
    pub shown: i32,
    /// Console commands sent per instance, shown inside the log.
    pub transcripts: HashMap<String, Vec<view::CmdBlock>>,
    pub next_cmd: u64,
    /// The window uses the dark palette (console colors are made readable on it).
    pub dark: bool,
}

#[derive(Default)]
pub struct Plugins {
    /// `plugin_list` of the selected instance.
    pub list: Value,
    pub busy: bool,
    /// Instance and jars that would replace installed ones, waiting for the user's answer.
    pub uploaded: Option<(String, Vec<Ready>)>,
    /// Show the question; pushed once.
    pub ask: bool,
}

/// The snapshot dialog.
#[derive(Default)]
pub struct Snaps {
    /// Instance the list is for.
    pub key: String,
    /// `plugin_snapshot_list` of it.
    pub list: Vec<Value>,
    pub busy: bool,
    pub note: String,
    pub error: bool,
    /// Something above changed since the last push.
    pub dirty: bool,
}

/// The dialog with the settings of an instance.
#[derive(Default)]
pub struct Setup {
    pub key: String,
    /// `instance_jars` of it.
    pub jars: Vec<Value>,
    /// Values for the fields; pushed once.
    pub fill: Option<crate::worker::settings::Form>,
    /// New JVM options for the field; pushed once.
    pub jvm: Option<String>,
    pub warnings: Vec<String>,
    pub busy: bool,
    pub note: String,
    pub error: bool,
    /// Saved: close the dialog; pushed once.
    pub done: bool,
    /// Something above changed since the last push.
    pub dirty: bool,
}

/// The dialog to find plugins, the plan under review and the updates found.
#[derive(Default)]
pub struct Market {
    /// Where installed jars came from.
    pub links: Links,
    /// Counts requests; a late reply to an older one is dropped.
    pub seq: u64,
    pub busy: bool,
    pub note: String,
    pub error: bool,
    /// Instance the results are for, and what it runs.
    pub key: String,
    pub target: Option<TargetEnvironment>,
    pub rows: Vec<Project>,
    pub page: u32,
    pub more: bool,
    /// Row of the open project and its versions.
    pub open: Option<(usize, Vec<Release>)>,
    pub images: HashMap<String, Pixels>,
    /// Projects of installed plugins, by site and project id; `None` = asked, no answer (yet).
    pub projects: HashMap<(String, String), Option<Project>>,
    /// Whether what the cart's plugins depend on has something for the server: site, project,
    /// server; `None` = asked, no answer (yet).
    pub fits: HashMap<(String, String, TargetEnvironment), Option<Fit>>,
    /// Instance and what will be installed there, waiting for the user's yes.
    pub plan: Option<(String, Plan)>,
    /// Show the plan; pushed once.
    pub show_plan: bool,
    /// The open project seems to be in the cart from the other site: the question, "" = none.
    pub twin: String,
    /// Plugins picked to install together, by instance key.
    pub carts: HashMap<String, Vec<Choice>>,
    /// Newer versions for the selected instance, by the installed file's SHA-512.
    pub updates: HashMap<String, Release>,
    /// Something above changed since the last push.
    pub dirty: bool,
}

impl Market {
    /// Results depend on the instance; pictures and origins do not, and every cart is kept.
    pub fn forget_instance(&mut self) {
        *self = Self {
            links: std::mem::take(&mut self.links),
            images: std::mem::take(&mut self.images),
            projects: std::mem::take(&mut self.projects),
            fits: std::mem::take(&mut self.fits),
            carts: std::mem::take(&mut self.carts),
            seq: self.seq + 1,
            dirty: true,
            ..Default::default()
        };
    }
}

/// Questions for the user about a source, shown once.
#[derive(Default)]
pub struct Prompts {
    /// Host key to confirm: (source, shown now, trusted before if it changed).
    pub trust: Option<(String, String, String)>,
    /// Show this source in the settings (its connection failed).
    pub open_settings: Option<String>,
    /// Ask for the passphrase of this source's key (true: the last one was wrong).
    pub passphrase: Option<(String, bool)>,
}

#[derive(Default)]
pub struct State {
    pub srcs: Vec<Src>,
    /// Sources folded in the instance list.
    pub collapsed: HashSet<String>,
    /// Key of the selected instance.
    pub selected: Option<String>,
    /// Clear the selection in the window (the instance was deleted).
    pub deselect: bool,
    /// The source shown on the settings page; the core jars belong to it.
    pub admin: String,
    /// Keys of instances an action (start, delete, ...) is running on, once per action.
    pub actions: Vec<String>,
    /// The log of this instance is being read.
    pub log_poll: Option<String>,
    /// Read it once more after that.
    pub log_again: bool,
    pub message: String,
    pub console: Console,
    pub plugins: Plugins,
    pub snaps: Snaps,
    pub setup: Setup,
    pub market: Market,
    pub files: Files,
    pub props: PropsState,
    pub core: Core,
    pub create: CreateState,
    pub prompts: Prompts,
}

impl State {
    pub fn src(&self, id: &str) -> Option<&Src> {
        self.srcs.iter().find(|s| s.id == id)
    }

    pub fn handle_of(&self, id: &str) -> Option<Handle> {
        self.src(id)?.handle.clone()
    }

    /// The session and instance name an instance key points at.
    pub fn target(&self, key: &str) -> Option<(Handle, String)> {
        let (src, name) = split_key(key);
        Some((self.handle_of(src)?, name.to_string()))
    }

    /// The listed instance a key points at.
    pub fn instance(&self, key: &str) -> Option<&Value> {
        let (src, name) = split_key(key);
        self.src(src)?.list.iter().find(|i| i["name"] == name)
    }

    pub fn any_connected(&self) -> bool {
        self.srcs.iter().any(|s| s.handle.is_some())
    }

    /// Results that belong to the instance shown now; a late reply for another one is dropped.
    pub fn is_selected(&self, key: &str) -> bool {
        self.selected.as_deref() == Some(key)
    }

    pub fn select(&mut self, name: String) {
        self.selected = Some(name);
        self.market.forget_instance();
        self.console.logs.clear();
        self.console.serial += 1;
        self.plugins.list = Value::Null;
        // An empty owner makes the Config files tab list again when it is shown.
        self.files = Files { list: Some(Default::default()), open: Some(Default::default()), ..Default::default() };
        self.props = PropsState { loaded: Some((String::new(), Value::Null)), ..Default::default() };
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.market.forget_instance();
        self.deselect = true;
        self.console.logs.clear();
        self.console.serial += 1;
        self.plugins.busy = false;
        self.plugins.list = Value::Null;
        self.props = PropsState { loaded: Some((String::new(), Value::Null)), ..Default::default() };
        self.files = Files { list: Some(Default::default()), open: Some(Default::default()), ..Default::default() };
    }

    /// Take a source out of the list to change it next to the rest of the state; `None` when it
    /// is not configured (any more).
    pub fn take_src(&mut self, id: &str) -> Option<(usize, Src)> {
        let i = self.srcs.iter().position(|s| s.id == id)?;
        Some((i, self.srcs.remove(i)))
    }

    /// Put a source back at its place.
    pub fn put_src(&mut self, (i, src): (usize, Src)) {
        self.srcs.insert(i.min(self.srcs.len()), src);
    }

    /// End a source's session and forget what came from it.
    pub fn drop_session(&mut self, src: &mut Src) {
        src.handle = None;
        src.polling = false;
        src.poll_again = false;
        if let Some(c) = src.client.take() {
            tokio::spawn(c.close());
        }
        src.list.clear();
        src.stats = Value::Null;
        src.hist.clear();
        let id = src.id.as_str();
        if self.selected.as_deref().is_some_and(|k| split_key(k).0 == id) {
            self.clear_selection();
        }
        if self.admin == id {
            self.core = Core { rows: Some(Vec::new()), ..Default::default() };
        }
        if self.create.source == id {
            self.create = CreateState::default();
        }
    }
}

/// Drop the oldest commands once their lines pass `TRANSCRIPT_MAX` (the newest is always kept).
pub fn trim_transcript(blocks: &mut Vec<view::CmdBlock>) {
    let mut total: usize = blocks.iter().map(|b| b.lines.len()).sum();
    while total > TRANSCRIPT_MAX && blocks.len() > 1 {
        total -= blocks.remove(0).lines.len();
    }
}
