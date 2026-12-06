//! state.json load/save — atomic, fsync, fs4 advisory lock (`docs/design/06` §2/§3).

use serde::{Deserialize, Serialize};

use crate::state::records::InstallRecord;

pub mod cache;
pub mod local;
pub mod records;

/// `GOGO_HOME`, or the directory a test put in its place.
pub(crate) fn gogo_home() -> Option<std::ffi::OsString> {
    #[cfg(feature = "test-util")]
    if let Some(home) = TEST_HOME.get() {
        return Some(home.clone().into_os_string());
    }
    std::env::var_os("GOGO_HOME")
}

#[cfg(feature = "test-util")]
static TEST_HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Keep this process's state, cache and data files under `dir`, for the tests of
/// crates that cannot set `GOGO_HOME` without `unsafe`.
///
/// The first call wins for the whole process, and returns the directory in effect.
/// Tests that need a directory of their own rely on nextest running each test in its
/// own process; under `cargo test` they would share the first one.
#[cfg(feature = "test-util")]
pub fn set_test_home(dir: std::path::PathBuf) -> std::path::PathBuf {
    TEST_HOME.get_or_init(|| dir).clone()
}

/// Base dir for machine state (`docs/design/06` §1): `$XDG_STATE_HOME/gogo` on Linux,
/// `~/Library/Application Support/gogo` on macOS; `GOGO_HOME` collapses everything.
pub fn state_dir() -> std::path::PathBuf {
    if let Some(home) = gogo_home() {
        return std::path::PathBuf::from(home);
    }
    if let Some(dir) = dirs::state_dir() {
        return dir.join("gogo");
    }
    match dirs::data_dir() {
        Some(dir) => dir.join("gogo"),
        None => std::path::PathBuf::from(".gogo"),
    }
}

/// Base dir for the runtime and game store (design 18 §6, O7): `runtimes/`,
/// `renderers/`, `games/`, `compat/`. `$XDG_DATA_HOME/gogo` on Linux;
/// `~/Library/Application Support/gogo` on macOS, where it is the same dir
/// as [`state_dir`]. `GOGO_HOME` collapses everything.
pub fn data_root() -> std::path::PathBuf {
    data_root_from(gogo_home(), dirs::data_dir())
}

fn data_root_from(
    gogo_home: Option<std::ffi::OsString>,
    data_dir: Option<std::path::PathBuf>,
) -> std::path::PathBuf {
    if let Some(home) = gogo_home {
        return std::path::PathBuf::from(home);
    }
    match data_dir {
        Some(dir) => dir.join("gogo"),
        None => std::path::PathBuf::from(".gogo"),
    }
}

/// Root of the per-game run logs, `<root>/<gogid>/` (design 18 §6):
/// `~/Library/Logs/gogo` on macOS, `<state_dir>/logs` on Linux
/// (`$XDG_STATE_HOME/gogo/logs`; `GOGO_HOME` flattens it there too).
pub fn logs_root() -> std::path::PathBuf {
    logs_root_for(
        cfg!(target_os = "macos"),
        &dirs::home_dir().unwrap_or_default(),
        &state_dir(),
    )
}

fn logs_root_for(
    macos: bool,
    home: &std::path::Path,
    state_dir: &std::path::Path,
) -> std::path::PathBuf {
    if macos {
        home.join("Library/Logs/gogo")
    } else {
        state_dir.join("logs")
    }
}
/// Local install state (`docs/design/06` §3).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    /// One record per downloaded `files[]` entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installs: Vec<InstallRecord>,
}

impl State {
    /// Absolute path of state.json (`docs/design/06` §1; GOGO_HOME flattens).
    pub fn path() -> std::path::PathBuf {
        state_dir().join("state.json")
    }

    /// Load or default; corrupt state → warn + default (never hard-fail reads).
    /// B5: takes the advisory lock briefly (shared) so a concurrent writer's rename
    /// never interleaves with this read.
    pub fn load() -> anyhow::Result<Self> {
        let path = Self::path();
        if !path.is_file() {
            return Ok(Self::default());
        }
        let _lock = StateLock::shared()?;
        let raw = std::fs::read_to_string(&path)?;
        match serde_json::from_str(&raw) {
            Ok(state) => Ok(state),
            Err(e) => {
                tracing::warn!("state.json corrupt ({e}) — starting from default");
                Ok(Self::default())
            }
        }
    }

    /// Atomic save: temp + fsync + rename, under the advisory state lock (B5: held
    /// only for the short write window).
    pub fn save(&self) -> anyhow::Result<()> {
        let _lock = StateLock::exclusive()?;
        self.write()
    }

