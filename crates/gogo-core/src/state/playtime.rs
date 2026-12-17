//! The playtime GOG last gave for each game (design 06 §1, `docs/24-gog-playtime.md`
//! §8.1): `<state_dir>/playtime.json`, with when each figure was read. A frontend shows
//! it at once and asks GOG again once it is old.
//!
//! The file is the signed-in account's: it names the account's user id, and a sign-out
//! and a sign-in delete it, so another account never sees it. It holds no token. Written whole,
//! atomically, under a sibling lock file, through the vetted state folder (design 06 §2).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::state::PrivateDir;

const NAME: &str = "playtime.json";

/// The most read of the file: a few dozen bytes per game.
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// One game's figure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Known {
    /// GOG's `time_sum`: minutes.
    pub minutes: u64,
    /// When it was read, Unix seconds.
    pub fetched: u64,
    /// When the request that read it was made, Unix milliseconds: what GOG had taken
    /// before then is in it. 0 when not known (kept before this was), which holds
    /// nothing.
    #[serde(default)]
    pub asked_ms: u64,
}

impl Known {
    /// `minutes`, read now.
    pub fn now(minutes: u64) -> Self {
        Self::asked_at(minutes, SystemTime::now())
    }

    /// `minutes`, read now by a request made at `asked`.
    pub fn asked_at(minutes: u64, asked: SystemTime) -> Self {
        Known {
            minutes,
            fetched: unix(SystemTime::now()),
            asked_ms: asked
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        }
    }

    /// When it was read.
    pub fn fetched_at(&self) -> SystemTime {
        UNIX_EPOCH + std::time::Duration::from_secs(self.fetched)
    }

    /// Played seconds, `None` for none: GOG's 0 means never played, and shows nothing.
    pub fn seconds(&self) -> Option<u64> {
        (self.minutes > 0).then(|| self.minutes.saturating_mul(60))
    }
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The file's content.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    user_id: u64,
    #[serde(default)]
    games: BTreeMap<u64, Known>,
}

/// The playtime file.
#[derive(Debug, Clone)]
pub struct PlaytimeStore {
    path: PathBuf,
}

impl Default for PlaytimeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaytimeStore {
    /// `<state_dir>/playtime.json`.
    pub fn new() -> Self {
        Self::at(crate::state::state_dir().join(NAME))
    }

    /// Explicit path (tests).
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn name(&self) -> String {
        self.path
            .file_name()
            .map_or_else(|| NAME.into(), |n| n.to_string_lossy().into_owned())
    }

    fn dir(&self, create: bool) -> anyhow::Result<Option<PrivateDir>> {
        PrivateDir::open(self.path.parent().unwrap_or(Path::new("")), create)
    }

