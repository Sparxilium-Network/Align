//! Plugins from Modrinth and Hangar: searching, planning an install with its dependencies,
//! updates. Requests and downloads run on this computer; jars then go to the agent like an
//! uploaded plugin. Taken over from Smart Plugin Assistant. Everything here blocks.

pub mod api;
pub mod download;
pub mod export;
mod hangar;
pub mod http;
pub mod images;
pub mod links;
mod modrinth;
pub mod plan;

use std::sync::{Arc, OnceLock};

use serde_json::Value;
use url::Url;

use api::{ApiResult, PluginProvider, Project, Release, TargetEnvironment, invalid};
use links::Link;

/// The plugin sites, in the order shown.
pub fn sites() -> &'static [Arc<dyn PluginProvider>] {
    static SITES: OnceLock<Vec<Arc<dyn PluginProvider>>> = OnceLock::new();
    SITES.get_or_init(|| vec![Arc::new(modrinth::ModrinthProvider::default()), Arc::new(hangar::HangarProvider::default())])
}

pub fn site(id: &str) -> ApiResult<&'static Arc<dyn PluginProvider>> {
    sites().iter().find(|s| s.id() == id).ok_or_else(|| api::ApiError::Invalid(format!("Unknown plugin site: {id}")))
}

/// A jar in the instance's plugins folder, from `plugin_list`.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    pub name: String,
    pub file: String,
    pub version: String,
    pub size: u64,
    pub sha512: String,
    pub disabled: bool,
    /// Where it came from, when known for exactly this file.
    pub link: Option<Link>,
    /// Updates may be beta or alpha versions.
    pub tests: bool,
}

/// The installed plugins with their origin. Agents before this feature send no checksum;
/// their plugins have an empty one and no origin.
pub fn installed(list: &Value, links: &links::Links) -> Vec<Installed> {
    let text = |p: &Value, k: &str| p[k].as_str().unwrap_or("").to_string();
    list["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let sha512 = text(p, "sha512");
            let link = links.get(&sha512).cloned();
            Installed {
                name: text(p, "name"),
                file: text(p, "file"),
                version: text(p, "version"),
                size: p["size"].as_u64().unwrap_or(0),
                disabled: p["disabled"].as_bool().unwrap_or(false),
                tests: link.as_ref().is_some_and(|l| links.tests(l)),
                link,
                sha512,
            }
        })
        .collect()
}

/// What an instance (from `instance_list`) can run; `None` when its core is not recognized.
/// Paper also runs Spigot and Bukkit plugins; Folia only those made for it.
pub fn target(instance: &Value, prereleases: bool) -> Option<TargetEnvironment> {
    let loader = instance["software"].as_str()?;
    let extra: &[&str] = if loader == "paper" { &["spigot", "bukkit"] } else { &[] };
    // Velocity reports "3.4.0-SNAPSHOT (git-1a2b3c-b500)".
    let version = instance["software_version"].as_str()?.split_whitespace().next()?;
    TargetEnvironment::new(loader, version, extra.iter().map(|s| s.to_string()), prereleases).ok()
}

/// Whether a plugin has something for a server.
#[derive(Debug, Clone, PartialEq)]
pub enum Fit {
    Here,
    /// Only beta or alpha versions.
    Tests,
    /// Only files for these other Minecraft versions.
    Other(String),
    /// Nothing that could load there.
    Nothing,
}

pub fn fit(provider: &str, project: &str, target: &TargetEnvironment) -> ApiResult<Fit> {
    let site = site(provider)?;
    fit_of(|t| site.releases(project, t), target)
}

fn fit_of(releases: impl Fn(&TargetEnvironment) -> ApiResult<Vec<Release>>, target: &TargetEnvironment) -> ApiResult<Fit> {
    let found = |list: Vec<Release>| {
        list.iter().find(|r| target.fits(&r.game_versions)).map(|_| Fit::Here).or(list.first().map(|r| Fit::Other(r.versions())))
    };
    if let Some(f) = found(releases(target)?) {
        return Ok(f);
    }
    for t in target.wider() {
        match found(releases(&t)?) {
            Some(Fit::Here) => return Ok(Fit::Tests),
            Some(f) => return Ok(f),
            None => {}
        }
    }
    Ok(Fit::Nothing)
}

