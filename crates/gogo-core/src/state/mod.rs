//! state.json load/save — atomic, fsync, fs4 advisory lock (`docs/design/06` §2/§3).

use serde::{Deserialize, Serialize};

use crate::state::records::InstallRecord;
use crate::state::store::{StateDir, Store};

pub mod cache;
mod folder;
pub mod local;
pub mod playtime;
pub mod records;
pub mod sessions;
mod store;

pub(crate) use folder::Emptied;
pub use folder::PrivateDir;
pub(crate) use store::FolderError;

/// A variable that names a path. An empty value counts as unset.
pub(crate) fn path_var(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

/// `GOGO_HOME`, or the directory a test put in its place.
pub fn gogo_home() -> Option<std::ffi::OsString> {
    #[cfg(feature = "test-util")]
    if let Some(home) = TEST_HOME.get() {
        return Some(home.clone().into_os_string());
    }
    path_var("GOGO_HOME")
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
/// state.json exists but can't be read (design 06 §2a). The message names the file
/// and how to recover. A frontend tells it from other failures by downcasting.
#[derive(Debug)]
pub struct Unreadable(String);

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreadable {}

/// state.json `why`: an [`Unreadable`] naming the file and how to recover.
fn unreadable(why: impl std::fmt::Display) -> anyhow::Error {
    anyhow::Error::new(Unreadable(format!(
        "{} {why}: gogo will not write over it. Move it aside (or run \
         `gogo verify --rebuild --reset-records`), then `gogo verify --rebuild` \
         records the downloaded files again",
        State::path().display()
    )))
}

/// An io error that says nothing about the file (too many open files, no memory,
/// an interrupted or would-block call): it is not [`Unreadable`], so nothing is
/// ever moved aside because of it.
fn about_the_process(e: &std::io::Error) -> bool {
    use rustix::io::Errno;
    e.raw_os_error().is_some_and(|n| {
        [
            Errno::MFILE,
            Errno::NFILE,
            Errno::NOMEM,
            Errno::INTR,
            Errno::AGAIN,
        ]
        .iter()
        .any(|k| k.raw_os_error() == n)
    })
}

/// The most state.json is read or written at: 64 MiB. A record is about half a KiB
/// pretty-printed, so this is over a hundred thousand records, many times a big
/// library's, while a huge file can't fill memory or hold the lock for long.
const MAX_STORE_BYTES: u64 = 64 << 20;

/// The records file, in the state dir.
const FILE_NAME: &str = "state.json";

/// How many names [`State::set_aside`] tries.
const SET_ASIDE_TRIES: u32 = 100;

/// What [`State::set_aside`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum SetAside {
    /// There was no state.json.
    Missing,
    /// It reads fine: nothing was moved.
    Readable,
    /// It could not be read and now is here.
    Moved(std::path::PathBuf),
}

/// Local install state (`docs/design/06` §3).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    /// One record per downloaded `files[]` entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installs: Vec<InstallRecord>,
    /// Why the last save of a record was refused (memory only, never written).
    #[serde(skip)]
    unsaved: Option<String>,
}

impl State {
    /// Absolute path of state.json (`docs/design/06` §1; GOGO_HOME flattens).
    pub fn path() -> std::path::PathBuf {
        state_dir().join(FILE_NAME)
    }

    /// Load the records. A missing state.json is an empty state; one that exists
    /// but cannot be read (not valid JSON, not a regular file, an io error) is an
    /// error and is never treated as empty, so nothing writes over it
    /// (`docs/design/06` §2a). B5: takes the advisory lock briefly (shared) so a
    /// concurrent writer's rename never interleaves with this read.
    pub fn load() -> anyhow::Result<Self> {
        let Some(dir) = StateDir::open(false)? else {
            return Ok(Self::default());
        };
        if matches!(
            rustix::fs::statat(dir.fd(), FILE_NAME, rustix::fs::AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        ) {
            return Ok(Self::default());
        }
        let lock = StateLock::shared(dir)?;
        Ok(Self::read_store(&lock.dir)?.unwrap_or_default())
    }

    /// Read state.json: `None` when there is none. A link is followed only when
    /// it can be trusted (see [`store`]); the file is opened without waiting
    /// (`O_NONBLOCK`, so a FIFO never blocks) and must be a regular file. The
    /// caller holds the lock.
    fn read_store(dir: &StateDir) -> anyhow::Result<Option<Self>> {
        Self::read_store_capped(dir, MAX_STORE_BYTES)
    }

    /// [`State::read_store`] with the size cap as a parameter (for the tests).
    fn read_store_capped(dir: &StateDir, cap: u64) -> anyhow::Result<Option<Self>> {
        Self::read_in(&Store::resolve(dir)?, cap)
    }

    /// Read the file `store` resolved to.
    fn read_in(store: &Store, cap: u64) -> anyhow::Result<Option<Self>> {
        use std::io::Read;

        if !store.exists {
            return Ok(None);
        }
        let Some(mut file) = store.open()? else {
            return Ok(None);
        };
        let meta = file.metadata().map_err(|e| {
            if about_the_process(&e) {
                e.into()
            } else {
                unreadable(format!("could not be read ({e})"))
            }
        })?;
        if !meta.file_type().is_file() {
            return Err(unreadable("is not a regular file"));
        }
        let too_big = || unreadable(format!("is larger than {} MiB", cap >> 20));
        if meta.len() > cap {
            return Err(too_big());
        }
        // The length was checked on the handle, but the file can still grow.
        let mut raw = Vec::new();
        (&mut file)
            .take(cap + 1)
            .read_to_end(&mut raw)
            .map_err(|e| {
                if about_the_process(&e) {
                    e.into()
                } else {
                    unreadable(format!("could not be read ({e})"))
                }
            })?;
        if raw.len() as u64 > cap {
            return Err(too_big());
        }
        serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|e| unreadable(format!("is not valid JSON ({e})")))
    }

