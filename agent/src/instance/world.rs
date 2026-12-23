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
//! raids, weather, border, ...) is deleted.
//!
//! A partial legacy reset deletes only the dimension's chunks (LEGACY_CHUNKS, or its `DIM*`
//! folder). `<level>/` also holds level.dat, player data, maps and datapacks, and each folder
//! has its own level.dat with the seed: deleting one would lose the seed whenever `level-seed`
//! is empty. The End's level.dat also records the dragon fight, which is set back to its
//! initial state so that the new End gets a dragon.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{Instance, Manager, properties::{escape, unescape}};
use crate::{text::props, util};

/// Files a partial 26.x reset keeps inside a dimension folder.
const KEEP_FILES: &[&str] = &["paper-world.yml", "world_gen_settings.dat", "game_rules.dat"];

/// Chunk data of a legacy dimension.
const LEGACY_CHUNKS: &[&str] = &["region", "entities", "poi"];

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

/// Partial legacy reset of the dimension stored in `dir`. Returns bytes freed.
fn clear_legacy(dir: &Path, dim: Dimension) -> Result<u64> {
    let doomed: Vec<PathBuf> = match dim {
        Dimension::Overworld => LEGACY_CHUNKS.iter().map(|n| dir.join(n)).collect(),
        Dimension::Nether => vec![dir.join("DIM-1")],
        Dimension::End => vec![dir.join("DIM1")],
    };
    let mut freed = 0;
    for p in doomed {
        let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
        freed += scan(&p, &mut vec![]);
        // A symlink is removed, never followed.
        if md.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) }
            .with_context(|| format!("delete {}", p.display()))?;
    }
    Ok(freed)
}

/// `DragonFight` of a new world: nothing killed yet, look for the dragon and portal first.
const NEW_FIGHT: &[u8] =
    b"\x01\x00\x12NeedsStateScanning\x01\x01\x00\x0cDragonKilled\x00\x01\x00\x10PreviouslyKilled\x00\x00";

/// level.dat (gzip NBT) with `Data.DragonFight` as in a new world; None when it has no such
/// entry (the server then starts a new fight by itself).
fn with_new_dragon_fight(gz: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut nbt = Vec::new();
    flate2::read::GzDecoder::new(gz).take(64 << 20).read_to_end(&mut nbt).context("level.dat is not gzip")?;
    let mut r = Nbt { b: &nbt, at: 0 };
    if r.u8()? != 10 {
        bail!("level.dat does not start with a compound");
    }
    r.string()?;
    let Some((10, _, data)) = r.find(b"Data")? else { bail!("level.dat has no Data") };
    r.at = data.start;
    let Some((10, _, value)) = r.find(b"DragonFight")? else { return Ok(None) };
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(&nbt[..value.start])?;
    z.write_all(NEW_FIGHT)?;
    z.write_all(&nbt[value.end..])?;
    Ok(Some(z.finish()?))
}

