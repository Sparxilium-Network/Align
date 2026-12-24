//! What an install or update will do, worked out before anything is written.

use std::collections::{BTreeMap, HashMap};

use super::{
    Installed,
    api::{ApiError, ApiResult, Channel, Confidence, Dependency, PluginProvider, Release, TargetEnvironment, invalid},
};
use crate::text::i18n::tr;

const MAX_DEPTH: usize = 32;
const MAX_ITEMS: usize = 128;

#[derive(Debug, Clone)]
pub struct Item {
    pub release: Release,
    pub title: String,
    /// The installed plugin it replaces: name and version.
    pub replaces: Option<(String, String)>,
    pub dependency: bool,
    /// Made for the server's Minecraft version.
    pub fits: bool,
}

/// A version the user picked, and how to fill in what it needs.
#[derive(Debug, Clone)]
pub struct Choice {
    pub release: Release,
    pub title: String,
    /// Keys of its optional dependencies to take as well.
    pub optional: Vec<String>,
    pub target: TargetEnvironment,
}

impl Choice {
    /// Site, project id and server of the dependencies that name no exact version.
    pub fn open_dependencies(&self) -> Vec<(String, String, TargetEnvironment)> {
        let deps = self.release.dependencies.iter().filter(|d| !d.incompatible && d.version_id.is_none());
        deps.filter_map(|d| Some((self.release.provider_id.clone(), d.project_id.clone()?, self.target.clone()))).collect()
    }

    /// Site and project id of the plugin and of all its site offers with it.
    pub fn projects(&self) -> Vec<(String, String)> {
        let r = &self.release;
        let deps = r.dependencies.iter().filter(|d| !d.incompatible).filter_map(|d| d.project_id.clone());
        std::iter::once(r.project_id.clone()).chain(deps).map(|p| (r.provider_id.clone(), p)).collect()
    }
}

/// A dependency the user has to see to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manual {
    pub name: String,
    pub url: String,
    /// Its site has no version for this server; it may be meant for another platform.
    pub unfit: bool,
}

/// Dependencies come before the plugins that need them.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub items: Vec<Item>,
    pub manual: Vec<Manual>,
    /// Dependencies already installed from an unknown origin; left alone.
    pub kept: Vec<String>,
    /// Plugins left out because their plan failed.
    pub failed: Vec<(String, String)>,
}

impl Plan {
    /// The site does not confirm that everything fits this server.
    pub fn needs_confirmation(&self) -> bool {
        !self.manual.is_empty() || self.items.iter().any(|i| !i.fits || i.release.confidence != Confidence::Verified)
    }
}

type Sites<'a> = dyn Fn(&str) -> ApiResult<&'a dyn PluginProvider> + 'a;

struct Planner<'a> {
    sites: &'a Sites<'a>,
    installed: &'a [Installed],
    /// What the user picked; a dependency on one of these takes the picked version.
    picked: &'a [Choice],
    /// Chosen release per site and project.
    chosen: BTreeMap<(String, String), Release>,
    titles: HashMap<(String, String), String>,
    plan: Plan,
}