    /// Why the last record save was refused, if one was and no save worked since.
    /// The records in memory then hold what the disk does not.
    pub fn unsaved(&self) -> Option<&str> {
        self.unsaved.as_deref()
    }

    /// Set a record aside in memory only, because [`State::update`] refused.
    pub(crate) fn hold(&mut self, why: String, change: impl FnOnce(&mut Self)) {
        change(self);
        self.unsaved = Some(why);
    }

    /// Atomic save: temp + fsync + rename, under the advisory state lock (B5: held
    /// only for the short write window).
    pub fn save(&self) -> anyhow::Result<()> {
        let lock = StateLock::exclusive()?;
        self.write(&lock.dir)
    }

    /// Change the state on disk: re-read it, apply `change` and save, all under
    /// the exclusive lock, so records another process wrote meanwhile survive.
    /// `self` ends up holding what was saved. A missing file keeps `self` as the
    /// base; a file that exists but cannot be read (see [`State::load`]) is an
    /// error, `change` does not run and nothing is written, so a store that could
    /// not be read is never written over.
    pub fn update(&mut self, change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        let lock = StateLock::exclusive()?;
        // Resolved once: the read and the write are of the same file.
        let store = Store::resolve(&lock.dir)?;
        if let Some(on_disk) = Self::read_in(&store, MAX_STORE_BYTES)? {
            *self = on_disk;
        }
        change(self);
        self.write_in(&store, MAX_STORE_BYTES)?;
        self.unsaved = None;
        Ok(())
    }

