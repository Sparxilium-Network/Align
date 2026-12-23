//! Console tab: commands shown inside the log.

use serde_json::json;

use crate::{
    LogLine,
    msg::{Event, Events},
    state::{State, trim_transcript},
    ui::view,
};

pub fn send(st: &mut State, ev: &Events, key: String, command: String) {
    let Some((h, name)) = st.target(&key) else { return };
    if command.is_empty() {
        return;
    }
    st.console.next_cmd += 1;
    let id = st.console.next_cmd;
    // Placed after the log line that was last when the command was sent.
    let anchor = if st.is_selected(&key) { st.console.logs.last().map(|l| l.text.to_string()) } else { None };
    // The output arrives in the log itself, so only the command is shown.
    let echo = LogLine { text: format!("» {command}").into(), level: 3 };
    let blocks = st.console.transcripts.entry(key.clone()).or_default();
    blocks.push(view::CmdBlock { id, anchor, lines: vec![echo] });
    trim_transcript(blocks);
    st.console.serial += 1;
    let ev = ev.clone();
    tokio::spawn(async move {
        // The agent's "sent" note is not shown; errors are.
        let r = h.call("console_command", json!({"name": name, "command": command})).await.map(|_| String::new());
        let _ = ev.send(Event::ConsoleDone(key, id, r));
    });
}

pub fn done(st: &mut State, name: String, id: u64, r: Result<String, String>) {
    let (text, level) = match r {
        Ok(t) => (t, 0),
        Err(e) => (e, 2),
    };
    if let Some(blocks) = st.console.transcripts.get_mut(&name) {
        if let Some(b) = blocks.iter_mut().find(|b| b.id == id) {
            b.lines.extend(text.lines().filter(|l| !l.is_empty()).map(|l| LogLine { text: l.into(), level }));
        }
        trim_transcript(blocks);
        st.console.serial += 1;
    }
}

pub fn clear(st: &mut State, name: String) {
    st.console.transcripts.remove(&name);
    st.console.serial += 1;
}

pub fn set_dark(st: &mut State, dark: bool) {
    st.console.dark = dark;
    // Lay the console out again with colors for the new palette.
    st.console.shown = st.console.serial.wrapping_add(1);
}
