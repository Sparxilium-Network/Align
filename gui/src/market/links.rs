//! Where installed jars came from, by the SHA-512 of the file. Kept on this computer next to the
//! settings; an origin is only ever used for the exact file it was recorded for.

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

use super::api::Release;
use crate::config;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub provider: String,
    pub project: String,
    pub release: String,
    pub version: String,
    /// Epoch milliseconds.
    pub published_at: i64,
}

impl Link {
    pub fn of(r: &Release) -> Self {
        Self {
            provider: r.provider_id.clone(),
            project: r.project_id.clone(),
            release: r.id.clone(),
            version: r.version.clone(),
            published_at: r.published_at,
        }
    }
}

#[derive(Debug, Default)]
pub struct Links {
    path: Option<PathBuf>,
    map: BTreeMap<String, Link>,
}

impl Links {
    /// `plugin-sources.json` next to the settings. An unreadable file is set aside, not overwritten.
    pub fn load() -> Self {
        let path = config::path().map(|p| p.with_file_name("plugin-sources.json"));
        let map = path.as_ref().and_then(|p| {
            let text = std::fs::read(p).ok()?;
            serde_json::from_slice(&text)
                .inspect_err(|_| drop(std::fs::rename(p, p.with_extension("json.corrupt"))))
                .ok()
        });
        Self { path, map: map.unwrap_or_default() }
    }

    pub fn get(&self, sha512: &str) -> Option<&Link> {
        self.map.get(sha512)
    }

    pub fn insert(&mut self, sha512: String, link: Link) {
        self.map.insert(sha512, link);
    }

    pub fn save(&self) -> anyhow::Result<()> {
        match &self.path {
            Some(p) => config::write_atomic(p, &serde_json::to_string_pretty(&self.map)?),
            None => Ok(()),
        }
    }
}
