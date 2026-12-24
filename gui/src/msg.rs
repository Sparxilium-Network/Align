//! Messages between the window and the worker, and how instances are named in them.

use std::path::PathBuf;

use serde_json::Value;
use tokio::sync::mpsc;

use crate::{
    ssh::{Client, ConnectError},
    worker::{
        market::{MarketCmd, MarketEvent},
        plugins::Ready,
        settings::SetupCmd,
        snapshots::SnapCmd,
    },
};

/// Where the worker's background calls send their results.
pub type Events = mpsc::UnboundedSender<Event>;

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
    /// Upload jars for the instance; asks before any of them replaces an installed one.
    PluginUpload(String, Vec<PathBuf>),
    /// The answer to that question: "all" | "new" | "cancel"
    PluginDecide(String),
    /// Plugins from the sites, and turning plugins on and off.
    Market(MarketCmd),
    /// instance, "remove" | "rollback", plugin
    PluginOp(String, String, String),
    /// instance, folder
    FilesLoad(String, String),
    /// instance, path
    FileOpen(String, String),
    /// instance, path, content
    FileSave(String, String, String),
    Snap(SnapCmd),
    Setup(SetupCmd),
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

/// What a source answered to a status read.
pub struct Polled {
    /// The connection is gone.
    pub closed: bool,
    /// Add a chart point.
    pub sample: bool,
    pub list: Result<Value, String>,
    pub stats: Result<Value, String>,
}

/// Instance events carry the instance key; source events the source id.
pub enum Event {
    /// source, attempt, host, result
    Connected(String, u64, String, Box<Result<Client, ConnectError>>),
    /// source, attempt, list and stats
    Polled(String, u64, Polled),
    /// instance, log, plugins
    LogPolled(String, Result<String, String>, Result<Value, String>),
    /// instance, what happened
    ActionDone(String, String),
    /// Instance, command id, result.
    ConsoleDone(String, u64, Result<String, String>),
    /// instance, the uploaded jars
    PluginsUploaded(String, Result<Vec<Ready>, String>),
    PluginDone(Result<String, String>),
    Market(MarketEvent),
    /// instance, plugin_snapshot_list reply
    Snaps(String, Result<Value, String>),
    /// instance, instance_jars reply
    Jars(String, Result<Value, String>),
    SetupSaved(String, Result<String, String>),
    /// instance, what a snapshot command did
    SnapDone(String, Result<String, String>),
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
pub fn split_key(key: &str) -> (&str, &str) {
    key.split_once('/').unwrap_or(("", key))
}

pub fn key_of(source: &str, name: &str) -> String {
    format!("{source}/{name}")
}
