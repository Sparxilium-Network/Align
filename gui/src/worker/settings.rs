//! Settings of an instance: jar or version, memory, Java, JVM options, autostart. The agent does
//! not check whether a jar suits the instance; the warnings here tell what may go wrong.

use serde_json::{Value, json};

use crate::{
    msg::{Event, Events, split_key},
    state::{Setup, State},
    text::i18n::{tr, trf},
};

/// Paper's recommended options (Aikar's flags), without those that depend on the heap size.
const AIKAR: &str = "-XX:+UseG1GC -XX:+ParallelRefProcEnabled -XX:MaxGCPauseMillis=200 -XX:+UnlockExperimentalVMOptions \
    -XX:+DisableExplicitGC -XX:+AlwaysPreTouch -XX:G1HeapWastePercent=5 -XX:G1MixedGCCountTarget=4 \
    -XX:G1MixedGCLiveThresholdPercent=90 -XX:G1RSetUpdatingPauseTimePercent=5 -XX:SurvivorRatio=32 \
    -XX:+PerfDisableSharedMem -XX:MaxTenuringThreshold=1 -Dusing.aikars.flags=https://mcflags.emc.gs -Daikars.new.flags=true";
const AIKAR_SMALL: &str = "-XX:G1NewSizePercent=30 -XX:G1MaxNewSizePercent=40 -XX:G1HeapRegionSize=8M \
    -XX:G1ReservePercent=20 -XX:InitiatingHeapOccupancyPercent=15";
const AIKAR_LARGE: &str = "-XX:G1NewSizePercent=40 -XX:G1MaxNewSizePercent=50 -XX:G1HeapRegionSize=16M \
    -XX:G1ReservePercent=15 -XX:InitiatingHeapOccupancyPercent=20";
/// What Velocity's documentation recommends.
const VELOCITY: &str = "-XX:+UseG1GC -XX:G1HeapRegionSize=4M -XX:+UnlockExperimentalVMOptions \
    -XX:+ParallelRefProcEnabled -XX:+AlwaysPreTouch -XX:MaxInlineLevel=15";

/// Options of a preset; `None` when this Java has no ZGC.
fn preset(name: &str, java: u32, memory: &str) -> Option<String> {
    let megabytes = |m: &str| {
        let m = m.trim().to_ascii_lowercase();
        let n: u64 = m.trim_end_matches(['g', 'm']).parse().unwrap_or(0);
        if m.ends_with('g') { n * 1024 } else { n }
    };
    Some(match name {
        "g1" => "-XX:+UseG1GC".into(),
        "aikar" => format!("{AIKAR} {}", if megabytes(memory) > 12 * 1024 { AIKAR_LARGE } else { AIKAR_SMALL }),
        "velocity" => VELOCITY.into(),
        // Generations are an option in 21 to 22 and always on since 24.
        "zgc" if java == 21 => "-XX:+UseZGC -XX:+ZGenerational".into(),
        "zgc" if java >= 17 => "-XX:+UseZGC".into(),
        "zgc" => return None,
        _ => "-server".into(),
    })
}

/// Put a preset in place of an earlier one; the user's other options stay.
fn with_preset(now: &str, add: &str) -> String {
    /// "-XX:+Name", "-XX:Name=5", "-Dname=x" without sign and value
    fn name(arg: &str) -> &str {
        let a = arg.strip_prefix("-XX:").map_or(arg, |a| a.trim_start_matches(['+', '-']));
        a.split('=').next().unwrap_or(a)
    }
    let ours = [AIKAR, AIKAR_SMALL, VELOCITY, "ZGenerational"].join(" ");
    let gc = |a: &str| (name(a).starts_with("Use") && name(a).ends_with("GC")) || ours.split_whitespace().any(|o| name(o) == name(a));
    let (first, rest): (&str, _) = if add == "-server" { (add, "") } else { ("", add) };
    let kept = now.split_whitespace().filter(|a| if rest.is_empty() { *a != first } else { !gc(a) });
    std::iter::once(first).chain(kept).chain(rest.split_whitespace()).filter(|a| !a.is_empty()).collect::<Vec<_>>().join(" ")
}

pub const JAVAS: [&str; 5] = ["8", "11", "17", "21", "25"];

/// What the dialog holds. Jar: its place in the list; Java: "auto" or a version.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Form {
    pub jar: usize,
    pub memory: String,
    pub java: String,
    pub jvm_args: String,
    pub autostart: bool,
}

/// Each names the instance by its key.
pub enum SetupCmd {
    Load(String),
    /// place of the chosen jar, Java
    Pick(String, usize, String),
    Save(String, Form),
    /// name of the preset
    Preset(String, String, Form),
}

