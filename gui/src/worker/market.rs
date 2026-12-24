//! Plugins from Modrinth and Hangar: finding, installing, updating, exporting. The sites are read
//! and files fetched on this computer; the jars reach the agent like an uploaded plugin.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{
    market::{self, Installed, Origins, Updates, api::{ApiResult, Channel, Project, Release, SearchRequest, TargetEnvironment}, download, export, images, links::Link, plan::{self, Choice, Item, Plan}},
    msg::{Cmd, Event, Events, split_key},
    ssh::Handle,
    state::State,
    text::i18n::{tr, trf},
    worker::cart::{self, CartCmd},
};

const PAGE: u32 = 20;
/// Thumbnails kept in memory.
const IMAGES_MAX: usize = 400;
/// Files per request to the agent (its own limit).
const EXPORT_CHUNK: usize = 100;

pub enum MarketCmd {
    /// instance, site, words or a project address, page, include test versions, include files for
    /// other Minecraft versions
    Search(String, String, String, u32, bool, bool),
    /// row of the results
    Open(usize),
    Cart(CartCmd),
    /// instance
    CheckUpdates(String),
    /// instance, the installed file's SHA-512 (empty = every update found)
    ReviewUpdates(String, String),
    /// Carry out the plan shown.
    Apply,
    /// instance
    Identify(String),
    /// instance, plugin, on
    SetEnabled(String, String, bool),
    /// The installed file's SHA-512: updates of its project may be beta or alpha versions.
    SetTests(String, String, bool),
    /// Ask again for the project of the installed file with this SHA-512 if the site did not answer.
    Details(String),
    /// instance, script instead of a ZIP, destination
    Export(String, bool, PathBuf),
}

/// Search results: the projects, whether there are more, and a project to open right away.
pub type Found = (Vec<Project>, bool, Option<Vec<Release>>);

/// The number is the request's; a reply to an older one is dropped.
pub enum MarketEvent {
    Found(u64, ApiResult<Found>),
    Releases(u64, usize, ApiResult<Vec<Release>>),
    /// instance, plan, whether it came from the cart
    Plan(u64, String, Plan, bool),
    Image(String, images::Pixels),
    /// site and project id of an installed plugin
    Project((String, String), Option<Project>),
    /// site, project id and server
    Fit((String, String, TargetEnvironment), Option<market::Fit>),
    Updates(String, Updates),
    Identified(String, Origins),
    Progress(String),
    /// instance, origins of what was installed, and how it went
    Applied(String, Vec<(String, Link)>, Result<String, String>),
}

pub fn command(st: &mut State, ev: &Events, cmd: MarketCmd) {
    match cmd {
        MarketCmd::Search(key, site, query, page, tests, any) => {
            let target = target(st, &key, tests).map(|t| t.with_any_version(any));
            search(st, ev, key, site, query, page, target);
        },
        MarketCmd::Open(i) => open(st, ev, i),
        MarketCmd::Cart(c) => cart::command(st, ev, c),
        MarketCmd::CheckUpdates(key) => check_updates(st, ev, key, ""),
        MarketCmd::ReviewUpdates(key, sha512) => review_updates(st, ev, key, &sha512),
        MarketCmd::Apply => apply(st, ev),
        MarketCmd::Identify(key) => identify(st, ev, key),
        MarketCmd::SetEnabled(key, plugin, on) => set_enabled(st, ev, key, plugin, on),
        MarketCmd::SetTests(key, sha512, on) => set_tests(st, ev, key, &sha512, on),
        MarketCmd::Details(sha512) => {
            if let Some(l) = st.market.links.get(&sha512) {
                let id = (l.provider.clone(), l.project.clone());
                if st.market.projects.get(&id).is_some_and(Option::is_none) {
                    st.market.projects.remove(&id);
                }
            }
        }
        MarketCmd::Export(key, script, dest) => export(st, ev, key, script, dest),
    }
}

