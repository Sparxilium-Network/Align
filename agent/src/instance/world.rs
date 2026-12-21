//! World reset: delete the world data of a stopped instance so the next boot generates a new world.
//!
//! Two folder layouts exist:
//! - Minecraft 26.x and later: everything in `<level>/`, dimensions under
//!   `<level>/dimensions/minecraft/{overworld,the_nether,the_end}`.
//! - Older Paper/Folia: `<level>/`, `<level>_nether/`, `<level>_the_end/`.
//!
//! Full reset deletes the folders entirely: in the 26.x layout a dimension folder that exists
//! without `world_gen_settings.dat` makes Paper crash at boot, so nothing may be left behind.
//! A partial reset (26.x layout) keeps the files in KEEP_FILES, which hold the dimension's
//! generation settings (seed) and configuration; everything else (terrain, entities, POI,
//! raids, weather, border, ...) is deleted. A partial legacy reset deletes the whole folder,
//! as the server recreates it from the main world's settings.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{Instance, Manager};
use crate::{props, util};

/// Files a partial 26.x reset keeps inside a dimension folder.
const KEEP_FILES: &[&str] = &["paper-world.yml", "world_gen_settings.dat", "game_rules.dat"];

/// Per-world config file name; listed in the report when a reset deletes one.
const WORLD_CONFIG: &str = "paper-world.yml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Dimension {
    Overworld,
    Nether,
    End,
}

impl Dimension {
    pub const ALL: [Dimension; 3] = [Dimension::Overworld, Dimension::Nether, Dimension::End];

    fn modern_folder(self, level: &str) -> String {
        let d = match self {
            Dimension::Overworld => "overworld",
            Dimension::Nether => "the_nether",
            Dimension::End => "the_end",
        };
        format!("{level}/dimensions/minecraft/{d}")
    }