pub fn command(st: &mut State, ev: &Events, cmd: SetupCmd) {
    match cmd {
        SetupCmd::Load(key) => {
            st.setup = Setup { key: key.clone(), busy: true, dirty: true, ..Default::default() };
            let Some((h, name)) = st.target(&key) else { return };
            let ev = ev.clone();
            tokio::spawn(async move {
                let r = h.call_json("instance_jars", json!({"name": name})).await;
                let _ = ev.send(Event::Jars(key, r));
            });
        }
        SetupCmd::Pick(key, jar, java) if st.setup.key == key => {
            st.setup.warnings = match (st.instance(&key), st.setup.jars.get(jar)) {
                (Some(i), Some(j)) => warnings(i, j, &java),
                _ => vec![],
            };
            st.setup.dirty = true;
        }
        SetupCmd::Pick(..) => {}
        SetupCmd::Preset(key, name, form) => {
            let s = &mut st.setup;
            if s.key != key {
                return;
            }
            // "auto" becomes what the chosen jar needs.
            let java = form.java.parse().ok().or_else(|| s.jars.get(form.jar)?["java"].as_str()?.parse().ok()).unwrap_or(0);
            (s.dirty, s.error) = (true, false);
            s.note.clear();
            match preset(&name, java, &form.memory) {
                Some(add) => s.jvm = Some(with_preset(&form.jvm_args, &add)),
                None => (s.error, s.note) = (true, tr("setup.no_zgc").into()),
            }
        }
        SetupCmd::Save(key, form) => save(st, ev, key, &form),
    }
}

pub fn listed(st: &mut State, key: String, r: Result<Value, String>) {
    if st.setup.key != key {
        return;
    }
    let form = st.instance(&key).map(|i| {
        let text = |k: &str| i[k].as_str().unwrap_or("").to_string();
        (text("core_jar"), Form {
            jar: 0,
            memory: text("memory"),
            java: text("java"),
            jvm_args: text("jvm_args"),
            autostart: i["autostart"] == true,
        })
    });
    let s = &mut st.setup;
    (s.busy, s.dirty) = (false, true);
    match (r, form) {
        (Ok(v), Some((jar, mut form))) => {
            s.jars = v.as_array().cloned().unwrap_or_default();
            // The jar in use may be gone: listed first, so that nothing changes unasked.
            if !s.jars.iter().any(|j| j["core_jar"] == jar.as_str()) {
                s.jars.insert(0, json!({"core_jar": jar}));
            }
            form.jar = s.jars.iter().position(|j| j["core_jar"] == jar.as_str()).unwrap_or(0);
            s.fill = Some(form);
        }
        (Err(e), _) => {
            s.error = true;
            s.note = if e.contains("tool not found") { tr("market.old_agent").into() } else { e };
        }
        (_, None) => {}
    }
}

/// Only what differs from the instance: most of it needs a stopped server.
fn changes(i: &Value, jars: &[Value], f: &Form) -> Value {
    let mut out = json!({});
    let jar = jars.get(f.jar).map_or(&Value::Null, |j| &j["core_jar"]);
    if jar.is_string() && *jar != i["core_jar"] {
        out["core_jar"] = jar.clone();
    }
    let texts = [("memory", f.memory.trim()), ("java", f.java.as_str()), ("jvm_args", f.jvm_args.trim())];
    for (k, v) in texts {
        if v != i[k].as_str().unwrap_or("") {
            out[k] = json!(v);
        }
    }
    if i["autostart"] != f.autostart {
        out["autostart"] = json!(f.autostart);
    }
    out
}

fn save(st: &mut State, ev: &Events, key: String, form: &Form) {
    let Some((h, name)) = st.target(&key) else { return };
    let Some(i) = st.instance(&key).filter(|_| st.setup.key == key) else { return };
    let mut args = changes(i, &st.setup.jars, form);
    let s = &mut st.setup;
    s.dirty = true;
    if args.as_object().is_some_and(|a| a.is_empty()) {
        s.done = true;
        return;
    }
    args["name"] = json!(name);
    (s.busy, s.error, s.note) = (true, false, tr("setup.saving").into());
    let ev = ev.clone();
    tokio::spawn(async move {
        let r = h.call("instance_update", args).await;
        let _ = ev.send(Event::SetupSaved(key, r));
    });
}

pub fn saved(st: &mut State, key: String, r: Result<String, String>) {
    let name = split_key(&key).1.to_string();
    let here = st.setup.key == key;
    if here {
        (st.setup.busy, st.setup.dirty) = (false, true);
        st.setup.note.clear();
    }
    match r {
        Ok(_) => {
            st.message = trf("setup.saved", &[("name", &name)]);
            st.setup.done = here;
        }
        Err(e) => {
            st.message = format!("{name}: {e}");
            if here {
                (st.setup.error, st.setup.note) = (true, e);
            }
        }
    }
}

/// "1.21.4" -> [1, 21, 4]
fn number(version: &str) -> Vec<u32> {
    version.split(['.', '-']).map(|n| n.parse().unwrap_or(0)).collect()
}