/// These change nothing on the servers, so the worker need not read them again.
pub fn quick(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::Market(c) if !matches!(c, MarketCmd::SetEnabled(..)))
}

pub fn quick_event(ev: &Event) -> bool {
    matches!(ev, Event::Market(e) if !matches!(e, MarketEvent::Applied(..)))
}

/// Send the result of blocking work on its own thread.
pub fn spawn(ev: &Events, work: impl FnOnce() -> MarketEvent + Send + 'static) {
    let ev = ev.clone();
    tokio::task::spawn_blocking(move || {
        let _ = ev.send(Event::Market(work()));
    });
}

/// What the instance runs, or a message that its core is not recognized.
pub fn target(st: &State, key: &str, tests: bool) -> Result<TargetEnvironment, String> {
    st.instance(key).and_then(|i| market::target(i, tests)).ok_or_else(|| tr("market.unknown_core").into())
}

/// The selected instance's plugins. `Err` when its agent is too old to send checksums.
fn installed(st: &State) -> Result<Vec<Installed>, String> {
    let list = market::installed(&st.plugins.list, &st.market.links);
    if list.iter().any(|p| p.sha512.is_empty()) { Err(tr("market.old_agent").into()) } else { Ok(list) }
}

fn failures(list: &[(String, String)]) -> String {
    list.iter().map(|(n, e)| format!("{n}: {e}")).collect::<Vec<_>>().join("; ")
}

fn search(st: &mut State, ev: &Events, key: String, site: String, query: String, page: u32, target: Result<TargetEnvironment, String>) {
    let m = &mut st.market;
    m.seq += 1;
    m.dirty = true;
    m.open = None;
    m.twin.clear();
    (m.note, m.error) = (String::new(), false);
    m.page = page;
    let target = match target {
        Ok(t) => t,
        Err(e) => {
            (m.rows, m.more, m.busy) = (Vec::new(), false, false);
            (m.note, m.error) = (e, true);
            return;
        }
    };
    m.busy = true;
    m.key = key;
    m.target = Some(target.clone());
    let seq = m.seq;
    spawn(ev, move || {
        MarketEvent::Found(
            seq,
            (|| {
                if query.trim().starts_with("https://") {
                    let (project, releases) = market::resolve(&query, &target)?;
                    return Ok((vec![project], false, Some(releases)));
                }
                let found = market::site(&site)?.search(&SearchRequest::new(&query, target, page, PAGE)?)?;
                Ok((found.projects, found.has_more, None))
            })(),
        )
    });
}

/// Look up the projects of the installed plugins whose origin is known, and of what the plugins
/// in the cart need or work with, each one once.
pub fn load_projects(st: &mut State, ev: &Events) {
    let m = &mut st.market;
    let mut wanted = Vec::new();
    let installed = st.plugins.list["installed"].as_array().into_iter().flatten();
    let origins = installed.filter_map(|p| m.links.get(p["sha512"].as_str()?)).map(|l| (l.provider.clone(), l.project.clone()));
    let cart = st.selected.as_ref().and_then(|k| m.carts.get(k)).into_iter().flatten().flat_map(Choice::projects);
    for id in origins.chain(cart).collect::<Vec<_>>() {
        if !m.projects.contains_key(&id) {
            m.projects.insert(id.clone(), None);
            wanted.push(id);
        }
    }
    if wanted.is_empty() {
        return;
    }
    let ev = ev.clone();
    tokio::task::spawn_blocking(move || {
        market::parallel(&wanted, |id| {
            let found = market::site(&id.0).and_then(|s| s.project(&id.1)).ok();
            let _ = ev.send(Event::Market(MarketEvent::Project(id.clone(), found)));
        });
    });
}

