//! What an install or update will do, worked out before anything is written.

use std::collections::{BTreeMap, HashMap};

use super::{
    Installed,
    api::{ApiError, ApiResult, Confidence, PluginProvider, Release, TargetEnvironment, invalid},
};

const MAX_DEPTH: usize = 32;
const MAX_ITEMS: usize = 128;

#[derive(Debug, Clone)]
pub struct Item {
    pub release: Release,
    pub title: String,
    /// The installed plugin it replaces: name and version.
    pub replaces: Option<(String, String)>,
    pub dependency: bool,
}

/// A dependency that only a website offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manual {
    pub name: String,
    pub url: String,
    pub required: bool,
}

/// Dependencies come before the plugins that need them.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub items: Vec<Item>,
    pub manual: Vec<Manual>,
    /// Dependencies already installed from an unknown origin; left alone.
    pub kept: Vec<String>,
    /// Plugins left out because their plan failed (updating several).
    pub failed: Vec<(String, String)>,
}

impl Plan {
    /// The site does not confirm that everything fits this server.
    pub fn needs_confirmation(&self) -> bool {
        self.manual.iter().any(|m| m.required) || self.items.iter().any(|i| i.release.confidence != Confidence::Verified)
    }
}

type Sites<'a> = dyn Fn(&str) -> ApiResult<&'a dyn PluginProvider> + 'a;

struct Planner<'a> {
    sites: &'a Sites<'a>,
    target: &'a TargetEnvironment,
    installed: &'a [Installed],
    optional: bool,
    /// Chosen release per site and project.
    chosen: BTreeMap<(String, String), Release>,
    titles: HashMap<(String, String), String>,
    plan: Plan,
}

impl Planner<'_> {
    fn title(&mut self, r: &Release) -> ApiResult<String> {
        let key = (r.provider_id.clone(), r.project_id.clone());
        if let Some(t) = self.titles.get(&key) {
            return Ok(t.clone());
        }
        let t = (self.sites)(&r.provider_id)?.project(&r.project_id)?.title;
        self.titles.insert(key, t.clone());
        Ok(t)
    }

    fn add(&mut self, release: Release, dependency: bool, depth: usize) -> ApiResult<()> {
        if depth > MAX_DEPTH || self.chosen.len() > MAX_ITEMS {
            return invalid("Too many dependencies");
        }
        let key = (release.provider_id.clone(), release.project_id.clone());
        if let Some(other) = self.chosen.get(&key) {
            return if other.id == release.id { Ok(()) } else { invalid(format!("Two versions of the same dependency are needed: {} and {}", other.version, release.version)) };
        }
        let title = self.title(&release)?;
        let linked = self.installed.iter().find(|p| p.link.as_ref().is_some_and(|l| l.provider == key.0 && l.project == key.1));
        // The same plugin from an unknown origin: do not replace it just because something needs it.
        let named = self.installed.iter().find(|p| p.name.eq_ignore_ascii_case(&title));
        if dependency && let Some(p) = linked.or(named) {
            if p.disabled {
                return invalid(format!("'{}' is needed but disabled", p.name));
            }
            // A newer or equal one already there is enough; one from elsewhere is left alone.
            let current = p.link.as_ref().filter(|l| l.provider == key.0 && l.project == key.1);
            if current.is_none_or(|l| l.published_at >= release.published_at) {
                if current.is_none() && !self.plan.kept.contains(&p.name) {
                    self.plan.kept.push(p.name.clone());
                }
                return Ok(());
            }
        }
        if release.download.is_none() {
            if dependency {
                let url = (self.sites)(&key.0)?.project(&key.1)?.page;
                self.manual(Manual { name: title, url, required: true });
                return Ok(());
            }
            return invalid("This version can only be downloaded from its website");
        }
        self.chosen.insert(key, release.clone());
        for d in &release.dependencies {
            if d.incompatible || (!d.required && !self.optional) {
                continue;
            }
            if d.manual() {
                let name = d.label();
                if !self.installed.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
                    self.manual(Manual { name, url: d.external_url.clone().unwrap_or_default(), required: d.required });
                }
                continue;
            }
            let site = (self.sites)(&release.provider_id)?;
            let next = match (&d.project_id, &d.version_id) {
                (project, Some(v)) => site.release(project.as_deref(), v, self.target),
                (Some(p), None) => site.releases(p, self.target).and_then(|l| {
                    l.into_iter().next().ok_or_else(|| ApiError::Invalid("no version for this server".into()))
                }),
                (None, None) => continue,
            };
            let next = next.map_err(|e| ApiError::Invalid(format!("Dependency {}: {e}", d.label())));
            match next {
                Ok(n) => self.add(n, true, depth + 1)?,
                // An optional one that does not fit is no reason to stop.
                Err(_) if !d.required => {}
                Err(e) => return Err(e),
            }
        }
        let replaces = linked.or(named).map(|p| (p.name.clone(), p.version.clone()));
        self.plan.items.push(Item { release, title, replaces, dependency });
        Ok(())
    }

    fn manual(&mut self, m: Manual) {
        if !self.plan.manual.contains(&m) {
            self.plan.manual.push(m);
        }
    }

    /// Something chosen declares that it does not work with another chosen or installed plugin.
    fn check_conflicts(&self) -> ApiResult<()> {
        for r in self.chosen.values() {
            for d in r.dependencies.iter().filter(|d| d.incompatible) {
                let hit = |provider: &str, project: &str, version: &str| {
                    provider == r.provider_id
                        && d.project_id.as_deref().is_none_or(|p| p == project)
                        && d.version_id.as_deref().is_none_or(|v| v == version)
                };
                let chosen = self.chosen.values().find(|o| hit(&o.provider_id, &o.project_id, &o.id)).map(|o| o.file_name.clone());
                let there = self.installed.iter().filter(|p| !p.disabled).find(|p| {
                    p.link.as_ref().is_some_and(|l| {
                        hit(&l.provider, &l.project, &l.release) && !self.chosen.contains_key(&(l.provider.clone(), l.project.clone()))
                    })
                });
                if let Some(name) = chosen.or(there.map(|p| p.name.clone())) {
                    return invalid(format!("{} does not work together with {name}", r.file_name));
                }
            }
        }
        Ok(())
    }
}