    /// `verify --rebuild --reset-records`: when state.json can't be read, move it
    /// aside to `state.json.bad-<time>`, a name nothing has (the rename never
    /// replaces), so the records start fresh. One that reads fine, or none, is not
    /// moved. The only code that renames the records file.
    pub fn set_aside() -> anyhow::Result<SetAside> {
        use rustix::fs::RenameFlags;
        use rustix::io::Errno;

        let lock = StateLock::exclusive()?;
        let dir = lock.dir.fd();
        match Self::read_store(&lock.dir) {
            Ok(Some(_)) => return Ok(SetAside::Readable),
            Ok(None) => return Ok(SetAside::Missing),
            // Only a file that can't be read is moved; any other failure is the
            // caller's to see.
            Err(e) if e.downcast_ref::<Unreadable>().is_some() => {}
            Err(e) => return Err(e),
        }
        let stamp = crate::time::secs_z(jiff::Timestamp::now()).replace([':', '-'], "");
        for n in 0u32..SET_ASIDE_TRIES {
            let name = match n {
                0 => format!("state.json.bad-{stamp}"),
                n => format!("state.json.bad-{stamp}-{n}"),
            };
            match rustix::fs::renameat_with(dir, FILE_NAME, dir, &name, RenameFlags::NOREPLACE) {
                Ok(()) => return Ok(SetAside::Moved(state_dir().join(name))),
                // That name is taken: the next one.
                Err(Errno::EXIST | Errno::NOTEMPTY) => {}
                // No such rename here: refuse rather than risk replacing a file.
                #[cfg(target_vendor = "apple")]
                Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP | Errno::NOTSUP) => {
                    anyhow::bail!(
                        "this filesystem can't move state.json aside without risking a \
                         file that is there; move it by hand"
                    )
                }
                #[cfg(not(target_vendor = "apple"))]
                Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => {
                    anyhow::bail!(
                        "this filesystem can't move state.json aside without risking a \
                         file that is there; move it by hand"
                    )
                }
                Err(e) => return Err(std::io::Error::from(e).into()),
            }
        }
        anyhow::bail!("could not find a free name for state.json.bad-*; move state.json by hand")
    }

    /// Delete state.json (sign-out purge): under the exclusive lock, through the state
    /// dir handle, by name. A link there is removed itself, never followed. Nothing is
    /// made when there is no state dir; no file is no error.
    pub(crate) fn remove_file() -> std::io::Result<()> {
        use rustix::io::Errno;

        if !StateDir::exists().map_err(std::io::Error::other)? {
            return Ok(());
        }
        let lock = StateLock::exclusive().map_err(std::io::Error::other)?;
        match rustix::fs::unlinkat(lock.dir.fd(), FILE_NAME, rustix::fs::AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// The write itself; the caller holds the exclusive lock.
    fn write(&self, dir: &StateDir) -> anyhow::Result<()> {
        self.write_capped(dir, MAX_STORE_BYTES)
    }

    /// [`State::write`] with the size cap as a parameter (for the tests).
    fn write_capped(&self, dir: &StateDir, cap: u64) -> anyhow::Result<()> {
        self.write_in(&Store::resolve(dir)?, cap)
    }

    /// Save into the file `store` resolved to: temp beside it, fsync, rename. A
    /// state.json that is a link stays one, and its target gets the save. A save
    /// over the cap is refused before anything is touched, so gogo never writes a
    /// file it would then refuse to read.
    fn write_in(&self, store: &Store, cap: u64) -> anyhow::Result<()> {
        use std::io::Write;

        let text = serde_json::to_string_pretty(self)?;
        anyhow::ensure!(
            text.len() as u64 <= cap,
            "the download records are larger than {} MiB, more than gogo reads back; \
             they were not saved",
            cap >> 20
        );
        let mut file = store.create_temp()?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        store.commit()
    }
}

/// The B5 state lock: advisory `fs4` lock on `state.lock`, short-held (write window)
/// or briefly shared (reads) — `gogo list` never fails because a download is running.
/// Download exclusivity is separate: per-destination `.part` flocks in the engine
/// (06 §1). A second process skips locked destinations with a `Warn`. It holds the
/// state dir it was taken in, which everything under the lock goes through.
struct StateLock {
    file: std::fs::File,
    dir: StateDir,
}

impl StateLock {
    /// `state.lock` in `dir`: no truncate (the lock's content is never used), never
    /// through a link, and without waiting on a FIFO that took its place.
    fn lock_file(dir: &StateDir) -> anyhow::Result<std::fs::File> {
        folder::lock_file_in(dir.fd(), "state.lock", &state_dir().join("state.lock"))
    }

    fn shared(dir: StateDir) -> anyhow::Result<Self> {
        let file = Self::lock_file(&dir)?;
        file.lock_shared()?;
        Ok(Self { file, dir })
    }

    /// Opens the state dir, making it when it is missing.
    fn exclusive() -> anyhow::Result<Self> {
        let dir = StateDir::open(true)?.expect("a state dir that was asked for");
        let file = Self::lock_file(&dir)?;
        file.lock()?;
        Ok(Self { file, dir })
    }
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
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

    /// Path computation only: nothing is read or created.
    #[test]
    fn an_empty_gogo_home_or_gogo_config_counts_as_unset() {
        let _guard = crate::test_util::env_lock();
        const NAMES: [&str; 2] = ["GOGO_HOME", "GOGO_CONFIG"];
        let old = NAMES.map(std::env::var_os);
        let paths = || {
            [
                state_dir(),
                data_root(),
                cache::cache_dir(),
                crate::auth::sign_out::cover_cache_dir(),
                crate::config::Config::path(),
                crate::config::Config::default_path(),
                crate::linuxapp::game::desktop_path("1"),
            ]
        };
        // SAFETY: env mutation under the shared env mutex.
        let _ = NAMES.map(|name| unsafe { std::env::remove_var(name) });
        let unset = paths();
        // SAFETY: as above.
        let _ = NAMES.map(|name| unsafe { std::env::set_var(name, "") });
        let (home, empty) = (gogo_home(), paths());
        for (name, value) in NAMES.into_iter().zip(old) {
            // SAFETY: as above.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
        assert_eq!(home, None);
        assert_eq!(empty, unset);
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
        let dir = crate::test_util::private_tmp();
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

        // Corrupt state is an error, never an empty state, and stays as it is.
        std::fs::write(State::path(), "{not json").unwrap();
        assert!(State::load().is_err());
        let mut held = State::default();
        let mut ran = false;
        assert!(held.update(|_| ran = true).is_err());
        assert!(!ran, "the change is not applied");
        assert_eq!(std::fs::read_to_string(State::path()).unwrap(), "{not json");

        // A record held in memory is flagged until a save works.
        held.hold("why".into(), |_| {});
        assert_eq!(held.unsaved(), Some("why"));
        std::fs::remove_file(State::path()).unwrap();
        held.update(|_| {}).unwrap();
        assert_eq!(held.unsaved(), None);

        unsafe { std::env::remove_var("GOGO_HOME") };
    }

    #[test]
    fn update_never_writes_over_a_store_it_could_not_read() {
        let dir = crate::test_util::private_tmp();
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
        assert!(State::load().is_err(), "a directory is not an empty store");

        unsafe { std::env::remove_var("GOGO_HOME") };
    }

    /// A FIFO never blocks the reader, a link to a regular file is followed, a
    /// link to nothing is an error.
    #[test]
    fn non_regular_files_are_refused_without_blocking() {
        let dir = crate::test_util::private_tmp();
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
        let path = State::path();

        assert!(
            std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success(),
            "mkfifo"
        );
        assert!(State::load().is_err());
        assert!(State::default().update(|_| {}).is_err());
        std::fs::remove_file(&path).unwrap();

        let real = dir.path().join("real.json");
        std::fs::write(&real, r#"{"installs":[]}"#).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert!(State::load().unwrap().installs.is_empty());
        std::fs::remove_file(&real).unwrap();
        assert!(State::load().is_err(), "a link to nothing");

        unsafe { std::env::remove_var("GOGO_HOME") };
    }

    #[test]
    fn set_aside_moves_the_file_to_a_name_nothing_has() {
        let dir = crate::test_util::private_tmp();
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };

        assert_eq!(State::set_aside().unwrap(), SetAside::Missing);
        // One that reads fine stays.
        std::fs::write(State::path(), r#"{"installs":[]}"#).unwrap();
        assert_eq!(State::set_aside().unwrap(), SetAside::Readable);
        assert!(State::path().is_file());

        let mut moved = Vec::new();
        for text in ["one", "two", "three"] {
            std::fs::write(State::path(), text).unwrap();
            let SetAside::Moved(to) = State::set_aside().unwrap() else {
                panic!("a file that can't be read moves");
            };
            moved.push(to);
            assert!(!State::path().exists());
        }
        // A name that is taken is never replaced.
        let stamp_free = moved[0].clone();
        assert_eq!(std::fs::read_to_string(&stamp_free).unwrap(), "one");
        let mut names: Vec<_> = moved.iter().collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 3, "no name is used twice");
        let kept: Vec<_> = moved
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        assert_eq!(kept, ["one", "two", "three"]);
        assert!(State::load().unwrap().installs.is_empty());

        unsafe { std::env::remove_var("GOGO_HOME") };
    }

    fn open_dir() -> StateDir {
        StateDir::open(true).unwrap().unwrap()
    }

    /// A scratch `GOGO_HOME` for one test (env mutex held until dropped).
    struct Home {
        dir: tempfile::TempDir,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn new() -> Self {
            let dir = crate::test_util::private_tmp();
            let guard = crate::test_util::env_lock();
            // SAFETY: env mutation under the shared env mutex.
            unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
            Self { dir, _guard: guard }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            // SAFETY: still under the shared env mutex.
            unsafe { std::env::remove_var("GOGO_HOME") };
        }
    }

    #[test]
    fn a_link_at_state_lock_is_refused_and_its_target_untouched() {
        let home = Home::new();
        let victim = home.dir.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, home.dir.path().join("state.lock")).unwrap();
        let e = State::default().save().unwrap_err();
        assert!(e.to_string().contains("is a link"), "{e}");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    }

    #[test]
    fn the_lock_file_is_not_truncated() {
        let home = Home::new();
        let lock = home.dir.path().join("state.lock");
        std::fs::write(&lock, "kept").unwrap();
        State::default().save().unwrap();
        assert_eq!(std::fs::read_to_string(&lock).unwrap(), "kept");
    }

    #[test]
    fn a_stale_temp_file_is_replaced_not_followed() {
        let home = Home::new();
        let tmp = home.dir.path().join("state.json.tmp");
        // A leftover regular file.
        std::fs::write(&tmp, "stale").unwrap();
        State::default().save().unwrap();
        assert!(!tmp.exists());
        // A planted link: the link goes, what it points to is untouched.
        let victim = home.dir.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, &tmp).unwrap();
        State::default().save().unwrap();
        assert!(!tmp.exists());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        // A dangling link is not created through either.
        let missing = home.dir.path().join("missing");
        std::os::unix::fs::symlink(&missing, &tmp).unwrap();
        State::default().save().unwrap();
        assert!(!missing.exists());
    }

    #[test]
    fn a_directory_at_the_temp_name_is_an_error() {
        let home = Home::new();
        let tmp = home.dir.path().join("state.json.tmp");
        std::fs::create_dir(&tmp).unwrap();
        let e = State::default().save().unwrap_err();
        assert!(e.to_string().contains("state.json.tmp"), "{e}");
        assert!(tmp.is_dir());
        assert!(!State::path().exists());
    }

    fn state_with(n: usize) -> State {
        let mut state = State::default();
        for i in 0..n {
            state.installs.push(InstallRecord {
                product_id: i as u64,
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
        }
        state
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("tmp"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_symlinked_state_json_stays_a_link_and_its_target_gets_the_save() {
        let home = Home::new();
        let elsewhere = crate::test_util::private_tmp();
        let target = elsewhere.path().join("dotfiles-state.json");
        std::fs::write(&target, r#"{"installs":[]}"#).unwrap();
        std::os::unix::fs::symlink(&target, State::path()).unwrap();

        state_with(2).save().unwrap();
        assert!(
            std::fs::symlink_metadata(State::path())
                .unwrap()
                .is_symlink()
        );
        assert_eq!(std::fs::read_link(State::path()).unwrap(), target);
        assert_eq!(State::load().unwrap().installs.len(), 2);
        let on_disk: State = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(on_disk.installs.len(), 2);

        let mut state = State::default();
        state.update(|s| s.installs.clear()).unwrap();
        assert!(
            std::fs::symlink_metadata(State::path())
                .unwrap()
                .is_symlink()
        );
        assert!(leftovers(elsewhere.path()).is_empty());
        assert!(leftovers(home.dir.path()).is_empty());
    }

    #[test]
    fn a_chain_of_relative_links_resolves_to_the_end() {
        let home = Home::new();
        let sub = home.dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("real.json"), r#"{"installs":[]}"#).unwrap();
        std::os::unix::fs::symlink("real.json", sub.join("hop.json")).unwrap();
        std::os::unix::fs::symlink("sub/hop.json", State::path()).unwrap();

        state_with(1).save().unwrap();
        assert!(
            std::fs::symlink_metadata(State::path())
                .unwrap()
                .is_symlink()
        );
        assert!(
            std::fs::symlink_metadata(sub.join("hop.json"))
                .unwrap()
                .is_symlink()
        );
        let on_disk: State =
            serde_json::from_slice(&std::fs::read(sub.join("real.json")).unwrap()).unwrap();
        assert_eq!(on_disk.installs.len(), 1);
        assert!(leftovers(&sub).is_empty());
    }

    #[test]
    fn a_link_to_nothing_or_to_a_directory_is_not_saved_over() {
        let home = Home::new();
        let missing = home.dir.path().join("missing.json");
        std::os::unix::fs::symlink(&missing, State::path()).unwrap();
        assert!(state_with(1).save().is_err());
        assert!(State::default().update(|_| {}).is_err());
        assert!(!missing.exists());
        assert!(
            std::fs::symlink_metadata(State::path())
                .unwrap()
                .is_symlink()
        );

        std::fs::remove_file(State::path()).unwrap();
        let d = home.dir.path().join("adir");
        std::fs::create_dir(&d).unwrap();
        std::os::unix::fs::symlink(&d, State::path()).unwrap();
        assert!(state_with(1).save().is_err());
        assert!(d.is_dir());
        assert!(
            std::fs::symlink_metadata(State::path())
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn set_aside_moves_the_link_itself_and_leaves_its_target() {
        let home = Home::new();
        let target = home.dir.path().join("real.json");
        std::fs::write(&target, "{not json").unwrap();
        std::os::unix::fs::symlink(&target, State::path()).unwrap();
        let SetAside::Moved(to) = State::set_aside().unwrap() else {
            panic!("a corrupt target moves");
        };
        assert!(std::fs::symlink_metadata(&to).unwrap().is_symlink());
        assert!(!State::path().exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{not json");

        // A link to a readable file stays where it is.
        std::fs::write(&target, r#"{"installs":[]}"#).unwrap();
        std::os::unix::fs::symlink(&target, State::path()).unwrap();
        assert_eq!(State::set_aside().unwrap(), SetAside::Readable);
        assert!(
            std::fs::symlink_metadata(State::path())
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn a_state_file_over_the_cap_is_refused_like_a_corrupt_one() {
        let home = Home::new();
        state_with(3).save().unwrap();
        let size = std::fs::metadata(State::path()).unwrap().len();
        // At the cap it reads; one byte under it does not.
        assert_eq!(
            State::read_store_capped(&open_dir(), size)
                .unwrap()
                .unwrap()
                .installs
                .len(),
            3
        );
        let e = State::read_store_capped(&open_dir(), size - 1).unwrap_err();
        assert!(e.downcast_ref::<Unreadable>().is_some(), "{e}");
        assert!(e.to_string().contains("is larger than"), "{e}");

        // A sparse file far over the real cap is refused without being read.
        std::fs::File::create(State::path())
            .unwrap()
            .set_len(MAX_STORE_BYTES + 1)
            .unwrap();
        let e = State::load().unwrap_err();
        assert!(e.downcast_ref::<Unreadable>().is_some(), "{e}");
        assert!(State::default().update(|_| {}).is_err());
        assert_eq!(
            std::fs::metadata(State::path()).unwrap().len(),
            MAX_STORE_BYTES + 1,
            "nothing is written over it"
        );
        // set_aside moves it like any unreadable file.
        assert!(matches!(State::set_aside().unwrap(), SetAside::Moved(_)));

        // Through a link too.
        let target = home.dir.path().join("big.json");
        std::fs::File::create(&target)
            .unwrap()
            .set_len(MAX_STORE_BYTES + 1)
            .unwrap();
        std::os::unix::fs::symlink(&target, State::path()).unwrap();
        assert!(State::load().is_err());
    }

    #[test]
    fn a_save_over_the_cap_is_refused_and_writes_nothing() {
        let home = Home::new();
        let state = state_with(3);
        let size = serde_json::to_string_pretty(&state).unwrap().len() as u64;
        let e = state.write_capped(&open_dir(), size - 1).unwrap_err();
        assert!(e.downcast_ref::<Unreadable>().is_none());
        assert!(e.to_string().contains("were not saved"), "{e}");
        assert!(!State::path().exists());
        assert!(leftovers(home.dir.path()).is_empty());
        state.write_capped(&open_dir(), size).unwrap();
        assert_eq!(State::load().unwrap().installs.len(), 3);
    }

    use std::os::unix::fs::PermissionsExt as _;

    fn chmod(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_state_dir_others_can_write_is_refused_whatever_is_in_it() {
        let home = Home::new();
        let elsewhere = crate::test_util::private_tmp();
        let victim = elsewhere.path().join("config.json");
        std::fs::write(&victim, r#"{"auths":{}}"#).unwrap();
        std::os::unix::fs::symlink(&victim, State::path()).unwrap();

        for mode in [0o770, 0o707, 0o777, 0o1777] {
            chmod(home.dir.path(), mode);
            let shown = home.dir.path().display().to_string();
            let mut ran = false;
            for e in [
                state_with(1).save().unwrap_err(),
                State::load().unwrap_err(),
                State::default().update(|_| ran = true).unwrap_err(),
                State::set_aside().unwrap_err(),
            ] {
                assert!(e.to_string().contains(&format!("chmod 700 {shown}")), "{e}");
                assert!(e.downcast_ref::<Unreadable>().is_none(), "{e}");
            }
            assert!(!ran);
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), r#"{"auths":{}}"#);
            assert!(leftovers(elsewhere.path()).is_empty());
            assert!(!home.dir.path().join("state.lock").exists());
        }
        // Private: the link is followed and the target gets the save.
        chmod(home.dir.path(), 0o700);
        std::fs::write(&victim, r#"{"installs":[]}"#).unwrap();
        state_with(1).save().unwrap();
        assert_eq!(State::load().unwrap().installs.len(), 1);
        // 0750 and 0755 can't be written by others: fine.
        for mode in [0o750, 0o755, 0o500] {
            chmod(home.dir.path(), mode);
            assert_eq!(State::load().unwrap().installs.len(), 1);
        }
        chmod(home.dir.path(), 0o700);
    }

    #[test]
    fn a_link_swapped_between_the_read_and_the_write_does_not_redirect_the_write() {
        let home = Home::new();
        let real = home.dir.path().join("real.json");
        let victim = home.dir.path().join("victim.json");
        std::fs::write(&real, r#"{"installs":[]}"#).unwrap();
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&real, State::path()).unwrap();

        let mut state = State::default();
        state
            .update(|s| {
                // Another process (not holding our advisory lock) swaps the link.
                std::fs::remove_file(State::path()).unwrap();
                std::os::unix::fs::symlink(&victim, State::path()).unwrap();
                s.installs = state_with(1).installs;
            })
            .unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        let saved: State = serde_json::from_slice(&std::fs::read(&real).unwrap()).unwrap();
        assert_eq!(
            saved.installs.len(),
            1,
            "the file that was read got the save"
        );
    }

    #[test]
    fn a_directory_swapped_for_a_link_meanwhile_does_not_redirect_the_write() {
        let home = Home::new();
        let dotfiles = home.dir.path().join("dotfiles");
        let moved = home.dir.path().join("moved");
        let other = home.dir.path().join("other");
        for d in [&dotfiles, &other] {
            std::fs::create_dir(d).unwrap();
        }
        std::fs::write(dotfiles.join("real.json"), r#"{"installs":[]}"#).unwrap();
        std::fs::write(other.join("real.json"), "precious").unwrap();
        std::os::unix::fs::symlink("dotfiles/real.json", State::path()).unwrap();

        State::default()
            .update(|s| {
                std::fs::rename(&dotfiles, &moved).unwrap();
                std::os::unix::fs::symlink(&other, &dotfiles).unwrap();
                s.installs = state_with(1).installs;
            })
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(other.join("real.json")).unwrap(),
            "precious"
        );
        assert!(leftovers(&other).is_empty());
        let saved: State =
            serde_json::from_slice(&std::fs::read(moved.join("real.json")).unwrap()).unwrap();
        assert_eq!(saved.installs.len(), 1);
    }

    #[test]
    fn a_loop_of_links_is_refused() {
        let home = Home::new();
        std::os::unix::fs::symlink("state.json", State::path()).unwrap();
        let e = State::load().unwrap_err();
        assert!(e.downcast_ref::<Unreadable>().is_some(), "{e}");
        assert!(e.to_string().contains("too many links"), "{e}");
        let e = state_with(1).save().unwrap_err();
        assert!(e.to_string().contains("too many links"), "{e}");
        drop(home);
    }

    #[test]
    fn a_links_temp_file_has_a_name_of_its_own() {
        let home = Home::new();
        let target = home.dir.path().join("real.json");
        std::fs::write(&target, r#"{"installs":[]}"#).unwrap();
        std::os::unix::fs::symlink(&target, State::path()).unwrap();
        // Someone else's file by the old, plain name is never touched.
        let other = home.dir.path().join("real.json.tmp");
        std::fs::write(&other, "not ours").unwrap();
        // Our own leftover is replaced.
        std::fs::write(home.dir.path().join(".real.json.gogo-tmp"), "stale").unwrap();
        state_with(1).save().unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "not ours");
        assert!(!home.dir.path().join(".real.json.gogo-tmp").exists());
        assert_eq!(State::load().unwrap().installs.len(), 1);
    }

    #[test]
    fn a_save_keeps_the_mode_of_the_file_it_replaces() {
        let home = Home::new();
        state_with(1).save().unwrap();
        assert_eq!(mode_of(&State::path()), 0o600, "a new file is private");
        for mode in [0o600, 0o644] {
            chmod(&State::path(), mode);
            state_with(2).save().unwrap();
            assert_eq!(mode_of(&State::path()), mode);
        }
        let real = home.dir.path().join("real.json");
        std::fs::rename(State::path(), &real).unwrap();
        chmod(&real, 0o640);
        std::os::unix::fs::symlink(&real, State::path()).unwrap();
        state_with(3).save().unwrap();
        assert_eq!(mode_of(&real), 0o640);
    }

    #[test]
    fn a_fifo_at_state_lock_is_an_error_not_a_hang() {
        let home = Home::new();
        let lock = home.dir.path().join("state.lock");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&lock)
                .status()
                .unwrap()
                .success(),
            "mkfifo"
        );
        // No reader: the open fails at once. With a reader the open works, and the
        // handle is not a regular file.
        assert!(state_with(1).save().is_err());
        use std::os::unix::fs::OpenOptionsExt as _;
        let _reader = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&lock)
            .unwrap();
        let e = state_with(1).save().unwrap_err();
        assert!(e.to_string().contains("not a regular file"), "{e}");
        assert!(!State::path().exists());
    }

    #[test]
    fn a_symlinked_directory_in_a_shared_dir_is_refused() {
        let home = Home::new();
        let area = crate::test_util::private_tmp();
        let shared = area.path().join("shared");
        let real = area.path().join("real");
        let victim_dir = area.path().join("victim");
        for d in [&shared, &real, &victim_dir] {
            std::fs::create_dir(d).unwrap();
        }
        std::fs::write(real.join("state.json"), r#"{"installs":[]}"#).unwrap();
        std::fs::write(victim_dir.join("state.json"), r#"{"auths":{}}"#).unwrap();
        // The user's own link, through a directory name in a shared dir that
        // someone else can repoint.
        std::os::unix::fs::symlink(&real, shared.join("gogo")).unwrap();
        std::os::unix::fs::symlink(shared.join("gogo").join("state.json"), State::path()).unwrap();
        for mode in [0o707, 0o757, 0o777] {
            chmod(&shared, mode);
            let e = state_with(1).save().unwrap_err();
            assert!(e.downcast_ref::<Unreadable>().is_some(), "{e}");
            assert!(State::load().is_err());
        }
        assert_eq!(
            std::fs::read_to_string(real.join("state.json")).unwrap(),
            r#"{"installs":[]}"#
        );
        // Private again: the same path is followed.
        chmod(&shared, 0o700);
        state_with(1).save().unwrap();
        assert!(real.join("state.json").is_file());
        let saved: State =
            serde_json::from_slice(&std::fs::read(real.join("state.json")).unwrap()).unwrap();
        assert_eq!(saved.installs.len(), 1);
        // Swapping the name for another dir changes nothing about the check, and the
        // victim was never written.
        assert_eq!(
            std::fs::read_to_string(victim_dir.join("state.json")).unwrap(),
            r#"{"auths":{}}"#
        );
        drop(home);
    }

    #[test]
    fn a_plain_directory_in_a_shared_one_on_the_way_is_refused() {
        let home = Home::new();
        let shared = home.dir.path().join("shared");
        let inner = shared.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("state.json"), r#"{"installs":[]}"#).unwrap();
        // No link in the shared dir itself, only a name looked up in it.
        std::os::unix::fs::symlink("shared/inner/state.json", State::path()).unwrap();
        for mode in [0o707, 0o777] {
            chmod(&shared, mode);
            let e = state_with(1).save().unwrap_err();
            assert!(e.downcast_ref::<Unreadable>().is_some(), "{e}");
            assert!(State::load().is_err());
        }
        assert_eq!(
            std::fs::read_to_string(inner.join("state.json")).unwrap(),
            r#"{"installs":[]}"#
        );
        // Private: followed. The final directory itself may be shared.
        chmod(&shared, 0o700);
        chmod(&inner, 0o777);
        state_with(1).save().unwrap();
        assert_eq!(State::load().unwrap().installs.len(), 1);
    }

    #[test]
    fn an_absolute_target_through_private_dirs_is_followed_and_a_shared_final_dir_is_fine() {
        let home = Home::new();
        let area = crate::test_util::private_tmp();
        let real = area.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("state.json"), r#"{"installs":[]}"#).unwrap();
        std::fs::create_dir(area.path().join("sub")).unwrap();
        std::os::unix::fs::symlink(&real, area.path().join("via")).unwrap();
        std::os::unix::fs::symlink(
            area.path()
                .join("sub")
                .join("..")
                .join("via")
                .join("state.json"),
            State::path(),
        )
        .unwrap();
        // The dir that holds the file itself may be anyone's.
        chmod(&real, 0o777);
        state_with(2).save().unwrap();
        assert_eq!(State::load().unwrap().installs.len(), 2);
        assert!(
            std::fs::symlink_metadata(State::path())
                .unwrap()
                .is_symlink()
        );
        drop(home);
    }

    /// Run `f` with `GOGO_HOME` at `path` (env mutex held).
    fn at_home<T>(path: &Path, f: impl FnOnce() -> T) -> T {
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", path) };
        let out = f();
        unsafe { std::env::remove_var("GOGO_HOME") };
        out
    }

    #[test]
    fn a_state_dir_is_made_private_with_its_parents_whatever_the_umask() {
        // The umask is the process's: the body runs in a child process (see `with_umasks`).
        crate::test_util::with_umasks(
            "state::tests::a_state_dir_is_made_private_with_its_parents_whatever_the_umask",
            &[0o000],
            || {
                let area = crate::test_util::private_tmp();
                let home = area.path().join("a").join("b").join("gogo");
                at_home(&home, || State::default().save()).unwrap();
                for d in ["a", "a/b", "a/b/gogo"] {
                    assert_eq!(mode_of(&area.path().join(d)), 0o700, "{d}");
                }
                // A load makes nothing.
                let none = area.path().join("none");
                assert!(at_home(&none, State::load).unwrap().installs.is_empty());
                assert!(!none.exists());
            },
        );
    }

    #[test]
    fn the_private_tempdir_is_0700_whatever_the_umask() {
        // The child process runs the body under each umask (see `with_umasks`).
        crate::test_util::with_umasks(
            "state::tests::the_private_tempdir_is_0700_whatever_the_umask",
            &[0o000, 0o002, 0o022, 0o077],
            || {
                let dir = crate::test_util::private_tmp();
                assert_eq!(mode_of(dir.path()), 0o700);
            },
        );
    }

    #[test]
    fn a_state_dir_through_a_shared_folder_is_refused_unless_it_is_sticky() {
        let area = crate::test_util::private_tmp();
        let shared = area.path().join("shared");
        std::fs::create_dir_all(shared.join("mid")).unwrap();
        let home = shared.join("mid").join("gogo");
        // Someone else could have moved a folder of the user's to `mid`.
        for mode in [0o707, 0o777] {
            chmod(&shared, mode);
            let e = at_home(&home, || State::default().save()).unwrap_err();
            assert!(e.to_string().contains("on the way"), "{e}");
            assert!(!home.exists(), "{mode:o}");
        }
        // A sticky one (/tmp's kind): names can be added but not moved or removed.
        chmod(&shared, 0o1777);
        at_home(&home, || State::default().save()).unwrap();
        assert_eq!(mode_of(&home), 0o700);
        chmod(&shared, 0o707);
        assert!(at_home(&home, State::load).is_err());
        // The folder that holds the state dir counts too, not only those before it.
        let direct = shared.join("direct");
        for mode in [0o707, 0o777] {
            chmod(&shared, mode);
            let e = at_home(&direct, || State::default().save()).unwrap_err();
            assert!(e.to_string().contains("can be changed by others"), "{e}");
            assert!(e.to_string().contains("chmod go-w"), "{e}");
            assert!(
                !direct.exists(),
                "nothing is made in a folder that is refused"
            );
        }
        chmod(&shared, 0o1777);
        at_home(&direct, || State::default().save()).unwrap();
        assert_eq!(mode_of(&direct), 0o700);
    }

    #[test]
    fn a_group_writable_parent_is_fine_only_with_a_per_user_group() {
        let area = crate::test_util::private_tmp();
        let parent = area.path().join("parent");
        std::fs::create_dir(&parent).unwrap();
        chmod(&parent, 0o775);
        let home = parent.join("mid").join("gogo");
        std::fs::create_dir(parent.join("mid")).unwrap();
        let me = store::Me::get();
        let r = at_home(&home, || State::default().save());
        if me.gid == me.euid {
            // A per-user group (the way a umask of 002 is used): the walk goes through.
            r.unwrap();
            assert!(at_home(&home, State::load).unwrap().installs.is_empty());
        } else {
            // A shared group: anyone in it can move `mid`.
            let e = r.unwrap_err();
            assert!(e.to_string().contains("on the way"), "{e}");
            assert!(!home.exists());
        }
        // Writable by others as well: never.
        chmod(&parent, 0o777);
        assert!(at_home(&home, State::load).is_err());
    }

    #[test]
    fn a_link_to_the_state_dir_is_followed_only_where_nobody_else_can_make_one() {
        let area = crate::test_util::private_tmp();
        let real = area.path().join("real");
        let victim = area.path().join("victim");
        for d in [&real, &victim] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        let shared = area.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::os::unix::fs::symlink(&victim, shared.join("gogo")).unwrap();
        std::os::unix::fs::symlink("../real", shared.join("mine")).unwrap();
        for (mode, ok) in [
            (0o700, true),
            (0o777, false),
            (0o1777, false),
            (0o707, false),
        ] {
            chmod(&shared, mode);
            let r = at_home(&shared.join("mine"), || state_with(1).save());
            assert_eq!(r.is_ok(), ok, "{mode:o}: {r:?}");
            let r = at_home(&shared.join("gogo"), || State::default().save());
            assert_eq!(r.is_ok(), mode == 0o700, "{mode:o}");
            std::fs::remove_file(real.join("state.json")).ok();
            std::fs::remove_file(victim.join("state.json")).ok();
        }
        // A private link to a private folder: the records go there and the state dir is the
        // folder the link names.
        chmod(&shared, 0o700);
        at_home(&shared.join("mine"), || state_with(2).save()).unwrap();
        assert!(real.join("state.json").is_file());
        assert_eq!(
            at_home(&shared.join("mine"), State::load)
                .unwrap()
                .installs
                .len(),
            2
        );
        // The link must lead to a folder that is closed to others, like any state dir.
        chmod(&real, 0o770);
        assert!(at_home(&shared.join("mine"), State::load).is_err());
    }

    #[test]
    fn a_state_dir_swapped_for_a_link_after_it_was_opened_does_not_redirect_the_save() {
        let area = crate::test_util::private_tmp();
        let home = area.path().join("gogo");
        let moved = area.path().join("moved");
        let other = area.path().join("other");
        std::fs::create_dir(&other).unwrap();
        chmod(&other, 0o700);
        at_home(&home, || {
            State::default().save().unwrap();
            // The lock is taken, and so the state dir opened; then the folder is
            // swapped for a link to another one of the user's.
            let lock = StateLock::exclusive().unwrap();
            std::fs::rename(&home, &moved).unwrap();
            std::os::unix::fs::symlink(&other, &home).unwrap();
            state_with(1).write(&lock.dir).unwrap();
            drop(lock);
            // The next operation walks the path again, and finds the link: that is
            // a link to a folder of the user's in a private parent, so it is followed.
            assert!(State::load().is_ok());
        });
        assert!(leftovers(&other).is_empty());
        assert!(!other.join("state.json").exists());
        let saved: State =
            serde_json::from_slice(&std::fs::read(moved.join("state.json")).unwrap()).unwrap();
        assert_eq!(saved.installs.len(), 1);
    }

    #[test]
    fn sign_out_removes_the_records_by_name_through_the_state_dir() {
        let home = Home::new();
        // Nothing there, and no state dir: nothing made.
        let none = home.dir.path().join("none");
        // SAFETY: env mutation under the shared env mutex (held by `home`).
        unsafe { std::env::set_var("GOGO_HOME", &none) };
        State::remove_file().unwrap();
        assert!(!none.exists());
        unsafe { std::env::set_var("GOGO_HOME", home.dir.path()) };
        state_with(1).save().unwrap();
        State::remove_file().unwrap();
        assert!(!State::path().exists());
        State::remove_file().unwrap();
        // A link there goes, its target stays.
        let target = home.dir.path().join("target.json");
        std::fs::write(&target, "kept").unwrap();
        std::os::unix::fs::symlink(&target, State::path()).unwrap();
        State::remove_file().unwrap();
        assert!(std::fs::symlink_metadata(State::path()).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
        // A state dir that can't be trusted is an error, and nothing is removed.
        std::fs::write(State::path(), "x").unwrap();
        chmod(home.dir.path(), 0o777);
        assert!(State::remove_file().is_err());
        assert!(State::path().exists());
    }

    #[test]
    fn a_folder_that_can_only_be_searched_is_walked_through() {
        let area = crate::test_util::private_tmp();
        let outer = area.path().join("outer");
        let home = outer.join("gogo");
        std::fs::create_dir_all(&home).unwrap();
        chmod(&home, 0o700);
        chmod(&outer, 0o711);
        let r = at_home(&home, || {
            State::default().save()?;
            State::load()
        });
        chmod(&outer, 0o700);
        r.unwrap();
    }

    #[test]
    fn the_lock_file_is_private_and_a_wider_one_is_closed() {
        let home = Home::new();
        State::default().save().unwrap();
        let lock = home.dir.path().join("state.lock");
        assert_eq!(mode_of(&lock), 0o600);
        chmod(&lock, 0o666);
        State::default().save().unwrap();
        assert_eq!(mode_of(&lock), 0o600);
        chmod(&lock, 0o644);
        State::load().unwrap();
        assert_eq!(mode_of(&lock), 0o600);
    }

    #[test]
    fn a_state_dir_with_many_missing_parents_is_made_and_a_dangling_link_loads_empty() {
        let area = crate::test_util::private_tmp();
        let deep = area.path().join("a/b/c/d/e/f/g/h/i/j/k/gogo");
        at_home(&deep, || State::default().save()).unwrap();
        assert!(deep.join("state.json").is_file());
        // A link to nothing: a load finds no records, a save is an error.
        let link = area.path().join("link");
        std::os::unix::fs::symlink(area.path().join("missing"), &link).unwrap();
        assert!(at_home(&link, State::load).unwrap().installs.is_empty());
        assert!(at_home(&link, || State::default().save()).is_err());
        assert!(!area.path().join("missing").exists());
    }
}