/// Find out for the plugins in the cart whether what they depend on has something for the server.
pub fn load_fits(st: &mut State, ev: &Events) {
    let m = &mut st.market;
    let mut wanted = Vec::new();
    for id in st.selected.as_ref().and_then(|k| m.carts.get(k)).into_iter().flatten().flat_map(Choice::open_dependencies) {
        if !m.fits.contains_key(&id) {
            m.fits.insert(id.clone(), None);
            wanted.push(id);
        }
    }
    if wanted.is_empty() {
        return;
    }
    let ev = ev.clone();
    tokio::task::spawn_blocking(move || {
        market::parallel(&wanted, |id| {
            let found = market::fit(&id.0, &id.1, &id.2).ok();
            let _ = ev.send(Event::Market(MarketEvent::Fit(id.clone(), found)));
        });
    });
}

fn load_images(st: &mut State, ev: &Events, urls: Vec<String>) {
    let m = &mut st.market;
    if m.images.len() > IMAGES_MAX {
        let keep: Vec<&String> = m.projects.values().flatten().filter_map(|p| p.icon.as_ref()).collect();
        m.images.retain(|u, _| keep.contains(&u));
    }
    let urls: Vec<String> = urls.into_iter().filter(|u| !m.images.contains_key(u)).collect();
    if urls.is_empty() {
        return;
    }
    let ev = ev.clone();
    tokio::task::spawn_blocking(move || {
        market::parallel(&urls, |u| {
            if let Some(p) = images::load(u) {
                let _ = ev.send(Event::Market(MarketEvent::Image(u.clone(), p)));
            }
        });
    });
}

fn open(st: &mut State, ev: &Events, i: usize) {
    let m = &mut st.market;
    let (Some(p), Some(target)) = (m.rows.get(i).cloned(), m.target.clone()) else { return };
    m.seq += 1;
    m.busy = true;
    m.dirty = true;
    m.open = Some((i, Vec::new()));
    m.twin.clear();
    (m.note, m.error) = (String::new(), false);
    let seq = m.seq;
    spawn(ev, move || MarketEvent::Releases(seq, i, market::site(&p.provider_id).and_then(|s| s.releases(&p.id, &target)).map(|l| market::fitting_first(l, &target))));
}

/// Remember the choice and look for updates of that plugin again.
fn set_tests(st: &mut State, ev: &Events, key: String, sha512: &str, on: bool) {
    let Some(link) = st.market.links.get(sha512).cloned() else { return };
    if let Err(e) = st.market.links.set_tests(&link, on) {
        return st.message = trf("plugins.failed", &[("error", &format!("{e:#}"))]);
    }
    check_updates(st, ev, key, sha512);
}

/// `sha512`: only that installed file, or all when empty.
fn check_updates(st: &mut State, ev: &Events, key: String, sha512: &str) {
    let ready = target(st, &key, false).and_then(|t| Ok((t, installed(st)?)));
    let (target, mut list) = match ready {
        Ok(x) => x,
        Err(e) => return st.message = e,
    };
    list.retain(|p| sha512.is_empty() || p.sha512 == sha512);
    if list.iter().all(|p| p.link.is_none()) {
        return st.message = tr("market.nothing_linked").into();
    }
    for p in &list {
        st.market.updates.remove(&p.sha512);
    }
    st.market.busy = true;
    st.message = tr("market.checking").into();
    spawn(ev, move || MarketEvent::Updates(key, market::check_updates(&list, &target)));
}

fn review_updates(st: &mut State, ev: &Events, key: String, sha512: &str) {
    let ready = target(st, &key, false).and_then(|t| Ok((t, installed(st)?)));
    let (target, list) = match ready {
        Ok(x) => x,
        Err(e) => return st.message = e,
    };
    let m = &mut st.market;
    let picked: Vec<Choice> = list
        .iter()
        .filter(|p| sha512.is_empty() || p.sha512 == sha512)
        .filter_map(|p| Some((p, m.updates.get(&p.sha512)?)))
        .map(|(p, r)| Choice { release: r.clone(), title: p.name.clone(), optional: vec![], target: target.with_tests(p.tests) })
        .collect();
    if picked.is_empty() {
        return;
    }
    m.seq += 1;
    m.busy = true;
    st.message = tr("market.planning").into();
    let seq = m.seq;
    spawn(ev, move || MarketEvent::Plan(seq, key, plan::all(&picked, &list), false));
}

