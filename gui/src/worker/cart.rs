//! The plugin cart: versions picked for an instance, planned and installed together. Every
//! instance has its own cart; carts last until the program closes.

use crate::{
    i18n::{tr, trf},
    market::{
        self,
        links::Link,
        plan::{self, Choice},
    },
    msg::Events,
    state::State,
    worker::market::{MarketEvent, spawn, target},
};

pub enum CartCmd {
    /// version of the open project, with its optional dependencies
    Add(usize, bool),
    /// position in the cart
    Remove(usize),
    /// Take out the open project.
    RemoveOpen,
    Clear,
    /// Work out what installing the whole cart does.
    Review,
}

fn same_project(c: &Choice, provider: &str, project: &str) -> bool {
    c.release.provider_id == provider && c.release.project_id == project
}

pub fn command(st: &mut State, ev: &Events, cmd: CartCmd) {
    let Some(key) = st.selected.clone() else { return };
    st.market.dirty = true;
    (st.market.note, st.market.error) = (String::new(), false);
    match cmd {
        CartCmd::Add(i, optional) => add(st, i, optional),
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
        CartCmd::Review => review(st, ev, key),
    }
}

/// Another version of a project already in the cart takes its place.
fn add(st: &mut State, i: usize, optional: bool) {
    let m = &mut st.market;
    let Some((row, releases)) = &m.open else { return };
    let (Some(p), Some(r), Some(target)) = (m.rows.get(*row), releases.get(i), m.target.clone()) else { return };
    if r.download.is_none() {
        (m.note, m.error) = (tr("market.website_only").into(), true);
        return;
    }
    let choice = Choice { release: r.clone(), title: p.title.clone(), optional, target };
    let cart = m.carts.entry(m.key.clone()).or_default();
    match cart.iter_mut().find(|c| same_project(c, &p.provider_id, &p.id)) {
        Some(c) => *c = choice,
        None => cart.push(choice),
    }
}

fn review(st: &mut State, ev: &Events, key: String) {
    let picked = st.market.carts.get(&key).cloned().unwrap_or_default();
    if picked.is_empty() {
        return;
    }
    // Picked for the core the instance had then.
    let old: Vec<&str> = picked
        .iter()
        .filter(|c| target(st, &key, c.target.allow_prereleases).as_ref() != Ok(&c.target))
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
        command(&mut st, &tx, CartCmd::Add(0, false));
        command(&mut st, &tx, CartCmd::Add(1, false));
        assert_eq!(picked(&st, "s/one"), ["a-1.jar"]);
        // Only on the website: refused with a note.
        command(&mut st, &tx, CartCmd::Add(2, false));
        assert!(st.market.error && picked(&st, "s/one") == ["a-1.jar"]);
        open(&mut st, "s/two", "b");
        command(&mut st, &tx, CartCmd::Add(0, false));
        command(&mut st, &tx, CartCmd::RemoveOpen);
        assert!(picked(&st, "s/two").is_empty());
        // Back at the first one its cart is still there.
        open(&mut st, "s/one", "b");
        command(&mut st, &tx, CartCmd::Add(0, false));
        assert_eq!(picked(&st, "s/one"), ["a-1.jar", "b-2.jar"]);
        installed(&mut st, "s/one", &[("x".into(), Link::of(&release("a", "1"))), ("y".into(), Link::of(&release("b", "9")))]);
        assert_eq!(picked(&st, "s/one"), ["b-2.jar"]);
        // The instance is gone or runs something else now: nothing is planned.
        command(&mut st, &tx, CartCmd::Review);
        assert!(st.market.error && !st.market.busy);
        command(&mut st, &tx, CartCmd::Remove(5));
        command(&mut st, &tx, CartCmd::Remove(0));
        assert!(picked(&st, "s/one").is_empty());
    }
}