/// Those made for the server first; otherwise the order stays.
pub fn fitting_first(mut list: Vec<Release>, target: &TargetEnvironment) -> Vec<Release> {
    list.sort_by_key(|r| !target.fits(&r.game_versions));
    list
}

/// Open an official project address; other addresses are refused.
pub fn resolve(text: &str, target: &TargetEnvironment) -> ApiResult<(Project, Vec<Release>)> {
    let Ok(url) = Url::parse(text.trim()) else { return invalid("Invalid project address") };
    for site in sites() {
        let Some(found) = site.resolve(&url) else { continue };
        let project = site.project(&found.project_id)?;
        let releases = match found.version_id {
            None => fitting_first(site.releases(&project.id, target)?, target),
            Some(v) => vec![site.release(Some(&project.id), &v, target)?],
        };
        return Ok((project, releases));
    }
    invalid("Not a Modrinth or Hangar plugin address")
}

/// Run `f` over the items on a few threads, keeping their order.
pub fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..items.len().min(4) {
            s.spawn(|| {
                while let Some((i, item)) = {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    items.get(i).map(|x| (i, x))
                } {
                    let r = f(item);
                    done.lock().unwrap().push((i, r));
                }
            });
        }
    });
    let mut out = done.into_inner().unwrap();
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, r)| r).collect()
}

/// Newer releases by the installed file's SHA-512, and the plugins that could not be checked.
#[derive(Debug, Default)]
pub struct Updates {
    pub found: Vec<(String, Release)>,
    /// Plugins that have only beta or alpha versions, which they may not take.
    pub only_tests: Vec<String>,
    pub checked: usize,
    pub failed: Vec<(String, String)>,
}

/// Compares release ids and publication times, never version texts.
pub fn check_updates(plugins: &[Installed], target: &TargetEnvironment) -> Updates {
    updates_with(&|id| site(id).map(|s| s.as_ref()), plugins, target)
}