fn identify(st: &mut State, ev: &Events, key: String) {
    let ready = target(st, &key, true).and_then(|t| Ok((t, installed(st)?)));
    let (target, list) = match ready {
        Ok(x) => x,
        Err(e) => return st.message = e,
    };
    st.market.busy = true;
    st.message = tr("market.identifying").into();
    spawn(ev, move || MarketEvent::Identified(key, market::identify(&list, &target)));
}

fn set_enabled(st: &mut State, ev: &Events, key: String, plugin: String, on: bool) {
    if let Err(e) = installed(st) {
        st.message = e;
        return;
    }
    let Some((h, name)) = st.target(&key) else { return };
    st.plugins.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call("plugin_set_enabled", json!({"name": name, "plugin": plugin, "enabled": on})).await;
        let text = if on { "plugins.enabled_done" } else { "plugins.disabled_done" };
        let _ = ev.send(Event::PluginDone(r.map(|_| trf(text, &[("plugin", &plugin)]))));
    });
}

fn apply(st: &mut State, ev: &Events) {
    let Some((key, plan)) = st.market.plan.take() else { return };
    let Some((h, name)) = st.target(&key) else { return };
    let list = market::installed(&st.plugins.list, &st.market.links);
    st.plugins.busy = true;
    let ev = ev.clone();
    tokio::spawn(async move {
        let mut done = Vec::new();
        let r = install(&h, &name, plan.items, &list, &ev, &mut done).await;
        let names = done.iter().map(|(n, ..)| n.as_str()).collect::<Vec<_>>().join(", ");
        let r = match r {
            Ok(kept) => {
                let mut t = trf("market.installed", &[("plugins", &names), ("name", &name)]);
                if !kept.is_empty() {
                    t.push(' ');
                    t.push_str(&trf("market.kept", &[("plugins", &kept.join(", "))]));
                }
                Ok(t)
            }
            Err(e) if done.is_empty() => Err(e),
            Err(e) => Err(trf("market.partly", &[("plugins", &names), ("error", &e)])),
        };
        let _ = ev.send(Event::Market(MarketEvent::Applied(key, done.into_iter().map(|(_, s, l)| (s, l)).collect(), r)));
    });
}

/// What to do with a checked jar, now that its real plugin name is known.
#[derive(Debug, PartialEq)]
enum Step {
    Deploy,
    /// A dependency that is already there under this name, from an unknown origin.
    Keep,
}

/// The plan went by project titles; the name inside the jar decides what gets replaced.
fn step(item: &Item, plugin: &str, installed: &[Installed]) -> Result<Step, String> {
    if let Some((old, _)) = &item.replaces {
        // Deploying would leave the old jar next to the new one.
        return if old.eq_ignore_ascii_case(plugin) {
            Ok(Step::Deploy)
        } else {
            Err(trf("market.other_name", &[("file", &item.release.file_name), ("plugin", &plugin), ("old", old)]))
        };
    }
    let there = installed.iter().any(|p| p.name.eq_ignore_ascii_case(plugin));
    Ok(if item.dependency && there { Step::Keep } else { Step::Deploy })
}