    /// Change the state on disk: re-read it, apply `change` and save, all under
    /// the exclusive lock, so records another process wrote meanwhile survive.
    /// `self` ends up holding what was saved. A missing file keeps `self` as the
    /// base; a file that exists but cannot be read is an error and nothing is
    /// written, so a store that could not be read is never written over. (A file
    /// that reads but is not valid JSON still keeps `self` as the base, as `load`
    /// treats it as empty.)
    pub fn update(&mut self, change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        let _lock = StateLock::exclusive()?;
        match std::fs::read_to_string(Self::path()) {
            Ok(raw) => {
                if let Ok(on_disk) = serde_json::from_str(&raw) {
                    *self = on_disk;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow::Error::new(e).context("state.json could not be read")),
        }
        change(self);
        self.write()
    }

    /// The write itself; the caller holds the exclusive lock.
    fn write(&self) -> anyhow::Result<()> {
        use std::io::Write;

        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        // Best-effort directory fsync so the rename itself is durable.
        if let Some(parent) = path.parent()
            && let Ok(dir) = std::fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

/// The B5 state lock: advisory `fs4` lock on `state.lock`, short-held (write window)
/// or briefly shared (reads) — `gogo list` never fails because a download is running.
/// Download exclusivity is separate: per-destination `.part` flocks in the engine
/// (06 §1). A second process skips locked destinations with a `Warn`.
struct StateLock(std::fs::File);

impl StateLock {
    fn lock_file() -> anyhow::Result<std::fs::File> {
        let path = state_dir().join("state.lock");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(std::fs::File::create(path)?)
    }

    fn shared() -> anyhow::Result<Self> {
        let file = Self::lock_file()?;
        file.lock_shared()?;
        Ok(Self(file))
    }

    fn exclusive() -> anyhow::Result<Self> {
        let file = Self::lock_file()?;
        file.lock()?;
        Ok(Self(file))
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn data_root_is_the_data_dir_unless_gogo_home_flattens() {
        let xdg = PathBuf::from("/home/u/.local/share");
        assert_eq!(
            data_root_from(None, Some(xdg.clone())),
            Path::new("/home/u/.local/share/gogo")
        );
        assert_eq!(
            data_root_from(Some("/tmp/gh".into()), Some(xdg)),
            Path::new("/tmp/gh")
        );
        assert_eq!(data_root_from(None, None), Path::new(".gogo"));
    }

    /// macOS: the store doesn't move (design 18 §6) — `state_dir()` there
    /// falls back to the data dir, which is what `data_root()` is.
    #[cfg(target_os = "macos")]
    #[test]
    fn data_root_is_the_state_dir_on_macos() {
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::remove_var("GOGO_HOME") };
        assert_eq!(data_root(), state_dir());
        assert!(data_root().ends_with("Library/Application Support/gogo"));
    }

    #[test]
    fn logs_root_per_os() {
        let (home, state) = (Path::new("/Users/me"), Path::new("/s/gogo"));
        assert_eq!(
            logs_root_for(true, home, state),
            Path::new("/Users/me/Library/Logs/gogo")
        );
        assert_eq!(logs_root_for(false, home, state), Path::new("/s/gogo/logs"));
    }

    #[test]
    fn round_trip_and_corrupt_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };

        assert!(State::load().unwrap().installs.is_empty());

        let mut state = State::default();
        state.installs.push(InstallRecord {
            product_id: 7,
            dlc_id: None,
            product_title: Some("Game".into()),
            file_id: "en1installer0".into(),
            entry_id: "en1installer0".into(),
            kind: "installer".into(),
            version: Some("1".into()),
            build_id: None,
            checksum_ts: Some(9),
            size: 1,
            path: "Game/a.exe".into(),
            installed_at: "2026-10-09T00:00:00Z".into(),
        });
        state.save().unwrap();
        assert_eq!(State::load().unwrap().installs.len(), 1);

        // Corrupt state → warn + default, never a hard failure.
        std::fs::write(State::path(), "{not json").unwrap();
        assert!(State::load().unwrap().installs.is_empty());

        unsafe { std::env::remove_var("GOGO_HOME") };
    }

    #[test]
    fn update_never_writes_over_a_store_it_could_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };

        // No file yet: the in-memory state is the base and is written.
        let mut state = State::default();
        state.update(|_| {}).unwrap();
        assert!(State::path().is_file());

        // A state.json that exists but cannot be read (a dir stands in for it):
        // an error, and nothing is written over it.
        std::fs::remove_file(State::path()).unwrap();
        std::fs::create_dir(State::path()).unwrap();
        let mut ran = false;
        let e = state.update(|_| ran = true);
        assert!(e.is_err());
        assert!(!ran, "the change is not applied");
        assert!(State::path().is_dir());
        assert!(!State::path().with_extension("json.tmp").exists());

        unsafe { std::env::remove_var("GOGO_HOME") };
    }
}
