//! Turning the agent's JSON replies into rows, facts and chart paths for the window.

use serde_json::Value;
use slint::{Color, ModelRc, SharedString, VecModel};

use crate::{
    Chart, CoreJarRow, Fact, FileRow, InstRow, LogLine, PluginRow, PropRow, SnapPick, SnapRow,
    market::api::{Release, TargetEnvironment},
    state::Hist,
    text::i18n::{tr, trf},
};

pub fn status_color(status: &str) -> Color {
    match status {
        "running" => Color::from_rgb_u8(0x3c, 0xb3, 0x71),
        "starting" | "stopping" => Color::from_rgb_u8(0xe0, 0xa0, 0x20),
        "created" => Color::from_rgb_u8(0x50, 0x90, 0xe0),
        _ => Color::from_rgb_u8(0x90, 0x90, 0x90),
    }
}

/// A source's connection: -1 not supported yet, 0 idle, 1 connecting, 2 connected, 3 failed.
pub fn conn_color(state: i32) -> Color {
    match state {
        1 => Color::from_rgb_u8(0xe0, 0xa0, 0x20),
        2 => Color::from_rgb_u8(0x3c, 0xb3, 0x71),
        3 => Color::from_rgb_u8(0xe0, 0x50, 0x50),
        _ => Color::from_rgb_u8(0xb0, 0xb0, 0xb0),
    }
}

pub fn stats_of<'a>(stats: &'a Value, name: &str) -> Option<&'a Value> {
    stats["instances"].as_array()?.iter().find(|s| s["name"] == name)
}

/// "2G" / "512M" -> MB.
pub fn memory_mb(m: &str) -> Option<f64> {
    let m = m.trim();
    let (n, unit) = m.split_at(m.len().checked_sub(1)?);
    let n: f64 = n.parse().ok()?;
    match unit {
        "G" | "g" => Some(n * 1024.0),
        "M" | "m" => Some(n),
        _ => None,
    }
}

fn fmt_mb(mb: f64) -> String {
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.0} MB") }
}

fn fmt_uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60);
    if d > 0 {
        format!("{d}d {h}h {m}m")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m {}s", secs % 60)
    }
}

/// What an instance runs, for its icon and label: "Paper", "Folia" or "Velocity", and its version.
/// The name is empty when the agent could not read the core jar.
pub fn software(i: &Value) -> (&'static str, &str) {
    let name = match i["software"].as_str() {
        Some("paper") => "Paper",
        Some("folia") => "Folia",
        Some("velocity") => "Velocity",
        _ if i["kind"] == "velocity" => "Velocity",
        _ => "",
    };
    (name, i["software_version"].as_str().unwrap_or(""))
}

/// A row of `instance_jars`: "Paper 1.21.4 · paper-1-21-4-232".
pub fn jar_choice(j: &Value) -> String {
    let name = j["core_jar"].as_str().unwrap_or("?");
    let name = match name.strip_prefix("local:") {
        Some(file) => trf("setup.local_jar", &[("file", &file)]),
        None => name.to_string(),
    };
    match software(j) {
        ("", _) => name,
        (software, version) => format!("{software} {version} · {name}"),
    }
}

/// The instances of one source, in list order.
pub fn rows(list: &[Value], stats: &Value) -> Vec<InstRow> {
    list.iter()
        .map(|i| {
            let n = i["name"].as_str().unwrap_or("").to_string();
            let s = stats_of(stats, &n);
            let status = i["status"].as_str().unwrap_or("?").to_string();
            let busy = i["busy"].as_str().map(|b| format!(" · {b}")).unwrap_or_default();
            let (software, version) = software(i);
            InstRow {
                software: software.into(),
                software_version: version.into(),
                status_color: status_color(&status),
                status: format!("{}{busy}", crate::text::i18n::status(&status)).into(),
                players: i["online_players"].as_u64().map(|p| p.to_string()).unwrap_or("-".into()).into(),
                cpu: s.and_then(|s| s["cpu_percent"].as_f64()).map(|c| format!("{c:.0}%")).unwrap_or("-".into()).into(),
                mem: s.and_then(|s| s["rss_mb"].as_f64()).map(fmt_mb).unwrap_or("-".into()).into(),
                name: n.into(),
                pending: crate::pending::count(i) as i32,
                ..Default::default()
            }
        })
        .collect()
}

pub fn host_text(stats: &Value) -> String {
    let h = &stats["host"];
    let mut parts = Vec::new();
    if let Some(c) = h["cpus"].as_u64() {
        parts.push(trf("host.cpus", &[("count", &c)]));
    }
    if let Some(l) = h["load_avg"][0].as_f64() {
        parts.push(trf("host.load", &[("load", &format!("{l:.2}"))]));
    }
    if let (Some(t), Some(a)) = (h["mem_total_mb"].as_f64(), h["mem_available_mb"].as_f64()) {
        parts.push(trf("host.memory", &[("free", &fmt_mb(a)), ("total", &fmt_mb(t))]));
    }
    if parts.is_empty() { String::new() } else { trf("host.line", &[("parts", &parts.join(" · "))]) }
}