/// Fetch and upload everything first, so a bad file stops the install before anything changes.
/// Returns the dependencies left alone; `done` gets name, SHA-512 and origin of each new plugin.
async fn install(
    h: &Handle,
    name: &str,
    items: Vec<Item>,
    installed: &[Installed],
    ev: &Events,
    done: &mut Vec<(String, String, Link)>,
) -> Result<Vec<String>, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let total = items.len();
    let (mut ready, mut kept) = (Vec::new(), Vec::new());
    for (i, item) in items.into_iter().enumerate() {
        let text = trf("market.fetching", &[("file", &item.release.file_name), ("n", &(i + 1)), ("total", &total)]);
        let _ = ev.send(Event::Market(MarketEvent::Progress(text)));
        let (release, sub) = (item.release.clone(), dir.path().join(i.to_string()));
        let (path, sha512) = tokio::task::spawn_blocking(move || {
            std::fs::create_dir(&sub).map_err(|e| e.to_string())?;
            let path = download::fetch(&release, &sub).map_err(|e| e.to_string())?;
            let sha512 = download::sha512(&path).map_err(|e| e.to_string())?;
            Ok::<_, String>((path, sha512))
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{}: {e}", item.release.file_name))?;
        let up = h.upload(&path).await?;
        let Some(plugin) = up["plugin"]["name"].as_str() else {
            return Err(trf("plugins.not_a_plugin", &[("file", &item.release.file_name)]));
        };
        match step(&item, plugin, installed)? {
            Step::Keep => kept.push(plugin.to_string()),
            // Two sites can offer the same plugin under different titles.
            Step::Deploy if ready.iter().any(|(n, ..): &(String, String, String, Link)| n.eq_ignore_ascii_case(plugin)) => {
                return Err(trf("market.twice", &[("plugin", &plugin)]));
            }
            Step::Deploy => {
                let id = up["upload_id"].as_str().unwrap_or_default().to_string();
                ready.push((plugin.to_string(), id, sha512, Link::of(&item.release)));
            }
        }
    }
    for (plugin, id, sha512, link) in ready {
        h.call("plugin_deploy", json!({"name": name, "upload_id": id, "restart": false})).await.map_err(|e| format!("{plugin}: {e}"))?;
        done.push((plugin, sha512, link));
    }
    Ok(kept)
}

fn export(st: &mut State, ev: &Events, key: String, script: bool, dest: PathBuf) {
    let list = match installed(st) {
        Ok(l) if l.is_empty() => return st.message = tr("plugins.empty").into(),
        Ok(l) => l,
        Err(e) => return st.message = e,
    };
    let target = target(st, &key, false);
    let Some((h, name)) = st.target(&key) else { return };
    st.message = trf("download.preparing", &[("name", &name)]);
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = async {
            if !script {
                return export_zip(&h, &name, target.ok(), list, dest).await;
            }
            let target = target?;
            tokio::task::spawn_blocking(move || {
                let (text, manual) = export::script(&name, &list, &target);
                std::fs::write(&dest, text).map_err(|e| e.to_string())?;
                let mut t = trf("market.exported", &[("path", &dest.display())]);
                if !manual.is_empty() {
                    t.push(' ');
                    t.push_str(&trf("market.by_hand", &[("files", &manual.join(", "))]));
                }
                Ok(t)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        .await;
        let _ = ev.send(Event::Downloaded(r));
    });
}

async fn export_zip(h: &Handle, name: &str, target: Option<TargetEnvironment>, list: Vec<Installed>, dest: PathBuf) -> Result<String, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let mut jars: Vec<(Installed, PathBuf)> = Vec::new();
    for (c, chunk) in list.chunks(EXPORT_CHUNK).enumerate() {
        let paths: Vec<String> = chunk.iter().map(|p| format!("plugins/{}", p.file)).collect();
        let v = h.call_json("file_download", json!({"name": name, "paths": paths})).await?;
        let got = dir.path().join(format!("{c}.download"));
        h.download(v["download_id"].as_str().unwrap_or_default(), &got).await?;
        // One file comes as it is, several as a ZIP.
        let zipped = v["kind"] == "zip";
        for (i, p) in chunk.iter().enumerate() {
            jars.push((p.clone(), if zipped { dir.path().join(format!("{c}-{i}.jar")) } else { got.clone() }));
        }
        if zipped {
            let out: Vec<(Installed, PathBuf)> = jars[jars.len() - chunk.len()..].to_vec();
            tokio::task::spawn_blocking(move || unpack(&got, &out)).await.map_err(|e| e.to_string())??;
        }
    }
    let name = name.to_string();
    tokio::task::spawn_blocking(move || {
        for (p, path) in &jars {
            if download::sha512(path).map_err(|e| e.to_string())? != p.sha512 {
                return Err(trf("market.changed", &[("file", &p.file)]));
            }
        }
        export::zip(&name, target.as_ref(), &jars, &dest).map_err(|e| e.to_string())?;
        Ok(trf("market.exported", &[("path", &dest.display())]))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Take the wanted jars out of the agent's ZIP, to names chosen here.
fn unpack(from: &std::path::Path, out: &[(Installed, PathBuf)]) -> Result<(), String> {
    let mut z = zip::ZipArchive::new(std::fs::File::open(from).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    for (p, path) in out {
        let mut entry = z.by_name(&format!("plugins/{}", p.file)).map_err(|e| format!("{}: {e}", p.file))?;
        let mut f = std::fs::File::create(path).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut f).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn event(st: &mut State, tx: &Events, ev: MarketEvent) {
    match ev {
        MarketEvent::Found(seq, _) | MarketEvent::Releases(seq, ..) | MarketEvent::Plan(seq, ..) if seq != st.market.seq => {}
        MarketEvent::Found(_, r) => {
            let m = &mut st.market;
            (m.busy, m.dirty) = (false, true);
            match r {
                Ok((rows, more, open)) => {
                    if rows.is_empty() {
                        m.note = tr("market.none_found").into();
                    }
                    (m.rows, m.more) = (rows, more);
                    m.open = open.map(|r| (0, r));
                    let urls = st.market.rows.iter().filter_map(|p| p.icon.clone()).collect();
                    load_images(st, tx, urls);
                }
                Err(e) => {
                    (m.rows, m.more) = (Vec::new(), false);
                    (m.note, m.error) = (e.to_string(), true);
                }
            }
        }
        MarketEvent::Releases(_, i, r) => {
            let m = &mut st.market;
            (m.busy, m.dirty) = (false, true);
            match r {
                Ok(list) => m.open = Some((i, list)),
                Err(e) => (m.note, m.error) = (e.to_string(), true),
            }
        }
        MarketEvent::Plan(_, key, p, from_cart) => {
            let selected = st.is_selected(&key);
            let m = &mut st.market;
            (m.busy, m.dirty) = (false, true);
            (m.note, m.error) = (String::new(), false);
            if !selected {
                // The user went to another instance meanwhile.
            } else if !p.items.is_empty() {
                (m.plan, m.show_plan) = (Some((key, p)), true);
            } else if from_cart {
                (m.note, m.error) = (failures(&p.failed), true);
            } else {
                st.message = trf("plugins.failed", &[("error", &failures(&p.failed))]);
            }
        }
        MarketEvent::Project(id, found) => {
            let icon = found.as_ref().and_then(|p| p.icon.clone());
            st.market.projects.insert(id, found);
            st.market.dirty = true;
            load_images(st, tx, icon.into_iter().collect());
        }
        MarketEvent::Fit(id, found) => {
            st.market.fits.insert(id, found);
            st.market.dirty = true;
        }
        MarketEvent::Image(url, p) => {
            st.market.images.insert(url, p);
            st.market.dirty = true;
        }
        MarketEvent::Updates(key, u) => {
            st.market.busy = false;
            if !st.is_selected(&key) {
                return;
            }
            st.message = trf("market.checked", &[("found", &u.found.len()), ("count", &u.checked)]);
            if !u.only_tests.is_empty() {
                st.message.push(' ');
                st.message.push_str(&trf("market.only_tests", &[("plugins", &u.only_tests.join(", "))]));
            }
            add_failures(&mut st.message, &u.failed);
            st.market.updates.extend(u.found);
        }
        MarketEvent::Identified(key, (found, unknown, failed)) => {
            st.market.busy = false;
            st.message = trf("market.identified", &[("name", &split_key(&key).1), ("found", &found.len()), ("unknown", &unknown)]);
            add_failures(&mut st.message, &failed);
            remember(st, found);
        }
        MarketEvent::Progress(t) => st.message = t,
        MarketEvent::Applied(key, links, r) => {
            cart::installed(st, &key, &links);
            super::plugins::done(st, r);
            remember(st, links);
        }
    }
}

fn add_failures(message: &mut String, failed: &[(String, String)]) {
    if !failed.is_empty() {
        message.push(' ');
        message.push_str(&trf("market.not_checked", &[("errors", &failures(failed))]));
    }
}

fn remember(st: &mut State, links: Vec<(String, Link)>) {
    if links.is_empty() {
        return;
    }
    for (sha512, link) in links {
        st.market.links.insert(sha512, link);
    }
    if let Err(e) = st.market.links.save() {
        st.message.push_str(&format!(" ({e:#})"));
    }
}

/// "Beta" or "Alpha"; nothing for a normal release.
pub fn channel(c: Channel) -> &'static str {
    match c {
        Channel::Release => "",
        Channel::Beta => "Beta",
        Channel::Alpha => "Alpha",
        Channel::Unknown => tr("market.channel_unknown"),
    }
}

/// The agent's plugin list with what this computer knows about each jar: `origin`, `update`
/// and, from its site, `title`, `summary`, `author`, `page` and `icon`.
pub fn annotated(st: &State) -> Value {
    let mut v = st.plugins.list.clone();
    for p in v["installed"].as_array_mut().into_iter().flatten() {
        let sha512 = p["sha512"].as_str().unwrap_or("").to_string();
        if let Some(l) = st.market.links.get(&sha512) {
            p["tests"] = json!(st.market.links.tests(l));
            p["origin"] = json!(market::site(&l.provider).map_or(l.provider.as_str(), |s| s.name()));
            if let Some(Some(x)) = st.market.projects.get(&(l.provider.clone(), l.project.clone())) {
                p["title"] = json!(x.title);
                p["summary"] = json!(x.description);
                p["author"] = json!(x.author);
                p["page"] = json!(x.page);
                p["icon"] = json!(x.icon);
            }
        }
        if let Some(r) = st.market.updates.get(&sha512) {
            p["update"] = json!([r.version.as_str(), channel(r.channel)].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" · "));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::plan::tests::release;

    fn item(replaces: Option<&str>, dependency: bool) -> Item {
        Item { release: release("a", "1"), title: "A".into(), replaces: replaces.map(|n| (n.into(), "0".into())), dependency, fits: true }
    }

    #[test]
    fn the_name_in_the_jar_decides() {
        let list = market::installed(&json!({"installed": [{"name": "Vault", "file": "Vault.jar"}]}), &Default::default());
        assert_eq!(step(&item(None, false), "New", &list), Ok(Step::Deploy));
        assert_eq!(step(&item(None, true), "vault", &list), Ok(Step::Keep));
        assert_eq!(step(&item(None, false), "Vault", &list), Ok(Step::Deploy));
        assert_eq!(step(&item(Some("Vault"), true), "Vault", &list), Ok(Step::Deploy));
        // An update whose jar holds another plugin (one module of several) must not go in.
        assert!(step(&item(Some("EssentialsChat"), false), "Essentials", &list).is_err());
    }

    #[test]
    fn unpack_takes_only_listed_jars() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("in.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&from).unwrap());
        for n in ["plugins/A.jar", "../evil"] {
            z.start_file(n, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"x").unwrap();
        }
        z.finish().unwrap();
        let list = market::installed(&json!({"installed": [{"name": "A", "file": "A.jar"}]}), &Default::default());
        let out = dir.path().join("0.jar");
        unpack(&from, &[(list[0].clone(), out.clone())]).unwrap();
        assert_eq!(std::fs::read(out).unwrap(), b"x");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
