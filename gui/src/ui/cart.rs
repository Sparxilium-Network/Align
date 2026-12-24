//! The cart dialog's rows: each picked plugin with its page and what it can bring along.

use std::collections::HashMap;

use crate::{
    CartDep, CartRow,
    market::{self, Fit, Installed, api::{Dependency, Project, Release, TargetEnvironment}, images::Pixels, plan::Choice},
    model,
    state::State,
    text::i18n::{tr, trf},
    ui::view,
    worker::market::channel,
};

/// What the rows are made from; the rows themselves hold pictures and belong to the UI thread.
pub struct Cart {
    picked: Vec<Choice>,
    installed: Vec<Installed>,
    /// By site and project id.
    projects: HashMap<(String, String), (Project, Option<Pixels>)>,
    fits: HashMap<(String, String, TargetEnvironment), Fit>,
}

impl Cart {
    pub fn of(st: &State) -> Self {
        let m = &st.market;
        let picked = st.selected.as_ref().and_then(|k| m.carts.get(k)).cloned().unwrap_or_default();
        let ids = picked.iter().flat_map(Choice::projects);
        let projects = ids
            .filter_map(|id| {
                let p = m.projects.get(&id)?.clone()?;
                let picture = p.icon.as_ref().and_then(|u| m.images.get(u)).cloned();
                Some((id, (p, picture)))
            })
            .collect();
        let fits = picked.iter().flat_map(Choice::open_dependencies).filter_map(|id| Some((id.clone(), m.fits.get(&id)?.clone()?))).collect();
        let installed = if picked.is_empty() { Vec::new() } else { market::installed(&st.plugins.list, &m.links) };
        Self { picked, installed, projects, fits }
    }

    pub fn rows(&self) -> Vec<CartRow> {
        self.picked.iter().map(|c| self.row(c)).collect()
    }

    fn row(&self, c: &Choice) -> CartRow {
        let r = &c.release;
        let found = self.projects.get(&(r.provider_id.clone(), r.project_id.clone()));
        let project = found.map(|(p, _)| p);
        let picture = found.and_then(|(_, i)| i.clone());
        let site = market::site(&r.provider_id).map_or(r.provider_id.as_str(), |s| s.name());
        let version = [r.version.as_str(), channel(r.channel)].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · ");
        let deps = |required: bool| r.dependencies.iter().filter(|d| !d.incompatible && d.required == required).map(|d| self.dep(c, d)).collect::<Vec<_>>();
        CartRow {
            title: c.title.as_str().into(),
            letter: letter(&c.title),
            has_picture: picture.is_some(),
            picture: picture.map(slint::Image::from_rgba8).unwrap_or_default(),
            author: project.map(|p| p.author.as_str()).unwrap_or_default().into(),
            description: project.map(|p| view::shorten(&p.description, 600)).unwrap_or_default().into(),
            page: project.map(|p| p.page.as_str()).unwrap_or_default().into(),
            version: version.into(),
            site: site.into(),
            published: view::fmt_date(r.published_at).into(),
            size: if r.size == 0 { Default::default() } else { view::fmt_size(r.size).into() },
            warning: if c.target.fits(&r.game_versions) { Default::default() } else { view::other_version(r, &c.target).into() },
            needs: model(deps(true)),
            optional: model(deps(false)),
        }
    }