/// What may go wrong when the instance runs this jar with this Java ("auto" = what the jar needs).
fn warnings(instance: &Value, jar: &Value, java: &str) -> Vec<String> {
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    let (from, to) = (text(instance, "software"), text(jar, "software"));
    let (old, new) = (text(instance, "software_version"), text(jar, "software_version"));
    let mut out: Vec<String> = Vec::new();
    if instance["core_jar"] != jar["core_jar"] {
        let versions = [("old", &old as &dyn std::fmt::Display), ("new", &new)];
        let proxy = instance["kind"] == "velocity";
        if to.is_empty() {
            out.push(tr("setup.warn_unknown").into());
        } else if proxy != (to == "velocity") {
            out.push(tr("setup.warn_kind").into());
        } else {
            if !proxy && !old.is_empty() {
                match number(&new).cmp(&number(&old)) {
                    std::cmp::Ordering::Less => out.push(trf("setup.warn_older", &versions)),
                    std::cmp::Ordering::Greater => out.push(trf("setup.warn_newer", &versions)),
                    std::cmp::Ordering::Equal => {}
                }
            }
            if to == "folia" && from != "folia" {
                out.push(tr("setup.warn_folia").into());
            }
            if (&from, &old) != (&to, &new) {
                out.push(tr("setup.warn_plugins").into());
            }
        }
    }
    let needed = text(jar, "java");
    if let (Ok(have), Ok(need)) = (java.parse::<u32>(), needed.parse::<u32>())
        && have < need
        && !to.is_empty()
    {
        out.push(trf("setup.warn_java", &[("need", &need), ("have", &have)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jar(name: &str, software: &str, version: &str) -> Value {
        json!({"core_jar": name, "software": software, "software_version": version, "java": "21"})
    }

    #[test]
    fn warns_about_what_may_go_wrong() {
        let i = json!({"core_jar": "a", "kind": "server", "software": "paper", "software_version": "1.21.4"});
        let count = |j: Value, java: &str| warnings(&i, &j, java).len();
        assert_eq!(count(jar("a", "paper", "1.21.4"), "auto"), 0, "unchanged");
        assert_eq!(count(jar("b", "paper", "1.21.4"), "auto"), 0, "another build");
        assert_eq!(count(jar("a", "paper", "1.21.4"), "17"), 1, "old Java");
        assert_eq!(count(jar("b", "folia", "1.21.4"), "21"), 2);
        assert_eq!(count(json!({"core_jar": "local:x.jar", "java": "25"}), "8"), 1, "unknown jar");
        let one = |j: Value| warnings(&i, &j, "auto").remove(0);
        assert_eq!(one(jar("b", "velocity", "3.4.0")), tr("setup.warn_kind"));
        let v = |new: &str| [("old", "1.21.4"), ("new", new)].map(|(k, v)| (k, v.to_string()));
        for (new, key) in [("1.21.11", "setup.warn_newer"), ("26.3", "setup.warn_newer"), ("1.9", "setup.warn_older")] {
            let v = v(new);
            assert_eq!(one(jar("b", "paper", new)), trf(key, &[(v[0].0, &v[0].1), (v[1].0, &v[1].1)]));
        }
    }

    #[test]
    fn presets_replace_each_other() {
        let zgc = preset("zgc", 21, "2G").unwrap();
        assert_eq!(with_preset("-Xss2M -XX:+UseG1GC", &zgc), "-Xss2M -XX:+UseZGC -XX:+ZGenerational");
        assert_eq!(preset("zgc", 25, "2G").unwrap(), "-XX:+UseZGC");
        assert_eq!(preset("zgc", 11, "2G"), None);
        let aikar = with_preset(&format!("-Da=b {zgc}"), &preset("aikar", 21, "16G").unwrap());
        assert!(aikar.starts_with("-Da=b -XX:+UseG1GC ") && aikar.contains("G1HeapRegionSize=16M") && !aikar.contains("ZG"));
        assert!(preset("aikar", 21, "12G").unwrap().contains("G1HeapRegionSize=8M"));
        assert_eq!(with_preset(&aikar, "-XX:+UseG1GC"), "-Da=b -XX:+UseG1GC");
        assert_eq!(with_preset("-Da=b -server", "-server"), "-server -Da=b");
    }

    #[test]
    fn sends_only_changes() {
        let i = json!({"core_jar": "a", "memory": "2G", "java": "21", "autostart": false, "jvm_args": ""});
        let jars = [json!({"core_jar": "a"}), json!({"core_jar": "local:b.jar"})];
        let mut f = Form { memory: "2G ".into(), java: "21".into(), ..Default::default() };
        assert_eq!(changes(&i, &jars, &f), json!({}));
        f.autostart = true;
        assert_eq!(changes(&i, &jars, &f), json!({"autostart": true}));
        (f.jar, f.java, f.jvm_args) = (1, "auto".into(), "-Xss2M".into());
        assert_eq!(changes(&i, &jars, &f), json!({"autostart": true, "core_jar": "local:b.jar", "java": "auto", "jvm_args": "-Xss2M"}));
    }

    #[test]
    fn the_dialog_starts_with_what_is_in_use() {
        let mut st = State::default();
        st.setup.key = "s/one".into();
        listed(&mut st, "s/two".into(), Ok(json!([])));
        assert!(!st.setup.dirty, "a reply for another instance");
        listed(&mut st, "s/one".into(), Err("tool not found".into()));
        assert_eq!(st.setup.note, tr("market.old_agent"));
    }
}