pub fn facts(d: &Value, s: Option<&Value>) -> Vec<Fact> {
    let mut f = Vec::new();
    let mut add = |k: &'static str, v: String| {
        if !v.is_empty() {
            f.push(Fact { key: tr(k).into(), value: v.into() });
        }
    };
    let str_of = |k: &str| d[k].as_str().unwrap_or("").to_string();
    let kind = match software(d) {
        ("", _) => tr("fact.kind_server").to_string(),
        (name, version) => format!("{name} {version}").trim().to_string(),
    };
    add("fact.kind", kind);
    add("fact.core_jar", str_of("core_jar"));
    // Read from the server's own config: missing when it is not set there.
    add("fact.game_port", d["game_port"].as_u64().map(|p| p.to_string()).unwrap_or_default());
    add("fact.memory", str_of("memory"));
    add("fact.java", str_of("java"));
    add("fact.jvm_args", str_of("jvm_args"));
    let yes_no = |k: &str| tr(if d[k].as_bool() == Some(true) { "common.yes" } else { "common.no" }).to_string();
    add("fact.autostart", yes_no("autostart"));
    add("fact.imported", yes_no("imported"));
    add("fact.online_players", d["online_players"].as_u64().map(|p| p.to_string()).unwrap_or_default());
    if let Some(s) = s {
        add("fact.uptime", s["uptime_secs"].as_u64().map(fmt_uptime).unwrap_or_default());
        add("fact.pid", s["pid"].as_u64().map(|p| p.to_string()).unwrap_or_default());
        add("fact.threads", s["threads"].as_u64().map(|p| p.to_string()).unwrap_or_default());
    }
    add("fact.busy", str_of("busy"));
    add("fact.last_exit", str_of("last_exit"));
    f
}

/// Rows of the Plugins tab from `plugin_list` (installed jars and their backups).
pub fn plugin_rows(v: &Value) -> Vec<PluginRow> {
    let backups = |name: &str| {
        v["backups"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|b| b["plugin"] == name)
            .and_then(|b| b["backups"].as_array())
            .map_or(0, Vec::len)
    };
    v["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let name = p["name"].as_str().unwrap_or("?");
            let text = |v: &Value| v.as_str().unwrap_or("").to_string();
            let list = |v: &Value| {
                let all: Vec<&str> = v.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                shorten(&all.join(", "), 300)
            };
            let about = &p["about"];
            let or = |a: String, b: String| if a.is_empty() { b } else { a };
            PluginRow {
                title: or(text(&p["title"]), name.into()).into(),
                letter: name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
                has_picture: false,
                picture: Default::default(),
                description: shorten(&or(text(&p["summary"]), text(&about["description"])), 600).into(),
                authors: or(list(&about["authors"]), text(&p["author"])).into(),
                website: website(about["website"].as_str().unwrap_or("")).into(),
                page: text(&p["page"]).into(),
                depends: list(&about["depends"]).into(),
                soft_depends: list(&about["soft_depends"]).into(),
                api: text(&about["api_version"]).into(),
                size: p["size"].as_u64().map(fmt_size).unwrap_or_default().into(),
                old_agent: about.is_null(),
                name: name.into(),
                version: p["version"].as_str().unwrap_or(tr("plugins.no_version")).into(),
                file: p["file"].as_str().unwrap_or("").into(),
                backups: backups(name) as i32,
                enabled: !p["disabled"].as_bool().unwrap_or(false),
                origin: p["origin"].as_str().unwrap_or("").into(),
                update: p["update"].as_str().unwrap_or("").into(),
                sha512: p["sha512"].as_str().unwrap_or("").into(),
                tests: p["tests"].as_bool().unwrap_or(false),
            }
        })
        .collect()
}

/// The plugins of a snapshot, to choose which to restore.
pub fn snapshot_picks(snap: &Value) -> Vec<SnapPick> {
    snap["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| SnapPick {
            name: p["name"].as_str().unwrap_or("").into(),
            detail: trf("snap.pick", &[
                ("version", &p["version"].as_str().unwrap_or(tr("plugins.no_version"))),
                ("configs", &p["configs"].as_u64().unwrap_or(0)),
            ])
            .into(),
            picked: false,
        })
        .collect()
}

/// Rows of the snapshot dialog from `plugin_snapshot_list`.
pub fn snapshot_rows(list: &[Value]) -> Vec<SnapRow> {
    list.iter()
        .map(|s| {
            let when = s["created_at"]
                .as_str()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default();
            let auto = s["before"].is_string();
            let label = if auto { tr("snap.before") } else { s["label"].as_str().unwrap_or("") };
            let plugins: Vec<&str> = s["plugins"].as_array().into_iter().flatten().filter_map(|p| p["name"].as_str()).collect();
            let what = if s["whole"] == true { tr("snap.everything").to_string() } else { shorten(&plugins.join(", "), 120) };
            let counts = trf("snap.counts", &[
                ("plugins", &plugins.len()),
                ("configs", &crate::worker::snapshots::configs(s)),
                ("size", &fmt_size(s["size"].as_u64().unwrap_or(0))),
            ]);
            SnapRow {
                id: s["id"].as_str().unwrap_or("").into(),
                title: if label.is_empty() { when } else { format!("{when}  {label}") }.into(),
                detail: format!("{counts}  {what}").into(),
                auto,
            }
        })
        .collect()
}

/// One paragraph of at most `max` characters.
pub fn shorten(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max { line } else { line.chars().take(max).chain(['…']).collect() }
}

/// The address a plugin gives for itself, as HTTPS; "" when it is not a web address.
fn website(text: &str) -> String {
    let text = text.trim();
    let rest = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")).unwrap_or(text);
    crate::market::http::validate_url(&format!("https://{rest}"))
        .ok()
        .filter(|u| u.host_str().is_some_and(|h| h.contains('.')))
        .map(|u| u.to_string())
        .unwrap_or_default()
}

/// Warning for a file made for other Minecraft versions than the server's.
pub fn other_version(r: &Release, target: &TargetEnvironment) -> String {
    trf("market.other_version", &[("versions", &r.versions()), ("server", &target.minecraft_version)])
}