fn planner<'a>(sites: &'a Sites<'a>, installed: &'a [Installed], target: &'a TargetEnvironment, optional: bool) -> Planner<'a> {
    Planner { sites, target, installed, optional, chosen: BTreeMap::new(), titles: HashMap::new(), plan: Plan::default() }
}

fn from_sites(id: &str) -> ApiResult<&'static dyn PluginProvider> {
    super::site(id).map(|s| s.as_ref())
}

pub fn install(release: Release, installed: &[Installed], target: &TargetEnvironment, optional: bool) -> ApiResult<Plan> {
    install_with(&|id| from_sites(id), release, installed, target, optional)
}

fn install_with<'a>(sites: &'a Sites<'a>, release: Release, installed: &'a [Installed], target: &'a TargetEnvironment, optional: bool) -> ApiResult<Plan> {
    let mut p = planner(sites, installed, target, optional);
    p.add(release, false, 0)?;
    p.check_conflicts()?;
    Ok(p.plan)
}

/// Several updates in one plan; one that cannot be planned is left out and reported.
pub fn updates(releases: Vec<Release>, installed: &[Installed], target: &TargetEnvironment) -> Plan {
    updates_with(&|id| from_sites(id), releases, installed, target)
}

fn updates_with<'a>(sites: &'a Sites<'a>, releases: Vec<Release>, installed: &'a [Installed], target: &'a TargetEnvironment) -> Plan {
    let mut p = planner(sites, installed, target, false);
    for r in releases {
        let name = r.file_name.clone();
        let before = (p.chosen.clone(), p.plan.clone());
        if let Err(e) = p.add(r, false, 0).and_then(|()| p.check_conflicts()) {
            (p.chosen, p.plan) = before;
            p.plan.failed.push((name, e.to_string()));
        }
    }
    p.plan
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::market::{api::*, links::Link};
    use url::Url;

    pub fn release(project: &str, id: &str) -> Release {
        Release {
            provider_id: "test".into(),
            project_id: project.into(),
            id: id.into(),
            version: id.into(),
            published_at: id.parse().unwrap_or(0),
            channel: Channel::Release,
            file_name: format!("{project}-{id}.jar"),
            download: Some("https://example.com/a.jar".into()),
            hashes: BTreeMap::new(),
            size: 0,
            game_versions: vec!["1.21.4".into()],
            loaders: vec!["paper".into()],
            dependencies: vec![],
            confidence: Confidence::Verified,
        }
    }

    struct Fake(Vec<Release>);
    impl PluginProvider for Fake {
        fn id(&self) -> &'static str {
            "test"
        }
        fn name(&self) -> &'static str {
            "Test"
        }
        fn search(&self, _: &SearchRequest) -> ApiResult<SearchPage> {
            invalid("unused")
        }
        fn project(&self, id: &str) -> ApiResult<Project> {
            Ok(Project { provider_id: "test".into(), id: id.into(), title: id.to_uppercase(), author: String::new(), description: String::new(), page: format!("https://x/{id}"), icon: None })
        }
        fn releases(&self, id: &str, _: &TargetEnvironment) -> ApiResult<Vec<Release>> {
            Ok(self.0.iter().filter(|r| r.project_id == id).cloned().collect())
        }
        fn resolve(&self, _: &Url) -> Option<ProjectReference> {
            None
        }
    }

    fn needs(mut r: Release, project: &str, required: bool, incompatible: bool) -> Release {
        r.dependencies.push(Dependency::new(Some(project.into()), None, required, incompatible).unwrap());
        r
    }

    fn there(name: &str, linked: Option<&str>) -> Installed {
        Installed {
            name: name.into(),
            file: format!("{name}.jar"),
            version: "0".into(),
            size: 1,
            sha512: name.into(),
            disabled: false,
            link: linked.map(|r| Link { provider: "test".into(), project: name.to_lowercase(), release: r.into(), version: r.into(), published_at: r.parse().unwrap() }),
        }
    }

    fn plan(site: &Fake, r: Release, installed: &[Installed], optional: bool) -> ApiResult<Plan> {
        let t = TargetEnvironment::new("paper", "1.21.4", vec![], false).unwrap();
        install_with(&|_| Ok(site as &dyn PluginProvider), r, installed, &t, optional)
    }

    fn files(p: &Plan) -> Vec<&str> {
        p.items.iter().map(|i| i.release.file_name.as_str()).collect()
    }

    #[test]
    fn dependencies_come_first_and_cycles_end() {
        let site = Fake(vec![needs(release("b", "2"), "c", true, false), needs(release("c", "3"), "a", true, false), release("o", "1")]);
        let a = needs(needs(release("a", "1"), "b", true, false), "o", false, false);
        let mut site2 = Fake(site.0.clone());
        site2.0.push(a.clone());
        assert_eq!(files(&plan(&site2, a.clone(), &[], false).unwrap()), ["c-3.jar", "b-2.jar", "a-1.jar"]);
        let all = plan(&site2, a, &[], true).unwrap();
        assert_eq!(files(&all), ["c-3.jar", "b-2.jar", "o-1.jar", "a-1.jar"]);
        assert!(all.items[0].dependency && !all.items[3].dependency && !all.needs_confirmation());
    }

    #[test]
    fn installed_dependencies() {
        let site = Fake(vec![release("b", "5")]);
        let a = needs(release("a", "1"), "b", true, false);
        // Current: nothing to do. Older: updated. Unknown origin: kept and said so. Disabled: refused.
        assert_eq!(files(&plan(&site, a.clone(), &[there("B", Some("5"))], false).unwrap()), ["a-1.jar"]);
        let old = plan(&site, a.clone(), &[there("B", Some("2"))], false).unwrap();
        assert_eq!((files(&old), old.items[0].replaces.as_ref().unwrap().0.as_str()), (vec!["b-5.jar", "a-1.jar"], "B"));
        let kept = plan(&site, a.clone(), &[there("B", None)], false).unwrap();
        assert_eq!((files(&kept), kept.kept.clone()), (vec!["a-1.jar"], vec!["B".to_string()]));
        let off = Installed { disabled: true, ..there("B", None) };
        assert!(plan(&site, a.clone(), &[off], false).is_err());
        assert!(plan(&Fake(vec![]), a, &[], false).unwrap_err().to_string().contains("Dependency b"));
    }

    #[test]
    fn conflicts_manual_items_and_confirmation() {
        let a = needs(release("a", "1"), "x", false, true);
        assert!(plan(&Fake(vec![]), a.clone(), &[there("X", Some("1"))], false).is_err());
        assert!(plan(&Fake(vec![]), a, &[], false).is_ok());
        let mut m = release("a", "1");
        m.dependencies.push(Dependency::named(None, None, Some("Vault".into()), Some("https://v".into()), true, false).unwrap());
        let p = plan(&Fake(vec![]), m.clone(), &[], false).unwrap();
        assert!(p.needs_confirmation() && p.manual[0].name == "Vault");
        assert!(plan(&Fake(vec![]), m, &[there("Vault", None)], false).unwrap().manual.is_empty());
        let declared = Release { confidence: Confidence::Declared, ..release("a", "1") };
        assert!(plan(&Fake(vec![]), declared, &[], false).unwrap().needs_confirmation());
        let web = Release { download: None, ..release("a", "1") };
        assert!(plan(&Fake(vec![]), web, &[], false).is_err());
    }

    #[test]
    fn a_failing_update_does_not_stop_the_others() {
        let site = Fake(vec![]);
        let t = TargetEnvironment::new("paper", "1.21.4", vec![], false).unwrap();
        let bad = needs(release("a", "2"), "missing", true, false);
        let installed = [there("A", Some("1")), there("B", Some("1"))];
        let get = |_: &str| Ok(&site as &dyn PluginProvider);
        let p = updates_with(&get, vec![bad, release("b", "2")], &installed, &t);
        assert_eq!((files(&p), p.failed.len()), (vec!["b-2.jar"], 1));
        assert_eq!(p.items[0].replaces.as_ref().unwrap().0, "B");
    }
}