    fn legacy_folder(self, level: &str) -> String {
        match self {
            Dimension::Overworld => level.to_string(),
            Dimension::Nether => format!("{level}_nether"),
            Dimension::End => format!("{level}_the_end"),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct WorldResetReport {
    pub level_name: String,
    /// "dimensions" (26.x+, one folder), "legacy" (separate _nether / _the_end folders) or
    /// "none" (no world generated yet).
    pub layout: &'static str,
    pub reset: Vec<String>,
    /// Folders that did not exist (nothing to delete).
    pub missing: Vec<String>,
    /// Folders left alone because they do not look like world data.
    pub skipped: Vec<String>,
    /// Files kept by a partial reset (relative paths).
    pub kept: Vec<String>,
    /// paper-world.yml files deleted by the reset; they come back with default content on the
    /// next boot, so re-apply any custom settings after instance_start.
    pub deleted_config: Vec<String>,
    pub freed_mb: f64,
    pub level_seed: Option<String>,
    pub note: String,
}

/// `level-name` must be a plain folder name: no separators, no `..`, nothing hidden.
pub(super) fn check_level_name(level: &str) -> Result<()> {
    let ok = !level.is_empty()
        && level.len() <= 128
        && !level.starts_with('.')
        && level
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '));
    if !ok {
        bail!(
            "level-name '{level}' in server.properties is not a plain folder name; \
             world_reset only handles worlds directly inside the instance folder"
        );
    }
    Ok(())
}

/// A folder counts as world data when it has `level.dat`, region data or a dimension folder.
/// Guards against deleting e.g. `plugins` if level-name was pointed at it.
fn looks_like_world(dir: &Path) -> bool {
    ["level.dat", "level.dat_old", "region", "DIM-1", "DIM1", "dimensions"]
        .iter()
        .any(|n| dir.join(n).exists())
}

/// Validate a seed for server.properties: one line, at most 64 characters.
fn check_seed(seed: &str) -> Result<()> {
    if seed.len() > 64 || seed.chars().any(|c| c.is_control()) {
        bail!("seed must be a single line of at most 64 characters");
    }
    Ok(())
}

/// Folders to reset (relative to the instance folder).
fn targets(level: &str, modern: bool, dims: &[Dimension]) -> Vec<String> {
    let all = Dimension::ALL.iter().all(|d| dims.contains(d));
    if modern && all {
        // Whole level folder: also level.dat (seed), player data and custom dimensions.
        return vec![level.to_string()];
    }
    Dimension::ALL
        .iter()
        .filter(|d| dims.contains(d))
        .map(|d| if modern { d.modern_folder(level) } else { d.legacy_folder(level) })
        .collect()
}

/// Total size and the per-world config files under `p` (symlinks are not followed).
fn scan(p: &Path, configs: &mut Vec<PathBuf>) -> u64 {
    let Ok(md) = std::fs::symlink_metadata(p) else {
        return 0;
    };
    if md.is_dir() {
        std::fs::read_dir(p)
            .map(|rd| rd.flatten().map(|e| scan(&e.path(), configs)).sum())
            .unwrap_or(0)
    } else {
        if md.is_file() && p.file_name().is_some_and(|n| n == WORLD_CONFIG) {
            configs.push(p.to_path_buf());
        }
        md.len()
    }
}

/// Delete everything under `dir` except files named in KEEP_FILES; remove folders left empty.
/// Symlinks are removed, never followed. Returns bytes freed; kept files are added to `keep`.
fn clear_dir(dir: &Path, keep: &mut Vec<PathBuf>) -> Result<u64> {
    let mut freed = 0;
    for e in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let e = e?;
        let p = e.path();
        let md = std::fs::symlink_metadata(&p)?;
        if md.is_dir() {
            freed += clear_dir(&p, keep)?;
            if std::fs::read_dir(&p)?.next().is_none() {
                std::fs::remove_dir(&p)?;
            }
        } else if md.is_file() && KEEP_FILES.iter().any(|k| e.file_name() == *k) {
            keep.push(p);
        } else {
            freed += md.len();
            std::fs::remove_file(&p).with_context(|| format!("delete {}", p.display()))?;
        }
    }
    Ok(freed)
}

impl Manager {
    pub async fn world_reset(
        &self,
        inst: &Arc<Instance>,
        dimensions: Option<&[Dimension]>,
        seed: Option<&str>,
    ) -> Result<WorldResetReport> {
        Self::require_server(inst, "world_reset")?;
        if inst.proc().is_some() {
            bail!(
                "instance '{}' is {:?}; stop it before resetting the world",
                inst.name,
                inst.status()
            );
        }
        let dims: Vec<Dimension> = match dimensions {
            None => Dimension::ALL.to_vec(),
            Some([]) => bail!("dimensions is empty; omit it to reset all three"),
            Some(d) => d.to_vec(),
        };
        let full = Dimension::ALL.iter().all(|d| dims.contains(d));
        if let Some(s) = seed {
            check_seed(s)?;
            if !full {
                bail!(
                    "a new seed only takes effect when the whole world is reset (all dimensions); \
                     a partial reset regenerates the chosen dimensions with the existing seed"
                );
            }
        }

        let dir = self.dir(&inst.name);
        let props_path = dir.join("server.properties");
        let props_text = std::fs::read_to_string(&props_path).unwrap_or_default();
        let level = props::get(&props_text, "level-name")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "world".to_string());
        check_level_name(&level)?;

        let root = dir.canonicalize().context("instance folder missing")?;
        let modern = std::fs::symlink_metadata(root.join(&level).join("dimensions"))
            .map(|m| m.is_dir())
            .unwrap_or(false);
        let mut report = WorldResetReport {
            level_name: level.clone(),
            layout: if modern {
                "dimensions"
            } else if root.join(&level).exists() {
                "legacy"
            } else {
                "none"
            },
            reset: vec![],
            missing: vec![],
            skipped: vec![],
            kept: vec![],
            deleted_config: vec![],
            freed_mb: 0.0,
            level_seed: None,
            note: String::new(),
        };
        let mut freed = 0u64;
        let mut kept = Vec::new();
        let mut configs = Vec::new();
        let partial_modern = modern && !full;
        for folder in targets(&level, modern, &dims) {
            let p = root.join(&folder);
            // Every component must be a real folder inside the instance (no symlinks).
            let mut cur = root.clone();
            let mut real = true;
            for c in Path::new(&folder).components() {
                cur.push(c);
                match std::fs::symlink_metadata(&cur) {
                    Ok(m) if m.is_dir() => {}
                    Ok(_) => real = false,
                    Err(_) => {
                        real = false;
                        break;
                    }
                }
            }
            if std::fs::symlink_metadata(&p).is_err() {
                report.missing.push(folder);
                continue;
            }
            if !real || !looks_like_world(&p) {
                report.skipped.push(folder);
                continue;
            }
            if partial_modern {
                freed += clear_dir(&p, &mut kept)?;
            } else {
                freed += scan(&p, &mut configs);
                // remove_dir_all does not follow symlinks inside the tree.
                std::fs::remove_dir_all(&p).with_context(|| format!("delete {folder}"))?;
            }
            report.reset.push(folder);
        }
        let rel = |v: &[PathBuf]| -> Vec<String> {
            v.iter().map(|k| crate::fsguard::rel_display(&root, k)).collect()
        };
        report.kept = rel(&kept);
        report.deleted_config = rel(&configs);
        report.freed_mb = (freed as f64 / 1024.0 / 1024.0 * 10.0).round() / 10.0;

        if let Some(s) = seed {
            let new = props::set_many(&props_text, &[("level-seed", s.to_string())]);
            util::write_atomic(&props_path, new.as_bytes())?;
            report.level_seed = Some(s.to_string());
        }

        report.note = if report.reset.is_empty() {
            "Nothing was deleted.".to_string()
        } else if full {
            "World data deleted permanently (no backup), including player data stored in the world. \
             A new world is generated on the next instance_start. Plugin data under plugins/ is unchanged."
                .to_string()
        } else {
            "Chosen dimensions deleted permanently (no backup); they are regenerated with the existing \
             seed on the next instance_start. Plugin data under plugins/ is unchanged."
                .to_string()
        };
        if !report.deleted_config.is_empty() {
            report.note.push_str(
                " Deleted paper-world.yml files are recreated with default content on the next boot; \
                 re-apply custom per-world settings afterwards (or put them in config/paper-world-defaults.yml).",
            );
        }
        if !report.skipped.is_empty() {
            report.note.push_str(
                " Skipped folders are symlinks or contain no world data, so they were left alone.",
            );
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_names() {
        assert!(check_level_name("world").is_ok());
        assert!(check_level_name("my world-2").is_ok());
        assert!(check_level_name("").is_err());
        assert!(check_level_name("..").is_err());
        assert!(check_level_name("../x").is_err());
        assert!(check_level_name("a/b").is_err());
        assert!(check_level_name("a\\b").is_err());
        assert!(check_level_name(".hidden").is_err());
    }

    #[test]
    fn target_folders() {
        let all = Dimension::ALL;
        assert_eq!(targets("world", true, &all), ["world"]);
        assert_eq!(
            targets("world", true, &[Dimension::Nether]),
            ["world/dimensions/minecraft/the_nether"]
        );
        assert_eq!(
            targets("world", false, &all),
            ["world", "world_nether", "world_the_end"]
        );
        assert_eq!(
            targets("w", false, &[Dimension::End, Dimension::Nether, Dimension::End]),
            ["w_nether", "w_the_end"]
        );
    }

    #[test]
    fn world_detection() {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("world");
        std::fs::create_dir_all(w.join("region")).unwrap();
        let p = d.path().join("plugins");
        std::fs::create_dir_all(p.join("LuckPerms")).unwrap();
        assert!(looks_like_world(&w));
        assert!(!looks_like_world(&p));
    }

    #[test]
    fn clear_keeps_config() {
        let d = tempfile::tempdir().unwrap();
        let w = d.path().join("world");
        let ow = w.join("dimensions/minecraft/overworld");
        std::fs::create_dir_all(ow.join("region")).unwrap();
        std::fs::write(ow.join("region/r.0.0.mca"), "xxxx").unwrap();
        std::fs::write(ow.join("paper-world.yml"), "a: 1").unwrap();
        std::fs::write(w.join("level.dat"), "yy").unwrap();
        let mut kept = vec![];
        let freed = clear_dir(&w, &mut kept).unwrap();
        assert_eq!(freed, 6);
        assert_eq!(kept, [ow.join("paper-world.yml")]);
        assert!(ow.join("paper-world.yml").exists());
        assert!(!ow.join("region").exists());
        assert!(!w.join("level.dat").exists());
    }

    #[test]
    fn seeds() {
        assert!(check_seed("12345").is_ok());
        assert!(check_seed("").is_ok());
        assert!(check_seed("a\nb=c").is_err());
        assert!(check_seed(&"x".repeat(65)).is_err());
    }
}