/// Local date of a time in epoch milliseconds.
pub fn fmt_date(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Status line after `plugin_deploy` (always without restart).
pub fn deploy_summary(name: &str, done: &[Value]) -> String {
    if done.is_empty() {
        return String::new();
    }
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    let plugins: Vec<String> = done.iter().map(|v| format!("{} {}", text(v, "plugin"), text(v, "version")).trim().to_string()).collect();
    let mut t = trf("plugins.deployed", &[("plugins", &plugins.join(", ")), ("name", &name)]);
    let replaced: Vec<&str> = done.iter().flat_map(|v| v["replaced"].as_array().into_iter().flatten()).filter_map(Value::as_str).collect();
    if !replaced.is_empty() {
        t.push(' ');
        t.push_str(&trf("plugins.replaced", &[("files", &replaced.join(", "))]));
    }
    t
}

/// Rows of the server.properties form from `properties_get`'s `settable` list. The type
/// label is `boolean`, `integer LO..HI`, `one of: a, b` or `text (...)`.
/// After a language change: the property descriptions shown in the form, in the new language.
pub fn retranslate_props(props: &ModelRc<PropRow>) {
    use slint::Model;
    for i in 0..props.row_count() {
        if let Some(mut row) = props.row_data(i)
            && let Some(desc) = crate::text::i18n::prop_desc(&row.key)
        {
            row.desc = desc.into();
            props.set_row_data(i, row);
        }
    }
}

pub fn prop_rows(v: &Value) -> Vec<PropRow> {
    v["settable"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let ty = p["type"].as_str().unwrap_or("");
            let (kind, options, hint): (i32, Vec<SharedString>, String) = if ty == "boolean" {
                (0, vec![], String::new())
            } else if let Some(list) = ty.strip_prefix("one of: ") {
                (1, list.split(", ").map(SharedString::from).collect(), String::new())
            } else if let Some(range) = ty.strip_prefix("integer ") {
                (2, vec![], range.replace("..", " – "))
            } else {
                (3, vec![], String::new())
            };
            let value = p["value"].as_str();
            let mut options = options;
            // The combo box needs its value in the list (an unset field has "").
            if kind == 1 && !options.iter().any(|o| o == value.unwrap_or("")) {
                options.insert(0, value.unwrap_or("").into());
            }
            PropRow {
                key: p["key"].as_str().unwrap_or("?").into(),
                value: value.unwrap_or("").into(),
                unset: value.is_none(),
                kind,
                options: ModelRc::from(std::rc::Rc::new(VecModel::from(options))),
                hint: hint.into(),
                new_world: p["effect"] == "new_world",
                desc: crate::text::i18n::prop_desc(p["key"].as_str().unwrap_or(""))
                    .or(p["description"].as_str())
                    .unwrap_or("")
                    .into(),
            }
        })
        .collect()
}

/// The value `properties_set` expects for an edited field.
pub fn prop_value(kind: i32, text: &str) -> Value {
    match kind {
        0 => Value::Bool(text == "true"),
        _ => Value::String(text.to_string()),
    }
}

/// Status line after `properties_set`.
pub fn props_summary(v: &Value) -> String {
    let changed = v["changed"].as_array().map_or(0, Vec::len);
    let mut t = if changed == 0 {
        tr("props.unchanged").to_string()
    } else {
        trf("props.saved", &[("count", &changed)])
    };
    if v["changed"].as_array().into_iter().flatten().any(|c| c["effect"] == "new_world") {
        t.push(' ');
        t.push_str(tr("props.new_world_note"));
    }
    t
}

pub fn core_rows(v: &Value) -> Vec<CoreJarRow> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|j| CoreJarRow {
            name: j["name"].as_str().unwrap_or("?").into(),
            label: j["original_filename"].as_str().or(j["label"].as_str()).unwrap_or("").into(),
            size: fmt_size(j["size"].as_u64().unwrap_or(0)).into(),
            imported: j["imported_at"].as_str().unwrap_or("").into(),
        })
        .collect()
}

/// A core jar name from a file name: `Folia-26.3-26.jar` -> `folia-26-3-26`.
pub fn jar_name_from_file(file: &str) -> String {
    let stem = file.strip_suffix(".jar").or(file.strip_suffix(".JAR")).unwrap_or(file);
    let mut out = String::new();
    for c in stem.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(32).collect::<String>().trim_end_matches('-').to_string()
}

/// Status line after `instance_create`.
/// Versions offered for a download (newest first; pre-releases only with `unstable`) and a
/// hint for each: the Java it needs and whether PaperMC still supports it.
pub fn core_versions(v: &Value, unstable: bool) -> (Vec<String>, Vec<String>) {
    v.as_array()
        .into_iter()
        .flatten()
        .filter(|e| unstable || e["prerelease"] != true)
        .filter(|e| e["builds"].as_u64().unwrap_or(0) > 0)
        .filter_map(|e| {
            let id = e["version"].as_str()?.to_string();
            let mut hint = e["java_minimum"].as_u64().map(|j| trf("core.hint_java", &[("java", &j)])).unwrap_or_default();
            if e["support"] == "UNSUPPORTED" {
                if !hint.is_empty() {
                    hint.push_str(" · ");
                }
                hint.push_str(tr("core.hint_unsupported"));
            }
            Some((id, hint))
        })
        .unzip()
}

/// Status line after core_jar_download.
pub fn core_download_summary(v: &Value) -> String {
    let name = v["core_jar"]["name"].as_str().unwrap_or("?");
    if v["already_present"] == true {
        return trf("core.already_present", &[("name", &name)]);
    }
    let b = &v["build"];
    trf(
        "core.downloaded",
        &[
            ("name", &name),
            ("project", &b["project"].as_str().unwrap_or("?")),
            ("version", &b["version"].as_str().unwrap_or("?")),
            ("build", &b["build"].as_u64().unwrap_or(0)),
        ],
    )
}

