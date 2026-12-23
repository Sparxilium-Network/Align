//! Last line of defence: scrub known secrets from any text that leaves the agent. Align holds
//! no secret of its own today (no tokens, no RCON passwords); the hook stays for when it does.

use std::{
    collections::HashSet,
    sync::{Arc, RwLock},
};

#[derive(Clone, Default)]
pub struct Redactor {
    secrets: Arc<RwLock<HashSet<String>>>,
}

impl Redactor {
    #[cfg(test)]
    pub fn add(&self, secret: &str) {
        if secret.len() >= 8 {
            self.secrets.write().unwrap().insert(secret.to_string());
        }
    }

    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for s in self.secrets.read().unwrap().iter() {
            if out.contains(s.as_str()) {
                out = out.replace(s.as_str(), "[REDACTED]");
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs() {
        let r = Redactor::default();
        r.add("supersecretpw");
        assert_eq!(r.redact("pw=supersecretpw x=1"), "pw=[REDACTED] x=1");
    }
}