fn updates_with(sites: &(dyn Fn(&str) -> ApiResult<&'static dyn PluginProvider> + Sync), plugins: &[Installed], target: &TargetEnvironment) -> Updates {
    let linked: Vec<(&Installed, &Link)> = plugins.iter().filter_map(|p| Some((p, p.link.as_ref()?))).collect();
    let results = parallel(&linked, |(p, l)| {
        let site = sites(&l.provider)?;
        let list = site.releases(&l.project, &target.with_tests(p.tests))?;
        let only_tests = list.is_empty() && !p.tests && !site.releases(&l.project, &target.with_tests(true))?.is_empty();
        Ok::<_, api::ApiError>((list, only_tests))
    });
    let mut out = Updates { checked: linked.len(), ..Default::default() };
    for ((p, link), r) in linked.into_iter().zip(results) {
        match r {
            Ok((list, only_tests)) => {
                if only_tests {
                    out.only_tests.push(p.name.clone());
                }
                if let Some(new) = list.into_iter().next().filter(|n| n.id != link.release && n.published_at > link.published_at) {
                    out.found.push((p.sha512.clone(), new));
                }
            }
            Err(e) => out.failed.push((p.name.clone(), e.to_string())),
        }
    }
    out
}

/// Jars looked up: origins by SHA-512, how many are unknown to the sites, failures by name.
pub type Origins = (Vec<(String, Link)>, usize, Vec<(String, String)>);

/// Look up where jars came from by SHA-512; only the checksum is sent.
pub fn identify(plugins: &[Installed], target: &TargetEnvironment) -> Origins {
    let open: Vec<&Installed> = plugins.iter().filter(|p| p.link.is_none() && p.sha512.len() == 128).collect();
    let results = parallel(&open, |p| {
        for s in sites() {
            if let Some(r) = s.identify_sha512(&p.sha512, target)? {
                return Ok::<_, api::ApiError>(Some(Link::of(&r)));
            }
        }
        Ok(None)
    });
    let (mut found, mut unknown, mut failed) = (Vec::new(), 0, Vec::new());
    for (p, r) in open.into_iter().zip(results) {
        match r {
            Ok(Some(l)) => found.push((p.sha512.clone(), l)),
            Ok(None) => unknown += 1,
            Err(e) => failed.push((p.name.clone(), e.to_string())),
        }
    }
    (found, unknown, failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn targets_follow_the_core() {
        let t = |s: &str, v: &str| target(&json!({"software": s, "software_version": v}), false);
        assert_eq!(t("paper", "1.21.4").unwrap().effective_loaders(), ["paper", "spigot", "bukkit"]);
        assert_eq!(t("folia", "1.21.4").unwrap().effective_loaders(), ["folia"]);
        let proxy = t("velocity", "3.4.0-SNAPSHOT (git-1a2b3c-b500)").unwrap();
        assert!(proxy.is_proxy() && proxy.minecraft_version == "3.4.0-SNAPSHOT");
        assert!(target(&json!({"software": null}), false).is_none());
    }

    #[test]
    fn installed_plugins_get_their_origin_by_checksum() {
        let mut links = links::Links::default();
        let link = Link { provider: "modrinth".into(), project: "P".into(), release: "r".into(), version: "1".into(), published_at: 5 };
        links.insert("aa".into(), link.clone());
        let v = json!({"installed": [
            {"name": "A", "file": "A.jar", "version": "1", "sha512": "aa", "size": 3},
            {"name": "B", "file": "B.jar.disabled", "disabled": true, "sha512": "bb"},
            {"name": "Old agent", "file": "C.jar"}]});
        let list = installed(&v, &links);
        assert_eq!((list[0].link.as_ref(), list[0].size), (Some(&link), 3));
        assert!(list[1].disabled && list[1].link.is_none());
        assert!(list[2].sha512.is_empty() && list[2].link.is_none());
    }

    #[test]
    fn test_versions_are_offered_only_where_allowed() {
        use plan::tests::{Fake, release, there};
        let beta = |project: &str, id: &str| Release { channel: api::Channel::Beta, ..release(project, id) };
        // "both" has a newer beta and an older release, "pre" only betas.
        let site: &'static Fake = Box::leak(Box::new(Fake(vec![beta("both", "9"), release("both", "5"), beta("pre", "9")])));
        let target = TargetEnvironment::new("paper", "1.21.4", vec![], false).unwrap();
        let check = |tests: bool| {
            let list = ["both", "pre"].map(|n| Installed { tests, ..there(n, Some("1")) });
            let u = updates_with(&|_| Ok(site as &dyn PluginProvider), &list, &target);
            (u.found.iter().map(|(_, r)| r.file_name.clone()).collect::<Vec<_>>().join(" "), u.only_tests.join(" "), u.failed.len())
        };
        assert_eq!(check(false), ("both-5.jar".into(), "pre".into(), 0));
        assert_eq!(check(true), ("both-9.jar pre-9.jar".into(), String::new(), 0));
        let link = |project: &str| there(project, Some("1")).link.unwrap();
        let mut links = links::Links::default();
        links.set_tests(&link("pre"), true).unwrap();
        assert!(links.tests(&link("pre")) && !links.tests(&link("both")));
        links.set_tests(&link("pre"), false).unwrap();
        assert!(!links.tests(&link("pre")));
    }

    #[test]
    fn plugins_for_other_versions() {
        use plan::tests::{Fake, release};
        let old = Release { game_versions: vec!["1.20.1".into()], ..release("old", "1") };
        let mod_only = Release { loaders: vec!["fabric".into()], ..release("mod", "1") };
        let beta = Release { channel: api::Channel::Beta, ..release("beta", "1") };
        let site = Fake(vec![old.clone(), release("new", "1"), mod_only, beta]);
        let target = TargetEnvironment::new("paper", "1.21.4", vec![], false).unwrap();
        let fit = |p: &str| fit_of(|t| site.releases(p, t), &target).unwrap();
        assert_eq!((fit("new"), fit("old"), fit("mod")), (Fit::Here, Fit::Other("1.20.1".into()), Fit::Nothing));
        assert_eq!(fit("beta"), Fit::Tests);
        assert_eq!(fitting_first(vec![old, release("new", "1")], &target)[0].project_id, "new");
    }

    #[test]
    fn parallel_keeps_order() {
        let n: Vec<u32> = (0..50).collect();
        assert_eq!(parallel(&n, |x| x * 2), n.iter().map(|x| x * 2).collect::<Vec<_>>());
        assert!(parallel(&[] as &[u32], |x| *x).is_empty());
    }

    #[test]
    fn only_official_addresses_resolve() {
        let t = TargetEnvironment::new("paper", "1.21.4", vec![], false).unwrap();
        assert!(resolve("https://example.com/plugin/x", &t).is_err());
        assert!(resolve("luckperms", &t).is_err());
    }
}
