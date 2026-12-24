//! Where installed jars came from, by the SHA-512 of the file. Kept on this computer next to the
//! settings; an origin is only ever used for the exact file it was recorded for. A second file
//! names the projects whose updates may be beta or alpha versions.

use std::{collections::{BTreeMap, BTreeSet}, path::PathBuf};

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

    fn key(&self) -> String {
        format!("{}/{}", self.provider, self.project)
    }
}

#[derive(Debug, Default)]
pub struct Links {
    path: Option<PathBuf>,
    map: BTreeMap<String, Link>,
    tests_path: Option<PathBuf>,
    /// "site/project"
    tests: BTreeSet<String>,
}

impl Links {
    /// `plugin-sources.json` and `plugin-tests.json` next to the settings, and a notice for the user
    /// when one is broken. An unreadable file is set aside or left alone, never overwritten.
    pub fn load() -> (Self, Option<String>) {
        let (path, map, a) = read("plugin-sources.json");
        let (tests_path, tests, b) = read("plugin-tests.json");
        let notice = [a, b].into_iter().flatten().collect::<Vec<_>>().join(" ");
        (Self { path, map, tests_path, tests }, Some(notice).filter(|n| !n.is_empty()))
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

    /// Whether updates of this project may be beta or alpha versions.
    pub fn tests(&self, link: &Link) -> bool {
        self.tests.contains(&link.key())
    }

    /// Set it for the project and save.
    pub fn set_tests(&mut self, link: &Link, on: bool) -> anyhow::Result<()> {
        if on {
            self.tests.insert(link.key());
        } else {
            self.tests.remove(&link.key());
        }
        match &self.tests_path {
            Some(p) => config::write_atomic(p, &serde_json::to_string_pretty(&self.tests)?),
            None => Ok(()),
        }
    }
}

/// The file's path (`None` = do not write it), its content and a notice when it is broken.
fn read<T: Default + serde::de::DeserializeOwned>(file: &str) -> (Option<PathBuf>, T, Option<String>) {
    let Some(path) = config::path().map(|p| p.with_file_name(file)) else { return Default::default() };
    match config::read_json(&path, |t| serde_json::from_str(t)) {
        Ok((v, notice)) => (Some(path), v, notice),
        Err(notice) => (None, T::default(), Some(notice)),
    }
}