impl<'a> Planner<'a> {
    fn picked(&self, provider: &str, project: &str) -> Option<&'a Choice> {
        self.picked.iter().find(|c| c.release.provider_id == provider && c.release.project_id == project)
    }

    fn title(&mut self, r: &Release) -> ApiResult<String> {
        let key = (r.provider_id.clone(), r.project_id.clone());
        if let Some(t) = self.titles.get(&key) {
            return Ok(t.clone());
        }
        let t = (self.sites)(&r.provider_id)?.project(&r.project_id)?.title;
        self.titles.insert(key, t.clone());
        Ok(t)
    }

    /// `by`: the picked plugin this one is for.
    fn add(&mut self, release: Release, by: &'a Choice, dependency: bool, depth: usize) -> ApiResult<()> {
        if depth > MAX_DEPTH || self.chosen.len() > MAX_ITEMS {
            return invalid("Too many dependencies");
        }
        let key = (release.provider_id.clone(), release.project_id.clone());
        if let Some(other) = self.chosen.get(&key) {
            return if other.id == release.id { Ok(()) } else { invalid(format!("Two versions of the same dependency are needed: {} and {}", other.version, release.version)) };
        }
        let own = self.picked(&key.0, &key.1);
        let (by, dependency) = (own.unwrap_or(by), dependency && own.is_none());
        let title = self.title(&release)?;
        // Picked from the other site: one jar of it is enough.
        if dependency && let Some(c) = self.picked.iter().find(|c| c.title.eq_ignore_ascii_case(&title)) {
            return self.add(c.release.clone(), c, false, depth + 1);
        }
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
                self.manual(Manual { name: title, url, unfit: false });
                return Ok(());
            }
            return invalid("This version can only be downloaded from its website");
        }
        self.chosen.insert(key, release.clone());
        for d in &release.dependencies {
            // Only the picked plugin's own optional dependencies were offered to the user.
            let wanted = by.release.id == release.id && by.release.provider_id == release.provider_id && by.optional.contains(&d.key());
            if d.incompatible || (!d.required && !wanted) {
                continue;
            }
            if !d.required {
                // One that does not work out is no reason to leave the plugin out.
                let before = (self.chosen.clone(), self.plan.clone());
                if let Err(e) = self.depend(&release, d, by, depth) {
                    (self.chosen, self.plan) = before;
                    self.plan.failed.push((self.name(&release, d), e.to_string()));
                }
                continue;
            }
            self.depend(&release, d, by, depth)?;
        }
        let replaces = linked.or(named).map(|p| (p.name.clone(), p.version.clone()));
        let fits = by.target.fits(&release.game_versions);
        self.plan.items.push(Item { release, title, replaces, dependency, fits });
        Ok(())
    }

    /// A dependency's title, or its id when its site does not answer.
    fn name(&self, of: &Release, d: &Dependency) -> String {
        let title = |p: &String| (self.sites)(&of.provider_id).and_then(|s| s.project(p)).ok().map(|p| p.title);
        d.project_id.as_ref().and_then(title).unwrap_or_else(|| d.label())
    }

    /// Add what `release` depends on.
    fn depend(&mut self, release: &Release, d: &Dependency, by: &'a Choice, depth: usize) -> ApiResult<()> {
        if d.manual() {
            let name = d.label();
            if !self.installed.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
                self.manual(Manual { name, url: d.external_url.clone().unwrap_or_default(), unfit: false });
            }
            return Ok(());
        }
        let site = (self.sites)(&release.provider_id)?;
        let failed = |e: ApiError| ApiError::Invalid(format!("Dependency {}: {e}", d.label()));
        let next = match (&d.project_id, &d.version_id) {
            (project, Some(v)) => site.release(project.as_deref(), v, &by.target).map_err(failed)?,
            (Some(p), None) => {
                let known = self.chosen.get(&(release.provider_id.clone(), p.clone()));
                match known.or(self.picked(&release.provider_id, p).map(|c| &c.release)) {
                    Some(r) => r.clone(),
                    None => {
                        let mut list = site.releases(p, &by.target).map_err(failed)?;
                        // Ticked by the user, who is warned about it.
                        for t in by.target.wider().iter().filter(|_| !d.required) {
                            if list.is_empty() {
                                list = site.releases(p, t).map_err(failed)?;
                            }
                        }
                        if list.is_empty() {
                            // Files for several platforms list what each of them needs, such as
                            // Fabric API for a jar that also runs on Paper: the user decides.
                            return if d.required { self.unfit(site, p) } else { invalid(tr("market.no_fit")) };
                        }
                        // Allowing test versions of a plugin is no wish for those of its dependencies.
                        let best = |r: &Release| (!by.target.fits(&r.game_versions), r.channel != Channel::Release);
                        list.into_iter().min_by_key(best).expect("not empty")
                    }
                }
            }
            (None, None) => return Ok(()),
        };
        self.add(next, by, true, depth + 1)
    }

    /// A required dependency without a version for this server, unless it is there already.
    fn unfit(&mut self, site: &dyn PluginProvider, project: &str) -> ApiResult<()> {
        let p = site.project(project)?;
        let there = |i: &Installed| {
            i.name.eq_ignore_ascii_case(&p.title) || i.link.as_ref().is_some_and(|l| l.provider == p.provider_id && l.project == p.id)
        };
        if !self.installed.iter().any(there) {
            self.manual(Manual { name: p.title, url: p.page, unfit: true });
        }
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

fn from_sites(id: &str) -> ApiResult<&'static dyn PluginProvider> {
    super::site(id).map(|s| s.as_ref())
}