/// Just enough of an NBT reader to find where an entry begins and ends.
struct Nbt<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Nbt<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|e| *e <= self.b.len()).context("level.dat is cut short")?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn len(&mut self) -> Result<usize> {
        let n = i32::from_be_bytes(self.take(4)?.try_into().unwrap());
        usize::try_from(n).context("bad length in level.dat")
    }
    fn string(&mut self) -> Result<&'a [u8]> {
        let n = u16::from_be_bytes(self.take(2)?.try_into().unwrap());
        self.take(n as usize)
    }
    fn skip(&mut self, tag: u8, depth: usize) -> Result<()> {
        if depth > 512 {
            bail!("level.dat is nested too deeply");
        }
        let fixed = |n: usize, size: usize| n.checked_mul(size).context("bad length in level.dat");
        match tag {
            1 => self.take(1)?,
            2 => self.take(2)?,
            3 | 5 => self.take(4)?,
            4 | 6 => self.take(8)?,
            7 => { let n = self.len()?; self.take(n)? }
            8 => self.string()?,
            9 => {
                let t = self.u8()?;
                let n = self.len()?;
                if t == 0 && n > 0 {
                    bail!("bad list in level.dat");
                }
                for _ in 0..n {
                    self.skip(t, depth + 1)?;
                }
                return Ok(());
            }
            10 => {
                loop {
                    let t = self.u8()?;
                    if t == 0 {
                        return Ok(());
                    }
                    self.string()?;
                    self.skip(t, depth + 1)?;
                }
            }
            11 => { let n = fixed(self.len()?, 4)?; self.take(n)? }
            12 => { let n = fixed(self.len()?, 8)?; self.take(n)? }
            _ => bail!("unknown tag {tag} in level.dat"),
        };
        Ok(())
    }
    /// Entry `name` of the compound whose content starts here: its tag, where the entry starts
    /// and the range of its value.
    fn find(&mut self, name: &[u8]) -> Result<Option<(u8, usize, std::ops::Range<usize>)>> {
        loop {
            let start = self.at;
            let t = self.u8()?;
            if t == 0 {
                return Ok(None);
            }
            let n = self.string()?;
            let value = self.at;
            self.skip(t, 0)?;
            if n == name {
                return Ok(Some((t, start, value..self.at)));
            }
        }
    }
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
        let props_file = props::PropsFile::read(&props_path)?;
        let level = props::get(&props_file.text, "level-name")
            .map(|s| unescape(&s))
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
        // Prepared before anything is deleted, so an unreadable level.dat changes nothing.
        let end_dat = root.join(Dimension::End.legacy_folder(&level)).join("level.dat");
        let new_end_dat = if !modern && !full && dims.contains(&Dimension::End) && end_dat.is_file() {
            with_new_dragon_fight(&std::fs::read(&end_dat)?)
                .with_context(|| format!("{}: nothing was deleted", end_dat.display()))?
        } else {
            None
        };
        // Before the world is deleted too: a seed without a new world does no harm, a new world
        // without the chosen seed cannot be undone.
        if let Some(s) = seed {
            let new = props::set_many(&props_file.text, &[("level-seed", escape(s))]);
            self.backup_file(inst, "server.properties", &props_path)
                .and_then(|_| util::write_atomic(&props_path, &props_file.encode(&new)))
                .context("could not write the seed; nothing was deleted")?;
            report.level_seed = Some(s.to_string());
        }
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
            if !full && modern {
                freed += clear_dir(&p, &mut kept)?;
            } else if !full {
                let dim = *Dimension::ALL.iter().find(|d| d.legacy_folder(&level) == folder).unwrap();
                freed += clear_legacy(&p, dim)?;
                if dim == Dimension::End && let Some(dat) = &new_end_dat {
                    util::write_atomic(&p.join("level.dat"), dat)?;
                    // The server falls back to this older copy; it still has the old fight.
                    let _ = std::fs::remove_file(p.join("level.dat_old"));
                }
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

        report.note = if report.reset.is_empty() {
            "Nothing was deleted.".to_string()
        } else if full {
            "World data deleted permanently (no backup), including player data stored in the world. \
             A new world is generated on the next instance_start. Plugin data under plugins/ is unchanged."
                .to_string()
        } else {
            "Chosen dimensions deleted permanently (no backup); they are regenerated with the existing \
             seed on the next instance_start. Player data, level.dat and plugin data are unchanged."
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
    use serde_json::json;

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

    fn entry(tag: u8, name: &str, value: &[u8]) -> Vec<u8> {
        [&[tag][..], &(name.len() as u16).to_be_bytes(), name.as_bytes(), value].concat()
    }

    /// level.dat with several kinds of tags around the dragon fight.
    fn level_dat(fight: Option<&[u8]>) -> Vec<u8> {
        let list = [&[8u8][..], &2i32.to_be_bytes(), &[0, 1, b'a', 0, 1, b'b']].concat();
        let longs = [&2i32.to_be_bytes()[..], &[7; 16]].concat();
        let mut data = [entry(8, "LevelName", &[0, 1, b'w']), entry(9, "Packs", &list), entry(12, "L", &longs)].concat();
        if let Some(f) = fight {
            data.extend(entry(10, "DragonFight", f));
        }
        data.extend(entry(4, "Seed", &42i64.to_be_bytes()));
        data.push(0);
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[entry(10, "", &entry(10, "Data", &data)), vec![0]].concat()).unwrap();
        z.finish().unwrap()
    }

    fn killed() -> Vec<u8> {
        [entry(1, "DragonKilled", &[1]), entry(11, "ExitPortalLocation", &[&3i32.to_be_bytes()[..], &[0; 12]].concat()), vec![0]].concat()
    }

    fn gunzip(b: &[u8]) -> Vec<u8> {
        let mut v = vec![];
        flate2::read::GzDecoder::new(b).read_to_end(&mut v).unwrap();
        v
    }

    #[test]
    fn dragon_fight_starts_over() {
        let fresh = [entry(1, "NeedsStateScanning", &[1]), entry(1, "DragonKilled", &[0]), entry(1, "PreviouslyKilled", &[0]), vec![0]].concat();
        assert_eq!(NEW_FIGHT, fresh);
        let out = with_new_dragon_fight(&level_dat(Some(&killed()))).unwrap().unwrap();
        assert_eq!(gunzip(&out), gunzip(&level_dat(Some(&fresh))));
        assert!(with_new_dragon_fight(&level_dat(None)).unwrap().is_none());
        assert!(with_new_dragon_fight(b"not gzip").is_err());
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&gunzip(&level_dat(Some(&killed())))[..40]).unwrap();
        assert!(with_new_dragon_fight(&z.finish().unwrap()).is_err());
    }

    /// A legacy server with player data, on which only parts are reset.
    async fn legacy(props: &[u8]) -> (tempfile::TempDir, Arc<Manager>, Arc<Instance>, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let mgr = crate::instance::tests::test_mgr(t.path());
        let d = t.path().join("instances/lobby");
        for f in [
            "w/region/r.0.0.mca", "w/entities/r.0.0.mca", "w/poi/r.0.0.mca", "w/playerdata/p.dat", "w/stats/p.json",
            "w/data/map_0.dat", "w/datapacks/x.zip", "w/level.dat", "w/paper-world.yml", "w_nether/DIM-1/region/r.0.0.mca",
            "w_nether/level.dat", "w_the_end/DIM1/region/r.0.0.mca", "w_the_end/level.dat_old", "world/region/other.mca",
        ] {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "x").unwrap();
        }
        std::fs::write(d.join("w_the_end/level.dat"), level_dat(Some(&killed()))).unwrap();
        std::fs::write(d.join("server.properties"), props).unwrap();
        crate::instance::tests::fake_paper(&d.join("paper.jar"), "1.21.4");
        mgr.adopt("lobby", None, "2G", Some("25")).await.unwrap();
        mgr.list().await;
        let inst = mgr.get("lobby").unwrap();
        (t, mgr, inst, d)
    }

    #[tokio::test]
    async fn partial_legacy_reset_keeps_players_and_seed() {
        let (_t, mgr, inst, d) = legacy(b"level-name=w\nlevel-seed=\n").await;
        let r = mgr.world_reset(&inst, Some(&[Dimension::Overworld]), None).await.unwrap();
        assert_eq!((r.layout, r.reset), ("legacy", vec!["w".to_string()]));
        for gone in ["w/region", "w/entities", "w/poi"] {
            assert!(!d.join(gone).exists(), "{gone}");
        }
        for kept in ["w/level.dat", "w/playerdata/p.dat", "w/stats/p.json", "w/data/map_0.dat", "w/datapacks/x.zip",
            "w/paper-world.yml", "w_nether/DIM-1/region/r.0.0.mca", "w_the_end/DIM1/region/r.0.0.mca"] {
            assert!(d.join(kept).exists(), "{kept}");
        }
        mgr.world_reset(&inst, Some(&[Dimension::Nether, Dimension::End]), None).await.unwrap();
        assert!(!d.join("w_nether/DIM-1").exists() && !d.join("w_the_end/DIM1").exists());
        assert!(d.join("w_nether/level.dat").exists() && !d.join("w_the_end/level.dat_old").exists());
        assert_eq!(gunzip(&std::fs::read(d.join("w_the_end/level.dat")).unwrap()), gunzip(&level_dat(Some(NEW_FIGHT))));
    }

    #[tokio::test]
    async fn unreadable_end_level_dat_deletes_nothing() {
        let (_t, mgr, inst, d) = legacy(b"level-name=w\n").await;
        std::fs::write(d.join("w_the_end/level.dat"), "broken").unwrap();
        assert!(mgr.world_reset(&inst, Some(&[Dimension::Nether, Dimension::End]), None).await.is_err());
        assert!(d.join("w_nether/DIM-1/region/r.0.0.mca").exists() && d.join("w_the_end/DIM1/region/r.0.0.mca").exists());
    }

    #[tokio::test]
    async fn resets_the_world_the_server_uses() {
        // The server takes the last level-name.
        let (t, mgr, inst, d) = legacy(b"level-name=world\nlevel-name=w\nmotd=x\n").await;
        // The seed cannot be written: nothing is deleted.
        let backups = mgr.paths.backups_dir("lobby");
        std::fs::create_dir_all(backups.parent().unwrap()).unwrap();
        std::fs::write(&backups, "in the way").unwrap();
        assert!(mgr.world_reset(&inst, None, Some("1")).await.is_err());
        assert!(d.join("w/level.dat").exists());
        std::fs::remove_file(&backups).unwrap();

        let r = mgr.world_reset(&inst, None, Some("abc\\")).await.unwrap();
        assert_eq!((r.level_name.as_str(), r.level_seed.as_deref()), ("w", Some("abc\\")));
        assert!(!d.join("w").exists() && d.join("world/region/other.mca").exists());
        let now = std::fs::read_to_string(d.join("server.properties")).unwrap();
        assert!(now.ends_with("motd=x\nlevel-seed=abc\\\\\n"), "{now}");
        assert_eq!(mgr.properties_get(&inst, false).unwrap()["settable"].as_array().unwrap().iter()
            .find(|s| s["key"] == "level-seed").map(|s| s["value"].clone()), Some(json!("abc\\")));
        drop(t);
    }

    #[tokio::test]
    async fn seed_change_keeps_a_big5_properties_file() {
        let (_t, mgr, inst, d) = legacy(b"motd=\xa6\xf8\xaaA\nlevel-name=w\nserver-port=25600\n").await;
        let r = mgr.world_reset(&inst, None, Some("99")).await.unwrap();
        assert_eq!(r.level_name, "w");
        assert!(!d.join("w").exists() && d.join("world/region/other.mca").exists(), "only the configured world");
        let now = std::fs::read(d.join("server.properties")).unwrap();
        assert_eq!(now, b"motd=\xa6\xf8\xaaA\nlevel-name=w\nserver-port=25600\nlevel-seed=99\n");
        mgr.properties_set(&inst, json!({"view-distance": 8}).as_object().unwrap(), false).await.unwrap();
        let now = std::fs::read(d.join("server.properties")).unwrap();
        assert_eq!(now, b"motd=\xa6\xf8\xaaA\nlevel-name=w\nserver-port=25600\nlevel-seed=99\nview-distance=8\n");
    }

    #[test]
    fn seeds() {
        assert!(check_seed("12345").is_ok());
        assert!(check_seed("").is_ok());
        assert!(check_seed("a\nb=c").is_err());
        assert!(check_seed(&"x".repeat(65)).is_err());
    }
}