/// The reply of instance_create: the summary flattened in, plus the agent's `note` (port and
/// Java details).
pub fn create_summary(name: &str, v: &Value) -> String {
    let mut t = match v["game_port"].as_u64() {
        Some(port) => trf("create.done", &[("name", &name), ("port", &port)]),
        None => trf("create.done_default_port", &[("name", &name)]),
    };
    if let Some(note) = v["note"].as_str().filter(|n| !n.is_empty()) {
        t.push(' ');
        t.push_str(note);
    }
    t
}

/// `file_read` puts a note above a file with masked values; the editor shows the file without
/// it (the hint under the editor says the same). The agent also drops it on write.
pub fn strip_read_note(text: String) -> String {
    match text.split_once('\n') {
        Some((first, rest)) if first.starts_with("# [align] ") && first.contains("__ALIGN_REDACTED__") => rest.to_string(),
        _ => text,
    }
}

/// Text files the agent lets you edit (same list as the agent's file_write).
const CONFIG_EXTS: &[&str] = &[
    "yml", "yaml", "json", "json5", "properties", "toml", "conf", "hocon", "cfg", "ini", "txt", "xml", "lang", "csv",
];

pub fn is_config_file(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, x)| CONFIG_EXTS.contains(&x.to_ascii_lowercase().as_str()))
}

pub fn fmt_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

/// Editable files from a `file_list` reply: entries look like `path  (123 bytes)` for files
/// and `path/` for folders. Returns the rows and, when the listing was cut short, the
/// folders with more in them (none named by an agent before 0.1.0.30).
pub fn file_rows(v: &Value) -> (Vec<FileRow>, Option<Vec<String>>) {
    let rows = v["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let (path, rest) = e.as_str()?.rsplit_once("  (")?;
            let bytes: u64 = rest.strip_suffix(" bytes)")?.parse().ok()?;
            is_config_file(path).then(|| FileRow {
                path: path.into(),
                name: path.into(),
                size: fmt_size(bytes).into(),
                ..Default::default()
            })
        })
        .collect();
    let cut = (v["truncated"] == true).then(|| {
        let names = v["truncated_in"].as_array().into_iter().flatten().filter_map(|f| f.as_str());
        names.map(|f| if f.is_empty() { "/".into() } else { f.to_string() }).collect()
    });
    (rows, cut)
}

#[derive(Default)]
struct Folder<'a> {
    dirs: std::collections::BTreeMap<String, Folder<'a>>,
    files: Vec<(&'a str, &'a FileRow)>,
    count: usize,
}

/// Tree rows for the files below `dir`: folders first, then files, each sorted by name
/// (case-insensitive); only folders in `open` (paths relative to the instance) show what is
/// inside. A folder's size column shows how many files it holds.
pub fn file_tree(files: &[FileRow], dir: &str, open: &[String]) -> Vec<FileRow> {
    let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    let mut root = Folder::default();
    for f in files {
        let rel = f.path.strip_prefix(prefix.as_str()).unwrap_or(&f.path);
        let mut parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
        let Some(name) = parts.pop() else { continue };
        let mut node = &mut root;
        node.count += 1;
        for p in parts {
            node = node.dirs.entry(p.to_string()).or_default();
            node.count += 1;
        }
        node.files.push((name, f));
    }
    let mut out = Vec::new();
    emit(&root, &prefix, 0, open, &mut out);
    out
}

fn emit(node: &Folder, base: &str, depth: i32, open: &[String], out: &mut Vec<FileRow>) {
    let mut dirs: Vec<_> = node.dirs.iter().collect();
    dirs.sort_by_key(|(n, _)| n.to_lowercase());
    for (name, sub) in dirs {
        let path = format!("{base}{name}");
        let is_open = open.contains(&path);
        out.push(FileRow {
            path: path.as_str().into(),
            name: name.as_str().into(),
            size: trf("files.folder_count", &[("count", &sub.count.to_string())]).into(),
            depth,
            folder: true,
            open: is_open,
        });
        if is_open {
            emit(sub, &format!("{path}/"), depth + 1, open, out);
        }
    }
    let mut files = node.files.clone();
    files.sort_by_key(|(n, _)| n.to_lowercase());
    for (name, f) in files {
        out.push(FileRow { name: name.into(), depth, ..f.clone() });
    }
}

/// Folders above `path` (relative to the instance), outermost first; none when `path` is not
/// below `dir`.
pub fn ancestors(path: &str, dir: &str) -> Vec<String> {
    let rel = if dir.is_empty() {
        path
    } else {
        match path.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) {
            Some(r) => r,
            None => return Vec::new(),
        }
    };
    let parts: Vec<&str> = rel.split('/').collect();
    let base = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    (1..parts.len()).map(|i| format!("{base}{}", parts[..i].join("/"))).collect()
}