    fn dep(&self, c: &Choice, d: &Dependency) -> CartDep {
        let site = &c.release.provider_id;
        let found = d.project_id.as_ref().and_then(|p| self.projects.get(&(site.clone(), p.clone())));
        let picture = found.and_then(|(_, i)| i.clone());
        let title = found.map_or_else(|| d.label(), |(p, _)| p.title.clone());
        let same = |provider: &str, project: &str| provider == site && Some(project) == d.project_id.as_deref();
        let is = |r: &Release| same(&r.provider_id, &r.project_id);
        let there = |p: &Installed| p.name.eq_ignore_ascii_case(&title) || p.link.as_ref().is_some_and(|l| same(&l.provider, &l.project));
        let fit = d.project_id.as_ref().and_then(|p| self.fits.get(&(site.clone(), p.clone(), c.target.clone())));
        let mut choosable = false;
        let mut warn = false;
        let state: String = if self.picked.iter().any(|c| is(&c.release)) {
            tr("cart.in_cart").into()
        } else if self.installed.iter().any(there) {
            tr("cart.installed").into()
        } else if d.manual() {
            tr("cart.by_hand").into()
        } else {
            choosable = !d.required;
            match fit {
                None | Some(Fit::Here) => String::new(),
                Some(Fit::Other(versions)) => {
                    warn = true;
                    trf("market.made_for", &[("versions", versions)])
                }
                Some(Fit::Tests) => {
                    warn = true;
                    tr("cart.only_tests").into()
                }
                Some(Fit::Nothing) => {
                    choosable = false;
                    warn = d.required;
                    tr("cart.nothing").into()
                }
            }
        };
        CartDep {
            key: d.key().into(),
            letter: letter(&title),
            title: title.into(),
            description: found.map(|(p, _)| view::shorten(&p.description, 200)).unwrap_or_default().into(),
            page: found.map(|(p, _)| p.page.clone()).or(d.external_url.clone()).unwrap_or_default().into(),
            has_picture: picture.is_some(),
            picture: picture.map(slint::Image::from_rgba8).unwrap_or_default(),
            state: state.into(),
            choosable,
            warn,
            chosen: c.optional.contains(&d.key()),
        }
    }
}

fn letter(title: &str) -> slint::SharedString {
    title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::plan::tests::{release, there};
    use slint::Model;

    #[test]
    fn rows_say_what_can_be_chosen() {
        let dep = |p: &str, required| Dependency::new(Some(p.into()), None, required, false).unwrap();
        let mut r = release("a", "1");
        r.dependencies = vec![
            dep("need", true),
            dep("free", false),
            dep("here", false),
            dep("b", false),
            dep("old", false),
            dep("mod", false),
            Dependency::named(None, None, Some("Web".into()), Some("https://w".into()), false, false).unwrap(),
            Dependency::new(Some("enemy".into()), None, false, true).unwrap(),
        ];
        let target = TargetEnvironment::new("paper", "1.21.4", vec![], false).unwrap();
        let pick = |release: Release, optional: &[&str]| Choice { title: release.project_id.clone(), release, optional: optional.iter().map(|s| s.to_string()).collect(), target: target.clone() };
        let project = Project { provider_id: "test".into(), id: "free".into(), title: "Free one".into(), author: String::new(), description: "d".into(), page: "https://x/free".into(), icon: None };
        let cart = Cart {
            picked: vec![pick(r, &["free"]), pick(release("b", "1"), &[])],
            installed: vec![there("Here", Some("1"))],
            projects: HashMap::from([(("test".into(), "free".into()), (project, None))]),
            fits: [("free", Fit::Here), ("old", Fit::Other("1.20".into())), ("mod", Fit::Nothing)].into_iter().map(|(p, f)| (("test".into(), p.into(), target.clone()), f)).collect(),
        };
        let rows = cart.rows();
        assert_eq!(rows[0].needs.iter().map(|d| (d.title.to_string(), d.choosable)).collect::<Vec<_>>(), [("need".to_string(), false)]);
        let got: Vec<_> = rows[0].optional.iter().map(|d| (d.title.to_string(), d.choosable, d.chosen, d.state.is_empty())).collect();
        let want = [("Free one", true, true, true), ("here", false, false, false), ("b", false, false, false), ("old", true, false, false), ("mod", false, false, false), ("Web", false, false, false)];
        assert_eq!(got, want.map(|(t, a, b, c)| (t.to_string(), a, b, c)));
        assert_eq!(rows[0].optional.row_data(5).unwrap().page.as_str(), "https://w");
        assert_eq!(rows[1].optional.row_count(), 0);
    }
}
