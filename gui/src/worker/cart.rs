//! The plugin cart: versions picked for an instance, planned and installed together. Every
//! instance has its own cart; carts last until the program closes.

use crate::{
    market::{self, links::Link, plan::{self, Choice}},
    msg::Events,
    state::State,
    text::i18n::{tr, trf},
    worker::market::{MarketEvent, spawn, target},
};

/// What to do when the cart already has a plugin of the same name from the other site.
#[derive(Clone, Copy, PartialEq)]
pub enum Twin {
    /// Add nothing yet and ask.
    Ask,
    /// Take the new one instead.
    Replace,
    /// Keep both: the user says they are different plugins.
    Both,
}

pub enum CartCmd {
    /// version of the open project
    Add(usize, Twin),
    /// position in the cart
    Remove(usize),
    /// Take out the open project.
    RemoveOpen,
    Clear,
    /// The cart was opened: ask again about projects whose site did not answer.
    Look,
    /// position in the cart, key of its optional dependency, install it too
    Optional(usize, String, bool),
    /// Work out what installing the whole cart does.
    Review,
}

fn same_project(c: &Choice, provider: &str, project: &str) -> bool {
    c.release.provider_id == provider && c.release.project_id == project
}

/// Sites write the same name differently ("Vein Miner", "Vein-Miner").
fn same_title(a: &str, b: &str) -> bool {
    let letters = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    a == b || (letters(a) == letters(b) && !letters(a).is_empty())
}

pub fn command(st: &mut State, ev: &Events, cmd: CartCmd) {
    let Some(key) = st.selected.clone() else { return };
    st.market.dirty = true;
    (st.market.note, st.market.error) = (String::new(), false);
    st.market.twin.clear();
    match cmd {
        CartCmd::Add(i, twin) => add(st, i, twin),
        CartCmd::Remove(i) => {
            if let Some(c) = st.market.carts.get_mut(&key).filter(|c| i < c.len()) {
                c.remove(i);
            }
        }
        CartCmd::RemoveOpen => {
            let m = &mut st.market;
            if let Some(p) = m.open.as_ref().and_then(|(i, _)| m.rows.get(*i))
                && let Some(c) = m.carts.get_mut(&key)
            {
                c.retain(|c| !same_project(c, &p.provider_id, &p.id));
            }
        }
        CartCmd::Clear => {
            st.market.carts.remove(&key);
        }
        CartCmd::Look => {
            let m = &mut st.market;
            for id in m.carts.get(&key).into_iter().flatten().flat_map(Choice::projects) {
                if m.projects.get(&id).is_some_and(Option::is_none) {
                    m.projects.remove(&id);
                }
            }
            m.fits.retain(|_, f| f.is_some());
        }
        CartCmd::Optional(i, dep, on) => {
            if let Some(c) = st.market.carts.get_mut(&key).and_then(|c| c.get_mut(i)) {
                c.optional.retain(|d| *d != dep);
                if on {
                    c.optional.push(dep);
                }
            }
        }
        CartCmd::Review => review(st, ev, key),
    }
}

/// Another version of a project already in the cart takes its place.
fn add(st: &mut State, i: usize, twin: Twin) {
    let m = &mut st.market;
    let Some((row, releases)) = &m.open else { return };
    let (Some(p), Some(r), Some(target)) = (m.rows.get(*row), releases.get(i), m.target.clone()) else { return };
    if r.download.is_none() {
        (m.note, m.error) = (tr("market.website_only").into(), true);
        return;
    }
    let mut choice = Choice { release: r.clone(), title: p.title.clone(), optional: vec![], target };
    m.projects.insert((p.provider_id.clone(), p.id.clone()), Some(p.clone()));
    let cart = m.carts.entry(m.key.clone()).or_default();
    if let Some(c) = cart.iter_mut().find(|c| same_project(c, &p.provider_id, &p.id)) {
        // What was chosen with the other version stays, if this one offers it too.
        choice.optional = std::mem::take(&mut c.optional);
        choice.optional.retain(|k| r.dependencies.iter().any(|d| d.key() == *k));
        *c = choice;
        return;
    }
    let is_twin = |c: &Choice| c.release.provider_id != p.provider_id && same_title(&c.title, &p.title);
    match (twin, cart.iter().find(|c| is_twin(c))) {
        (Twin::Ask, Some(c)) => {
            let site = market::site(&c.release.provider_id).map_or(c.release.provider_id.as_str(), |s| s.name());
            m.twin = trf("market.twin", &[("plugin", &c.title), ("site", &site)]);
            return;
        }
        (Twin::Replace, _) => cart.retain(|c| !is_twin(c)),
        _ => {}
    }
    cart.push(choice);
}

fn review(st: &mut State, ev: &Events, key: String) {
    let picked = st.market.carts.get(&key).cloned().unwrap_or_default();
    if picked.is_empty() {
        return;
    }
    // Picked for the core the instance had then.
    let old: Vec<&str> = picked
        .iter()
        .filter(|c| target(st, &key, c.target.allow_prereleases).map(|t| t.with_any_version(c.target.any_version)).as_ref() != Ok(&c.target))
        .map(|c| c.title.as_str())
        .collect();
    if !old.is_empty() {
        (st.market.note, st.market.error) = (trf("market.core_changed", &[("plugins", &old.join(", "))]), true);
        return;
    }
    let list = market::installed(&st.plugins.list, &st.market.links);
    let m = &mut st.market;
    m.seq += 1;
    m.busy = true;
    m.note = tr("market.planning").into();
    let seq = m.seq;
    spawn(ev, move || MarketEvent::Plan(seq, key, plan::all(&picked, &list), true));
}