/// SVG path through `v` scaled to 0..max, newest point at the right edge of a 120 x 100 box.
pub fn path(v: &[f64], max: f64) -> String {
    if v.len() < 2 || max <= 0.0 {
        return String::new();
    }
    let x0 = 120.0 - (v.len() - 1) as f64;
    v.iter()
        .enumerate()
        .map(|(i, y)| {
            let y = 100.0 - (y / max).clamp(0.0, 1.0) * 100.0;
            format!("{} {:.1} {:.1}", if i == 0 { "M" } else { "L" }, x0 + i as f64, y)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn nice_max(m: f64, step: f64) -> f64 {
    ((m / step).ceil() * step).max(step)
}

pub fn charts(d: &Value, h: Option<&Hist>, s: Option<&Value>) -> Vec<Chart> {
    let empty = Hist::default();
    let h = h.unwrap_or(&empty);
    let v = |q: &std::collections::VecDeque<f64>| q.iter().copied().collect::<Vec<f64>>();
    let peak = |q: &[f64]| q.iter().copied().fold(0.0, f64::max);
    let (cpu, rss, players) = (v(&h.cpu), v(&h.rss), v(&h.players));
    let cur = |k: &str| s.and_then(|s| s[k].as_f64());

    let cpu_max = nice_max(peak(&cpu).max(100.0), 100.0);
    let limit = d["memory"].as_str().and_then(memory_mb).unwrap_or(0.0);
    let mem_max = nice_max(peak(&rss).max(limit * 1.3), 512.0);
    let limit_path = if limit > 0.0 {
        let y = 100.0 - limit / mem_max * 100.0;
        format!("M 0 {y:.1} L 120 {y:.1}")
    } else {
        String::new()
    };
    let players_max = nice_max(peak(&players), 5.0);

    vec![
        Chart {
            title: tr("chart.cpu").into(),
            now: cur("cpu_percent").map(|c| format!("{c:.1}%")).unwrap_or("-".into()).into(),
            path: path(&cpu, cpu_max).into(),
            limit_path: "".into(),
            top: format!("{cpu_max:.0}%").into(),
            bottom: "0".into(),
            line_color: Color::from_rgb_u8(0x40, 0x90, 0xe0),
        },
        Chart {
            title: tr("chart.memory").into(),
            now: cur("rss_mb").map(fmt_mb).unwrap_or("-".into()).into(),
            path: path(&rss, mem_max).into(),
            limit_path: limit_path.into(),
            top: fmt_mb(mem_max).into(),
            bottom: "0".into(),
            line_color: Color::from_rgb_u8(0x9a, 0x60, 0xd0),
        },
        Chart {
            title: tr("chart.players").into(),
            now: d["online_players"].as_u64().map(|p| p.to_string()).unwrap_or("-".into()).into(),
            path: path(&players, players_max).into(),
            limit_path: "".into(),
            top: format!("{players_max:.0}").into(),
            bottom: "0".into(),
            line_color: Color::from_rgb_u8(0xe0, 0x90, 0x30),
        },
    ]
}

/// Log text from logs_tail -> colored lines. A stack trace keeps the level of its entry.
pub fn log_lines(text: &str) -> Vec<LogLine> {
    let mut level = 0;
    text.lines()
        .enumerate()
        // The header naming where the lines come from (the log file, or the console output).
        .filter(|(i, l)| !(l.starts_with("# logs/latest.log:") || (*i == 0 && l.starts_with("# "))))
        .map(|(_, l)| (l, crate::text::ansi::strip(l)))
        .map(|(l, p)| {
            if p.starts_with('[') {
                level = if p.contains("ERROR]") || p.contains("FATAL]") {
                    2
                } else if p.contains("WARN]") {
                    1
                } else {
                    0
                };
            }
            LogLine { text: l.into(), level }
        })
        .collect()
}

/// A console command sent from the window, shown inside the log.
#[derive(Clone)]
pub struct CmdBlock {
    pub id: u64,
    /// Text of the log line that was last when the command was sent (None: the log was empty).
    pub anchor: Option<String>,
    /// The echoed command, then its result.
    pub lines: Vec<LogLine>,
}

/// The server log with each command block placed after its anchor line. A block whose anchor
/// is no longer in the log tail (or was empty) is older than every line shown, so it goes on top.
pub fn merge_log(logs: &[LogLine], blocks: &[CmdBlock]) -> Vec<LogLine> {
    // position = number of log lines before the block
    let mut placed: Vec<(usize, &CmdBlock)> = blocks
        .iter()
        .map(|b| {
            let at = b.anchor.as_deref().and_then(|a| logs.iter().rposition(|l| l.text.as_str() == a)).map_or(0, |i| i + 1);
            (at, b)
        })
        .collect();
    placed.sort_by_key(|(at, _)| *at);
    let mut out = Vec::with_capacity(logs.len() + placed.iter().map(|(_, b)| b.lines.len()).sum::<usize>());
    let mut next = placed.into_iter().peekable();
    for i in 0..=logs.len() {
        while let Some((_, b)) = next.next_if(|(at, _)| *at == i) {
            out.extend(b.lines.iter().cloned());
        }
        if let Some(l) = logs.get(i) {
            out.push(l.clone());
        }
    }
    out
}

/// Color of a log line level (1 warning, 2 error, 3 command echo); None = default text color.
fn level_color(level: i32) -> Option<&'static str> {
    match level {
        1 => Some("#d09020"),
        2 => Some("#e05050"),
        3 => Some("#4090e0"),
        _ => None,
    }
}

/// One log line as markdown text that shows exactly as written: ASCII punctuation is
/// backslash-escaped (no emphasis, links, HTML or entities), leading spaces and tabs become
/// no-break spaces (markdown would drop them), and an empty line becomes one no-break space.
fn escape_markdown(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    escape_markdown_into(line, &mut true, &mut out);
    if out.is_empty() {
        out.push('\u{a0}');
    }
    out
}

/// Appends `part` of a line escaped as in [`escape_markdown`]; `leading` is true while only
/// spaces and tabs have been seen on the line so far.
pub fn escape_markdown_into(part: &str, leading: &mut bool, out: &mut String) {
    for ch in part.chars() {
        if *leading && (ch == ' ' || ch == '\t') {
            out.push_str(if ch == '\t' { "\u{a0}\u{a0}\u{a0}\u{a0}" } else { "\u{a0}" });
            continue;
        }
        *leading = false;
        if ch.is_ascii_punctuation() {
            out.push('\\');
        }
        if !ch.is_control() {
            out.push(ch);
        }
    }
}

/// The log as markdown for a `StyledText`: one paragraph per line, colored by level, and by
/// the line's own console colors (ANSI or `§` codes) where it has them, made readable on the
/// dark or light palette.
pub fn log_markdown(lines: &[LogLine], dark: bool) -> String {
    lines
        .iter()
        .map(|l| {
            let level = level_color(l.level);
            if !crate::text::ansi::has_codes(&l.text) {
                let text = escape_markdown(&l.text);
                return match level {
                    Some(c) => format!("<font color=\"{c}\">{text}</font>"),
                    None => text,
                };
            }
            let mut out = String::new();
            let mut leading = true;
            for (style, part) in crate::text::ansi::runs(&l.text) {
                let mut text = String::new();
                escape_markdown_into(&part, &mut leading, &mut text);
                if text.is_empty() {
                    continue;
                }
                let color = style.color.map(|c| crate::text::ansi::readable(c, dark));
                let text = if style.underline { format!("<u>{text}</u>") } else { text };
                match color.as_deref().or(level) {
                    Some(c) => out.push_str(&format!("<font color=\"{c}\">{text}</font>")),
                    None => out.push_str(&text),
                }
            }
            if out.is_empty() {
                out.push('\u{a0}');
            }
            out
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The verb of an action ("start", "stop", "restart") in the window's language.
pub fn action_word(action: &str) -> &'static str {
    match action {
        "start" => tr("action.start"),
        "stop" => tr("action.stop"),
        "force-stop" => tr("action.force_stop"),
        "restart" => tr("action.restart"),
        _ => "?",
    }
}

pub fn action_summary(action: &str, name: &str, r: Result<String, String>) -> String {
    let failed = |why: &str| trf("action.failed", &[("action", &action_word(action)), ("name", &name), ("error", &why)]);
    let t = match r {
        Err(e) => return failed(e.lines().next().unwrap_or("")),
        Ok(t) => t,
    };
    let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
    let boot = if action == "restart" { &v["boot"] } else { &v };
    let secs = |x: &Value| format!("{:.1}", x["seconds"].as_f64().unwrap_or(0.0));
    match action {
        "stop" | "force-stop" if v["forced_kill"] == true => trf("action.stopped_forced", &[("name", &name), ("seconds", &secs(&v))]),
        "stop" | "force-stop" => trf("action.stopped", &[("name", &name), ("seconds", &secs(&v))]),
        _ if boot["ok"] == true => trf(
            if action == "restart" {
                "action.restarted"
            } else {
                "action.started"
            },
            &[
                ("name", &name),
                ("seconds", &secs(boot)),
                ("errors", &boot["error_count"].as_u64().unwrap_or(0)),
                ("warnings", &boot["warning_count"].as_u64().unwrap_or(0)),
            ],
        ),
        _ => failed(boot["failure"].as_str().unwrap_or(tr("action.see_log"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ln(t: &str) -> LogLine {
        LogLine { text: t.into(), level: 0 }
    }
    fn texts(v: &[LogLine]) -> Vec<String> {
        v.iter().map(|l| l.text.to_string()).collect()
    }

    #[test]
    fn command_output_goes_after_its_anchor() {
        let logs = [ln("a"), ln("b"), ln("c")];
        let blocks = [
            CmdBlock { id: 1, anchor: Some("b".into()), lines: vec![ln("> list"), ln("0 players")] },
            CmdBlock { id: 2, anchor: Some("gone".into()), lines: vec![ln("> old")] },
            CmdBlock { id: 3, anchor: Some("c".into()), lines: vec![ln("> tps")] },
            CmdBlock { id: 4, anchor: Some("c".into()), lines: vec![ln("> next")] },
        ];
        assert_eq!(texts(&merge_log(&logs, &blocks)), ["> old", "a", "b", "> list", "0 players", "c", "> tps", "> next"]);
        assert_eq!(texts(&merge_log(&[], &blocks[..1])), ["> list", "0 players"]);
    }

    #[test]
    fn log_markdown_keeps_text_as_written() {
        let plain = |t: &str| slint::StyledText::from_plain_text(t);
        let md = |t: &str| slint::StyledText::from_markdown(&escape_markdown(t)).expect("parses");
        let tricky = "[12:00] *a* _b_ <b>c</b> &amp; [d](e) `f` # g 1. h \\ ~~i~~ ---";
        assert_eq!(md(tricky), plain(tricky));
        assert_eq!(md("- 1. ==="), plain("- 1. ==="));
        assert_eq!(md("\tat x.Y(Z.java:1)"), plain("\u{a0}\u{a0}\u{a0}\u{a0}at x.Y(Z.java:1)"));
        assert_eq!(md(""), plain("\u{a0}"));
        let lines = [
            LogLine { text: "warn".into(), level: 1 },
            LogLine { text: "plain".into(), level: 0 },
            LogLine { text: "> list".into(), level: 3 },
        ];
        let all = log_markdown(&lines, true);
        assert_eq!(all, "<font color=\"#d09020\">warn</font>\n\nplain\n\n<font color=\"#4090e0\">\\> list</font>");
        assert!(slint::StyledText::from_markdown(&all).is_ok());
    }

    #[test]
    fn console_colors() {
        // Paper's console with ANSI on: the level check sees the text without codes.
        let text = "# console output (colors)\n\x1b[33m[12:00:00 WARN]: \x1b[0mslow\n  at x\n[12:00:01 INFO]: §aThere are §c0§a of 20\n\x1b[2m[12:00:02 INFO]: dim\x1b[0m";
        let lines = log_lines(text);
        assert_eq!(lines.len(), 4);
        assert_eq!((lines[0].level, lines[1].level, lines[2].level, lines[3].level), (1, 1, 0, 0));
        let md = log_markdown(&lines, true);
        let st = slint::StyledText::from_markdown(&md).expect("parses");
        let shown = format!("{st:?}");
        for want in ["\"[12:00:00 WARN]: slow\"", "\"\\u{a0}\\u{a0}at x\"", "\"[12:00:01 INFO]: There are 0 of 20\""] {
            assert!(shown.contains(want), "{want} in {shown}");
        }
        assert!(md.contains("#55ff55") && md.contains("#ff5555"), "{md}");
        // As Paper prints on Linux: the level color's reset (`ESC[m`) starts the next line.
        let text = "# console: showing 3 of 3 matching entries\n\x1b[33;1m[21:21:55 WARN]: careful\n\x1b[m\x1b[31;1m[21:21:56 ERROR]: broken\n\x1b[m[21:21:57 INFO]: \x1b[38;5;9mred\x1b[m fine";
        let lines = log_lines(text);
        assert_eq!(lines.iter().map(|l| l.level).collect::<Vec<_>>(), [1, 2, 0]);
        let md = log_markdown(&lines, true);
        assert!(md.starts_with("<font color=\"#ffff55\">\\[21\\:21\\:55 WARN\\]\\: careful</font>\n\n<font color=\"#ff5555\">"), "{md}");
        assert!(md.ends_with("INFO\\]\\: <font color=\"#ff5555\">red</font> fine"), "{md}");
        // A line made only of codes still takes up a line; § punctuation is escaped.
        assert_eq!(log_markdown(&[LogLine { text: "\x1b[0m".into(), level: 0 }], false), "\u{a0}");
        assert!(slint::StyledText::from_markdown(&log_markdown(&[LogLine { text: "§a*x*<b>§n[u]".into(), level: 2 }], false)).is_ok());
    }

    #[test]
    fn plugin_rows_count_backups() {
        let v = json!({
            "installed": [{"name": "LuckPerms", "version": "5.4", "file": "LuckPerms.jar"}, {"name": "X", "file": "x.jar"}],
            "backups": [{"plugin": "LuckPerms", "backups": ["a.jar", "b.jar"]}, {"plugin": "X", "backups": []}],
        });
        let r = plugin_rows(&v);
        assert_eq!((r[0].name.as_str(), r[0].backups), ("LuckPerms", 2));
        assert_eq!(r[1].backups, 0);
        assert_eq!(r[1].version.as_str(), "(no version)");
    }

    #[test]
    fn plugin_rows_describe_the_plugin() {
        let v = json!({"installed": [
            {"name": "A", "file": "a.jar", "size": 2048, "summary": "From the site", "author": "Owner", "page": "https://modrinth.com/plugin/a",
             "about": {"description": "From the jar", "authors": ["X", "Y"], "website": "http://a.example/x", "depends": ["Vault"], "soft_depends": [], "api_version": "1.20"}},
            {"name": "b", "file": "b.jar", "about": {"description": "From\nthe jar", "website": "file:///c:/x"}},
            {"name": "C", "file": "c.jar"},
        ]});
        let r = plugin_rows(&v);
        assert_eq!((r[0].description.as_str(), r[0].authors.as_str(), r[0].website.as_str()), ("From the site", "X, Y", "https://a.example/x"));
        assert_eq!((r[0].depends.as_str(), r[0].size.as_str(), r[0].old_agent), ("Vault", "2.0 KB", false));
        assert_eq!((r[1].description.as_str(), r[1].website.as_str(), r[1].letter.as_str()), ("From the jar", "", "B"));
        assert!(r[2].old_agent);
        assert_eq!(website("user:pw@a.example"), "");
        assert_eq!(shorten("abcdef", 3), "abc…");
    }

    #[test]
    fn prop_rows_from_types() {
        let v = json!({"settable": [
            {"key": "pvp", "value": "true", "type": "boolean", "effect": "restart", "description": "d"},
            {"key": "difficulty", "value": "peaceful", "type": "one of: peaceful, easy, normal, hard", "effect": "new_world", "description": "d"},
            {"key": "view-distance", "value": null, "type": "integer 3..32", "effect": "restart", "description": "d"},
            {"key": "motd", "value": "hi", "type": "text (single line, max 512 chars)", "effect": "restart", "description": "d"},
        ]});
        let r = prop_rows(&v);
        assert_eq!(r.iter().map(|p| p.kind).collect::<Vec<_>>(), [0, 1, 2, 3]);
        use slint::Model;
        assert_eq!(r[1].options.row_count(), 4);
        assert!(r[1].new_world && !r[0].new_world);
        assert!(r[2].unset);
        assert_eq!(r[2].hint.as_str(), "3 – 32");
        assert_eq!(prop_value(0, "true"), json!(true));
        assert_eq!(prop_value(2, "12"), json!("12"));
    }

    #[test]
    fn jar_names() {
        assert_eq!(jar_name_from_file("Folia-26.3-26.jar"), "folia-26-3-26");
        assert_eq!(jar_name_from_file("velocity 4.3.1 (45).jar"), "velocity-4-3-1-45");
        assert_eq!(jar_name_from_file("-x-.jar"), "x");
    }

    #[test]
    fn create_summary_with_and_without_port() {
        let t = create_summary("a", &json!({"game_port": 25566, "note": "server.properties starts with server-port=25566."}));
        assert!(t.contains("25566") && t.ends_with("server-port=25566."), "{t}");
        let t = create_summary("a", &json!({"game_port": null, "note": ""}));
        assert!(!t.contains("null") && t.contains('a'), "{t}");
    }

    #[test]
    fn read_note_stripped() {
        let t = "# [align] 1 sensitive value(s) shown as __ALIGN_REDACTED__. Leave ...\na: 1\n";
        assert_eq!(strip_read_note(t.into()), "a: 1\n");
        assert_eq!(strip_read_note("# [align] mine\na: 1\n".into()), "# [align] mine\na: 1\n");
    }

    #[test]
    fn file_rows_keep_editable_files() {
        let v = json!({"path": "", "truncated": true, "entries": [
            "plugins/",
            "plugins/LuckPerms/  ",
            "plugins/LuckPerms/config.yml  (2048 bytes)",
            "plugins/LuckPerms.jar  (100 bytes)",
            "world/  (not expanded)",
            "server.properties  (900 bytes)",
            "weird name (1).yml  (5 bytes)",
        ]});
        let (rows, cut) = file_rows(&v);
        let paths: Vec<_> = rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, ["plugins/LuckPerms/config.yml", "server.properties", "weird name (1).yml"]);
        assert_eq!(rows[0].size.as_str(), "2.0 KB");
        assert_eq!(cut, Some(vec![]));
        let v = json!({"truncated": true, "truncated_in": ["", "a/b"], "entries": []});
        assert_eq!(file_rows(&v).1, Some(vec!["/".to_string(), "a/b".into()]));
        assert_eq!(file_rows(&json!({"truncated": false, "entries": []})).1, None);
    }

    #[test]
    fn file_tree_folds_folders() {
        let f = |p: &str| FileRow { path: p.into(), name: p.into(), size: "1 B".into(), ..Default::default() };
        let files = [
            f("plugins/luckperms/translations/en.yml"),
            f("plugins/luckperms/config.yml"),
            f("plugins/Essentials/config.yml"),
            f("lang/messages_zh.properties"),
            f("lang/messages_en.properties"),
            f("server.properties"),
        ];
        let show = |rows: Vec<FileRow>| rows.iter().map(|r| format!("{}{}{}", " ".repeat(r.depth as usize), r.name, if r.folder { "/" } else { "" })).collect::<Vec<_>>();
        assert_eq!(show(file_tree(&files, "", &[])), ["lang/", "plugins/", "server.properties"]);
        let open = ["plugins".to_string(), "plugins/luckperms".to_string(), "lang".to_string()];
        assert_eq!(
            show(file_tree(&files, "", &open)),
            ["lang/", " messages_en.properties", " messages_zh.properties", "plugins/", " Essentials/", " luckperms/", "  translations/", "  config.yml", "server.properties"]
        );
        let rows = file_tree(&files, "", &open);
        assert_eq!((rows[3].path.as_str(), rows[3].open), ("plugins", true));
        assert_eq!(rows[7].path.as_str(), "plugins/luckperms/config.yml");
        // Listed below a folder: paths stay relative to the instance.
        let rows = file_tree(&files[..3], "plugins", &["plugins/luckperms".into()]);
        assert_eq!(show(rows.clone()), ["Essentials/", "luckperms/", " translations/", " config.yml"]);
        assert_eq!(rows[2].path.as_str(), "plugins/luckperms/translations");
        assert_eq!(ancestors("plugins/a/b/c.yml", "plugins"), ["plugins/a", "plugins/a/b"]);
        assert_eq!(ancestors("lang/x.properties", ""), ["lang"]);
        assert!(ancestors("lang/x.properties", "plugins").is_empty());
    }

    #[test]
    fn memory_units() {
        assert_eq!(memory_mb("2G"), Some(2048.0));
        assert_eq!(memory_mb("512M"), Some(512.0));
        assert_eq!(memory_mb(""), None);
    }

    #[test]
    fn path_scales_and_right_aligns() {
        assert_eq!(path(&[0.0], 10.0), "");
        assert_eq!(path(&[0.0, 10.0], 10.0), "M 119.0 100.0 L 120.0 0.0");
    }

    #[test]
    fn rows_are_flat() {
        let list = json!([
            {"name": "a", "kind": "server", "status": "stopped"},
            {"name": "proxy", "kind": "velocity", "software": "velocity", "software_version": "4.4.1", "status": "running", "online_players": 3},
        ]);
        let r = rows(list.as_array().unwrap(), &Value::Null);
        let names: Vec<_> = r.iter().map(|r| r.name.to_string()).collect();
        assert_eq!(names, ["a", "proxy"]);
        assert_eq!(r[0].software, "", "unknown jar: no label");
        assert_eq!((r[1].software.as_str(), r[1].software_version.as_str()), ("Velocity", "4.4.1"));
        assert_eq!(software(&json!({"kind": "server", "software": "folia"})).0, "Folia");
        assert_eq!((r[0].players.as_str(), r[1].players.as_str()), ("-", "3"));
    }

    #[test]
    fn log_levels_carry_to_stack_lines() {
        let l = log_lines("# logs/latest.log: showing 2 of 2\n[12:00:00 WARN]: w\n[12:00:01 ERROR]: e\n\tat x.y\n[12:00:02 INFO]: i");
        let lv: Vec<_> = l.iter().map(|l| l.level).collect();
        assert_eq!(lv, [1, 2, 2, 0]);
    }
}