    /// The file as stored; `None` when there is none or it can't be read. What can't
    /// be read is said in the log, never quoted.
    fn read(&self, dir: &PrivateDir) -> Option<Stored> {
        let raw = match dir.read_head(&self.name(), MAX_BYTES + 1) {
            Ok(Some(raw)) if raw.len() <= MAX_BYTES => raw,
            Ok(Some(_)) => {
                tracing::warn!("the playtime file is too large; it is not used");
                return None;
            }
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!("the playtime file can't be read: {}", e.kind());
                return None;
            }
        };
        match serde_json::from_slice(&raw) {
            Ok(stored) => Some(stored),
            Err(e) => {
                tracing::warn!(
                    "the playtime file is not readable ({:?}); ignored",
                    e.classify()
                );
                None
            }
        }
    }

    /// The figures kept for `user_id`. Empty when there are none, or they are another
    /// account's.
    pub fn load(&self, user_id: u64) -> BTreeMap<u64, Known> {
        self.load_any()
            .filter(|(kept_for, _)| *kept_for == user_id)
            .map(|(_, games)| games)
            .unwrap_or_default()
    }

    /// The figures kept and the account they are of, whoever is signed in now.
    pub fn load_any(&self) -> Option<(u64, BTreeMap<u64, Known>)> {
        let dir = match self.dir(false) {
            Ok(dir) => dir?,
            Err(e) => {
                tracing::warn!("the playtime file is not used: {e:#}");
                return None;
            }
        };
        self.read(&dir).map(|s| (s.user_id, s.games))
    }

    /// Keep `known` as `product_id`'s figure for `user_id`. Another account's figures
    /// in the file are dropped.
    pub fn keep(&self, user_id: u64, product_id: u64, known: Known) -> anyhow::Result<()> {
        let Some(dir) = self.dir(true)? else {
            anyhow::bail!("{} could not be made", self.path.display());
        };
        let lock = dir.lock_file(&format!("{}.lock", self.name()))?;
        lock.lock()?;
        let mut stored = self
            .read(&dir)
            .filter(|s| s.user_id == user_id)
            .unwrap_or(Stored {
                user_id,
                games: BTreeMap::new(),
            });
        stored.games.insert(product_id, known);
        dir.write_atomic(&self.name(), &serde_json::to_vec(&stored)?)?;
        Ok(())
    }

    /// Delete the file, at a sign-out. No file is no error.
    pub fn forget(&self) -> anyhow::Result<()> {
        if let Some(dir) = self.dir(false)? {
            let lock = dir.lock_file(&format!("{}.lock", self.name()))?;
            lock.lock()?;
            dir.remove_file(&self.name())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, PlaytimeStore) {
        let dir = crate::test_util::private_tmp();
        let store = PlaytimeStore::at(dir.path().join("state").join(NAME));
        (dir, store)
    }

    fn known(minutes: u64) -> Known {
        Known {
            minutes,
            fetched: 1_700_000_000,
            asked_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn nothing_kept_is_empty() {
        let (_dir, store) = store();
        assert!(store.load(42).is_empty());
        assert!(store.load_any().is_none());
    }

    #[test]
    fn a_figure_kept_is_read_back_with_its_time() {
        let (_dir, store) = store();
        store.keep(42, 7, known(90)).unwrap();
        store.keep(42, 8, known(5)).unwrap();
        let games = store.load(42);
        assert_eq!(games.get(&7), Some(&known(90)));
        assert_eq!(games.get(&8), Some(&known(5)));
        assert_eq!(store.load_any().unwrap().0, 42);
    }

    #[test]
    fn a_newer_figure_replaces_the_older() {
        let (_dir, store) = store();
        store.keep(42, 7, known(90)).unwrap();
        store.keep(42, 7, known(95)).unwrap();
        assert_eq!(store.load(42).get(&7), Some(&known(95)));
    }

    #[test]
    fn another_accounts_figures_are_not_shown_and_are_replaced() {
        let (_dir, store) = store();
        store.keep(42, 7, known(90)).unwrap();
        assert!(store.load(43).is_empty());
        store.keep(43, 8, known(5)).unwrap();
        assert!(store.load(42).is_empty());
        let games = store.load(43);
        assert_eq!(games.len(), 1);
        assert_eq!(games.get(&8), Some(&known(5)));
    }

    #[test]
    fn an_unreadable_file_is_empty_and_is_replaced() {
        let (_dir, store) = store();
        store.keep(42, 7, known(90)).unwrap();
        std::fs::write(&store.path, b"{\"user_id\": 42, \"games\": {\"7\": ").unwrap();
        assert!(store.load(42).is_empty());
        store.keep(42, 8, known(5)).unwrap();
        assert_eq!(store.load(42).get(&8), Some(&known(5)));
    }

    #[test]
    fn forgetting_deletes_the_file() {
        let (_dir, store) = store();
        store.forget().unwrap();
        store.keep(42, 7, known(90)).unwrap();
        store.forget().unwrap();
        assert!(store.load_any().is_none());
        assert!(!store.path.exists());
    }

    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, store) = store();
        store.keep(42, 7, known(90)).unwrap();
        let mode = std::fs::metadata(&store.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }

    #[test]
    fn zero_minutes_show_nothing() {
        assert_eq!(known(0).seconds(), None);
        assert_eq!(known(3).seconds(), Some(180));
    }
}