/// What was installed leaves the cart; the rest stays for another try.
pub fn installed(st: &mut State, key: &str, done: &[(String, Link)]) {
    if let Some(c) = st.market.carts.get_mut(key) {
        c.retain(|c| !done.iter().any(|(_, l)| same_project(c, &l.provider, &l.project) && l.release == c.release.id));
        st.market.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::market::{
        api::{Project, TargetEnvironment},
        plan::tests::release,
    };

    #[test]
    fn carts_belong_to_an_instance_and_empty_as_plugins_arrive() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut st = State::default();
        let open = |st: &mut State, key: &str, project: &str| {
            st.select(key.into());
            let m = &mut st.market;
            m.key = key.into();
            m.target = TargetEnvironment::new("paper", "1.21.4", vec![], false).ok();
            m.rows = vec![Project {
                provider_id: "test".into(),
                id: project.into(),
                title: project.into(),
                author: String::new(),
                description: String::new(),
                page: String::new(),
                icon: None,
            }];
            let web = crate::market::api::Release { download: None, ..release(project, "3") };
            m.open = Some((0, vec![release(project, "2"), release(project, "1"), web]));
        };
        let picked = |st: &State, key: &str| st.market.carts.get(key).map_or(vec![], |c| c.iter().map(|c| c.release.file_name.clone()).collect());
        open(&mut st, "s/one", "a");
        command(&mut st, &tx, CartCmd::Add(0, Twin::Ask));
        command(&mut st, &tx, CartCmd::Add(1, Twin::Ask));
        assert_eq!(picked(&st, "s/one"), ["a-1.jar"]);
        // Only on the website: refused with a note.
        command(&mut st, &tx, CartCmd::Add(2, Twin::Ask));
        assert!(st.market.error && picked(&st, "s/one") == ["a-1.jar"]);
        open(&mut st, "s/two", "b");
        command(&mut st, &tx, CartCmd::Add(0, Twin::Ask));
        command(&mut st, &tx, CartCmd::RemoveOpen);
        assert!(picked(&st, "s/two").is_empty());
        // Back at the first one its cart is still there.
        open(&mut st, "s/one", "b");
        command(&mut st, &tx, CartCmd::Add(0, Twin::Ask));
        assert_eq!(picked(&st, "s/one"), ["a-1.jar", "b-2.jar"]);
        installed(&mut st, "s/one", &[("x".into(), Link::of(&release("a", "1"))), ("y".into(), Link::of(&release("b", "9")))]);
        assert_eq!(picked(&st, "s/one"), ["b-2.jar"]);
        // An optional dependency chosen in the cart; another version without it drops the choice.
        let dep = crate::market::api::Dependency::new(Some("o".into()), None, false, false).unwrap();
        st.market.open.as_mut().unwrap().1[1].dependencies.push(dep);
        let optional = |st: &State| st.market.carts["s/one"][0].optional.join(" ");
        command(&mut st, &tx, CartCmd::Add(1, Twin::Ask));
        command(&mut st, &tx, CartCmd::Optional(0, "o".into(), true));
        command(&mut st, &tx, CartCmd::Optional(0, "o".into(), true));
        assert_eq!(optional(&st), "o");
        command(&mut st, &tx, CartCmd::Add(1, Twin::Ask));
        assert_eq!(optional(&st), "o");
        command(&mut st, &tx, CartCmd::Add(0, Twin::Ask));
        assert_eq!((optional(&st), picked(&st, "s/one")), (String::new(), vec!["b-2.jar".to_string()]));
        // The same name from another site: asked first, then replaced or kept next to it.
        let other_site = |st: &mut State| {
            st.market.rows[0].provider_id = "other".into();
            st.market.rows[0].title = "-B".into();
            for r in &mut st.market.open.as_mut().unwrap().1 {
                r.provider_id = "other".into();
            }
        };
        other_site(&mut st);
        let sites = |st: &State| st.market.carts["s/one"].iter().map(|c| c.release.provider_id.clone()).collect::<Vec<_>>();
        command(&mut st, &tx, CartCmd::Add(1, Twin::Ask));
        assert!(!st.market.twin.is_empty() && sites(&st) == ["test"]);
        command(&mut st, &tx, CartCmd::Add(1, Twin::Both));
        assert!(st.market.twin.is_empty() && sites(&st) == ["test", "other"]);
        // Changing the version afterwards does not ask again.
        command(&mut st, &tx, CartCmd::Add(0, Twin::Ask));
        assert!(st.market.twin.is_empty() && picked(&st, "s/one") == ["b-2.jar", "b-2.jar"]);
        command(&mut st, &tx, CartCmd::Remove(1));
        command(&mut st, &tx, CartCmd::Add(0, Twin::Replace));
        assert_eq!(sites(&st), ["other"]);
        // The instance is gone or runs something else now: nothing is planned.
        command(&mut st, &tx, CartCmd::Review);
        assert!(st.market.error && !st.market.busy);
        command(&mut st, &tx, CartCmd::Remove(5));
        command(&mut st, &tx, CartCmd::Remove(0));
        assert!(picked(&st, "s/one").is_empty());
    }
}