/// Everything picked in one plan; a plugin that cannot be planned is left out and reported.
pub fn all(picked: &[Choice], installed: &[Installed]) -> Plan {
    all_with(&|id| from_sites(id), picked, installed)
}

fn all_with<'a>(sites: &'a Sites<'a>, picked: &'a [Choice], installed: &'a [Installed]) -> Plan {
    let mut p = Planner { sites, installed, picked, chosen: BTreeMap::new(), titles: HashMap::new(), plan: Plan::default() };
    for c in picked {
        let before = (p.chosen.clone(), p.plan.clone());
        if let Err(e) = p.add(c.release.clone(), c, false, 0).and_then(|()| p.check_conflicts()) {
            (p.chosen, p.plan) = before;
            p.plan.failed.push((c.release.file_name.clone(), e.to_string()));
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

    pub struct Fake(pub Vec<Release>);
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
        fn releases(&self, id: &str, t: &TargetEnvironment) -> ApiResult<Vec<Release>> {
            Ok(self.0.iter().filter(|r| r.project_id == id && r.matches(t)).cloned().collect())
        }
        fn resolve(&self, _: &Url) -> Option<ProjectReference> {
            None
        }
    }

    fn needs(mut r: Release, project: &str, required: bool, incompatible: bool) -> Release {
        r.dependencies.push(Dependency::new(Some(project.into()), None, required, incompatible).unwrap());
        r
    }

    pub fn there(name: &str, linked: Option<&str>) -> Installed {
        Installed {
            name: name.into(),
            file: format!("{name}.jar"),
            version: "0".into(),
            size: 1,
            sha512: name.into(),
            disabled: false,
            tests: false,
            link: linked.map(|r| Link { provider: "test".into(), project: name.to_lowercase(), release: r.into(), version: r.into(), published_at: r.parse().unwrap() }),
        }
    }

    fn pick(r: Release) -> Choice {
        let target = TargetEnvironment::new("paper", "1.21.4", vec![], false).unwrap();
        Choice { title: r.project_id.to_uppercase(), release: r, optional: vec![], target }
    }

    fn several(site: &Fake, picked: &[Choice], installed: &[Installed]) -> Plan {
        all_with(&|_| Ok(site as &dyn PluginProvider), picked, installed)
    }

    fn plan(site: &Fake, r: Release, installed: &[Installed], optional: bool) -> ApiResult<Plan> {
        let keys = r.dependencies.iter().filter(|_| optional).map(Dependency::key).collect();
        let p = several(site, &[Choice { optional: keys, ..pick(r) }], installed);
        match p.failed.first() {
            Some((_, e)) => invalid(e.clone()),
            None => Ok(p),
        }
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
        // None for this server: the user is asked, unless it is there already.
        let p = plan(&Fake(vec![]), a.clone(), &[], false).unwrap();
        assert!(p.needs_confirmation() && p.manual[0].unfit && p.manual[0].name == "B" && files(&p) == ["a-1.jar"]);
        assert!(plan(&Fake(vec![]), a, &[there("B", None)], false).unwrap().manual.is_empty());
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
        let bad = Release { download: None, ..release("a", "2") };
        let installed = [there("A", Some("1")), there("B", Some("1"))];
        let p = several(&Fake(vec![]), &[pick(bad), pick(release("b", "2"))], &installed);
        assert_eq!((files(&p), p.failed.len()), (vec!["b-2.jar"], 1));
        assert_eq!(p.items[0].replaces.as_ref().unwrap().0, "B");
    }

    #[test]
    fn picked_plugins_share_dependencies() {
        let site = Fake(vec![release("b", "5"), release("b", "4")]);
        let needs_b = |p: &str| pick(needs(release(p, "1"), "b", true, false));
        let p = several(&site, &[needs_b("a"), needs_b("c")], &[]);
        assert_eq!(files(&p), ["b-5.jar", "a-1.jar", "c-1.jar"]);
        // The picked version of a dependency wins, in either order, over the newest one, and
        // over a copy of unknown origin that would otherwise stay.
        for picked in [[needs_b("a"), pick(release("b", "4"))], [pick(release("b", "4")), needs_b("a")]] {
            let p = several(&site, &picked, &[there("B", None)]);
            assert_eq!((files(&p), p.kept.len(), p.failed.len()), (vec!["b-4.jar", "a-1.jar"], 0, 0));
            assert!(!p.items[0].dependency && p.items[0].replaces.is_some());
        }
        // Picked from another site under the same title: not taken twice.
        let other = Choice { title: "B".into(), ..pick(Release { provider_id: "other".into(), project_id: "bee".into(), ..release("bee", "9") }) };
        assert_eq!(files(&several(&site, &[needs_b("a"), other], &[])), ["bee-9.jar", "a-1.jar"]);
    }

    #[test]
    fn only_chosen_optional_dependencies_come_along() {
        // "o" itself offers "deep", which nobody was asked about.
        let site = Fake(vec![needs(release("o", "1"), "deep", false, false), release("deep", "1"), release("q", "1")]);
        let a = ["o", "q", "gone"].iter().fold(release("a", "1"), |r, d| needs(r, d, false, false));
        let with = |keys: &[&str]| several(&site, &[Choice { optional: keys.iter().map(|s| s.to_string()).collect(), ..pick(a.clone()) }], &[]);
        assert_eq!(files(&with(&[])), ["a-1.jar"]);
        assert_eq!(files(&with(&["o"])), ["o-1.jar", "a-1.jar"]);
        // One without a version for this server is named; the plugin still goes in.
        let p = with(&["gone", "q"]);
        assert_eq!((files(&p), p.failed.len(), p.failed[0].0.as_str()), (vec!["q-1.jar", "a-1.jar"], 1, "GONE"));
        assert!(!p.needs_confirmation());
    }

    #[test]
    fn files_for_other_versions_need_a_confirmation() {
        let old = |p: &str, id: &str| Release { game_versions: vec!["1.20.1".into()], ..release(p, id) };
        let site = Fake(vec![old("o", "9"), old("b", "9"), release("b", "5")]);
        // Optional and ticked: taken with a warning. Required: the user is told, nothing is taken.
        let p = plan(&site, needs(release("a", "1"), "o", false, false), &[], true).unwrap();
        assert!(files(&p) == ["o-9.jar", "a-1.jar"] && !p.items[0].fits && p.items[1].fits && p.needs_confirmation());
        let p = plan(&site, needs(release("a", "1"), "o", true, false), &[], false).unwrap();
        assert!(files(&p) == ["a-1.jar"] && p.manual[0].unfit);
        // Asked for in the search: one that fits still wins over a newer one that does not.
        let mut a = pick(needs(needs(old("a", "1"), "b", true, false), "o", true, false));
        a.target = a.target.with_any_version(true);
        let p = several(&site, &[a], &[]);
        assert_eq!((files(&p), p.items[2].fits), (vec!["b-5.jar", "o-9.jar", "a-1.jar"], false));
    }

    #[test]
    fn dependencies_prefer_releases() {
        let beta = |id: &str| Release { channel: Channel::Beta, ..release("b", id) };
        let a = needs(release("a", "1"), "b", true, false);
        let mut a = pick(a);
        a.target = a.target.with_tests(true);
        let p = |list: Vec<Release>| files(&several(&Fake(list), &[a.clone()], &[])).join(" ");
        assert_eq!(p(vec![beta("9"), release("b", "5")]), "b-5.jar a-1.jar");
        assert_eq!(p(vec![beta("9"), beta("8")]), "b-9.jar a-1.jar");
    }

    #[test]
    fn picked_plugins_that_exclude_each_other() {
        let a = needs(release("a", "1"), "x", false, true);
        let p = several(&Fake(vec![]), &[pick(a), pick(release("x", "1")), pick(release("y", "1"))], &[]);
        assert_eq!((files(&p), p.failed[0].0.as_str()), (vec!["a-1.jar", "y-1.jar"], "x-1.jar"));
    }
}
