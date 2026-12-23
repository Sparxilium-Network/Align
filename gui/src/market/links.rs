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
    /// `plugin-sources.json` next to the settings, and a notice for the user when it is broken. An
    /// unreadable file is set aside or left alone, never overwritten.
    pub fn load() -> (Self, Option<String>) {
        let Some(path) = config::path().map(|p| p.with_file_name("plugin-sources.json")) else {
            return Default::default();
        };
        match config::read_json(&path, |t| serde_json::from_str(t)) {
            Ok((map, notice)) => (Self { path: Some(path), map }, notice),
            Err(notice) => (Self::default(), Some(notice)),
        }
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
