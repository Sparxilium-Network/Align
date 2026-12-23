//! Sources: configuring, connecting and disconnecting them.

use crate::{
    config,
    msg::{ConnectReq, Event, Events, SourceInfo},
    ssh::{self, Client, ConnectError},
    state::{Conn, Core, Src, State},
    text::i18n::{tr, trf},
};

use super::core_jars;

/// Take over the configured sources, in list order.
pub fn configure(st: &mut State, list: Vec<SourceInfo>) {
    let mut old = std::mem::take(&mut st.srcs);
    for info in list {
        let mut src = match old.iter().position(|s| s.id == info.id) {
            Some(i) => old.remove(i),
            None => Src { id: info.id.clone(), ..Default::default() },
        };
        // A hidden source is not used: its session (or attempt) ends.
        if !info.visible && src.visible {
            src.attempt += 1;
            st.drop_session(&mut src);
            src.conn = Conn::Idle;
        }
        (src.name, src.address, src.visible) = (info.name, info.address, info.visible);
        st.srcs.push(src);
    }
    // Removed sources.
    for mut src in old {
        st.drop_session(&mut src);
    }
    st.collapsed.retain(|id| st.srcs.iter().any(|s| &s.id == id));
}

pub fn connect(st: &mut State, ev: &Events, req: ConnectReq) {
    let id = req.source.clone();
    let Some((i, mut src)) = st.take_src(&id) else { return };
    st.drop_session(&mut src);
    src.attempt += 1;
    let host = config::host_id(&req.host, req.port);
    src.conn = Conn::Connecting(host.clone());
    st.message = format!("{}: {}", src.name, src.conn.text());
    let (ev, attempt) = (ev.clone(), src.attempt);
    st.put_src((i, src));
    tokio::spawn(async move {
        let r = async {
            let key = ssh::load_key(&req.key_path, &req.passphrase)?;
            let o = ssh::ConnectOptions {
                host: req.host,
                port: req.port,
                key,
                known_fingerprint: req.known,
            };
            Client::connect(o).await
        }
        .await;
        let _ = ev.send(Event::Connected(id, attempt, host, Box::new(r)));
    });
}

pub fn connected(st: &mut State, tx: &Events, id: String, attempt: u64, host: String, r: Box<Result<Client, ConnectError>>) {
    let Some((i, mut src)) = st.take_src(&id).filter(|(_, s)| s.attempt == attempt) else {
        // Superseded (disconnect, a newer attempt, removed): close a late success quietly.
        if let Ok(c) = *r {
            tokio::spawn(c.close());
        }
        return;
    };
    match *r {
        Ok(c) => {
            src.handle = Some(c.handle());
            src.conn = Conn::Connected { host: host.clone(), identity: c.identity.clone(), version: c.version.clone() };
            let version = c.version.clone();
            src.client = Some(c);
            st.message = format!("{}: {}", src.name, trf("conn.connected", &[("host", &host), ("version", &version)]));
            st.put_src((i, src));
            if st.admin == id {
                core_jars::list(st, tx);
            }
        }
        Err(e) => {
            connect_failed(st, &mut src, e);
            st.put_src((i, src));
        }
    }
}

/// Text for a failed connection; asks for trust when the host key is new or changed, or
/// for the key's passphrase.
fn connect_failed(st: &mut State, src: &mut Src, e: ConnectError) {
    let id = src.id.clone();
    let text = match e {
        ConnectError::UnknownHost { fingerprint } => {
            st.prompts.trust = Some((id.clone(), fingerprint, String::new()));
            tr("trust.first_status").into()
        }
        ConnectError::HostKeyChanged { expected, actual } => {
            let t = trf("trust.changed_status", &[("expected", &expected), ("actual", &actual)]);
            st.prompts.trust = Some((id.clone(), actual, expected));
            t
        }
        ConnectError::AuthRejected => tr("conn.key_refused").into(),
        ConnectError::NeedsPassphrase => {
            st.prompts.passphrase = Some((id.clone(), false));
            tr("conn.needs_passphrase").into()
        }
        ConnectError::WrongPassphrase => {
            st.prompts.passphrase = Some((id.clone(), true));
            tr("conn.wrong_passphrase").into()
        }
        ConnectError::NotPrivateKey => trf("conn.key_error", &[("error", &tr("key.not_openssh"))]),
        ConnectError::Unsupported(alg) => {
            trf("conn.key_error", &[("error", &format!("{alg} {}", tr("key.unsupported_hint")))])
        }
        ConnectError::Key(e) => trf("conn.key_error", &[("error", &e)]),
        ConnectError::Network(e) => trf("conn.failed", &[("error", &e)]),
        ConnectError::Timeout => trf("conn.failed", &[("error", &tr("conn.timeout"))]),
        ConnectError::SubsystemRefused(name) => trf("conn.subsystem_refused", &[("name", &name)]),
    };
    st.message = format!("{}: {text}", src.name);
    src.conn = Conn::Failed(text);
    // A passphrase prompt is enough; anything else is shown on the source's settings.
    if st.prompts.passphrase.is_none() {
        st.prompts.open_settings = Some(id);
    }
}

pub fn connect_invalid(st: &mut State, id: String, text: String) {
    let Some((i, mut src)) = st.take_src(&id) else { return };
    src.attempt += 1;
    st.drop_session(&mut src);
    src.conn = Conn::Failed(text);
    st.put_src((i, src));
}

pub fn disconnect(st: &mut State, id: String) {
    let Some((i, mut src)) = st.take_src(&id) else { return };
    src.attempt += 1;
    st.drop_session(&mut src);
    src.conn = Conn::Idle;
    st.message = format!("{}: {}", src.name, tr("conn.disconnected"));
    st.put_src((i, src));
}

pub fn toggle(st: &mut State, id: String) {
    if !st.collapsed.remove(&id) {
        st.collapsed.insert(id);
    }
}

pub fn show_in_settings(st: &mut State, id: String) {
    if st.admin != id {
        st.admin = id;
        st.core = Core { rows: Some(Vec::new()), versions: Some(Default::default()), ..Default::default() };
    }
}
