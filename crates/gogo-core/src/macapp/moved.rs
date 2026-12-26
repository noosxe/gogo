//! Where a game's `.app` is now. gogo records where it was built, and people
//! then drag it to an Applications folder (#1183).

use std::path::{Path, PathBuf};

use super::error::MacAppError;
use super::launch::{GameDirs, GameState, write_atomic};
use super::{bundle, relocate};

/// Where a game's app is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    /// Where it was recorded, or in an Applications folder.
    At(PathBuf),
    /// The recorded one is gone, and each Applications folder has one: which
    /// is the one in use is not gogo's to guess.
    Twice(PathBuf, PathBuf),
    /// Not found. It may still be in use in a folder gogo doesn't look in, or
    /// on a disk that isn't connected.
    Nowhere,
}

/// The app of `gogid`, recorded at `recorded`. When nothing is there any more,
/// an app of the same name directly in `/Applications` or `~/Applications` is
/// it, if it is this game's and [`bundle::launcher_of`] would run it. Reads only.
pub fn locate(recorded: &Path, gogid: &str) -> Located {
    if recorded.is_dir() {
        return Located::At(recorded.to_path_buf());
    }
    let Some(name) = recorded.file_name() else {
        return Located::Nowhere;
    };
    let mut found = app_folders()
        .into_iter()
        .map(|folder| folder.join(name))
        .filter(|app| bundle::launcher_of(app, gogid).is_some());
    match (found.next(), found.next()) {
        (Some(app), None) => Located::At(app),
        (Some(one), Some(other)) => Located::Twice(one, other),
        _ => Located::Nowhere,
    }
}

#[cfg(not(any(test, feature = "test-util", feature = "test-support")))]
fn app_folders() -> Vec<PathBuf> {
    // Neither exists elsewhere, and a Linux game has no `.app`.
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let home = dirs::home_dir().map(|home| home.join("Applications"));
    [Some(PathBuf::from("/Applications")), home]
        .into_iter()
        .flatten()
        .collect()
}

/// A test never looks in this machine's own folders: only in those it names, as a
/// `PATH`-like list. A release build has no such variable.
#[cfg(any(test, feature = "test-util", feature = "test-support"))]
fn app_folders() -> Vec<PathBuf> {
    std::env::var_os("GOGO_TEST_APPLICATIONS")
        .map(|folders| std::env::split_paths(&folders).collect())
        .unwrap_or_default()
}

/// [`locate`]d, for what only reads the app: `recorded`, if that is all there is
/// to say.
pub fn now(recorded: &Path, gogid: &str) -> PathBuf {
    match locate(recorded, gogid) {
        Located::At(app) => app,
        _ => recorded.to_path_buf(),
    }
}

impl GameState {
    pub fn bundle_now(&self) -> PathBuf {
        now(&self.bundle, &self.gogid)
    }

    /// [`Self::bundle_now`], for what changes the game: an error with two.
    pub fn the_bundle(&self) -> Result<PathBuf, MacAppError> {
        if let Located::Twice(one, other) = locate(&self.bundle, &self.gogid) {
            return Err(MacAppError::Apps(format!(
                "the app of {} is in two places: {} and {}. Remove the one you don't use, or \
                 choose one with `gogo mac-app setup {} --bundle <path>`",
                self.gogid,
                one.display(),
                other.display(),
                self.gogid
            )));
        }
        Ok(self.bundle_now())
    }
}

/// [`GameState::the_bundle`]'s error, before anything of the game is changed.
pub fn refuse_two(gogid: &str) -> Result<(), MacAppError> {
    // A state that can't be read is for setup to report.
    match GameState::load(&GameDirs::for_game(gogid)?.state_toml) {
        Ok(Some(state)) => state.the_bundle().map(drop),
        _ => Ok(()),
    }
}

/// Record that the app of `gogid` is at `app` now, not at `was`. Under the
/// game's lock; what another process recorded meanwhile stays.
pub fn record(gogid: &str, was: &Path, app: &Path) -> Result<(), MacAppError> {
    let _lock = relocate::lock_game(gogid)?;
    let path = GameDirs::for_game(gogid)?.state_toml;
    let Some(mut state) = GameState::load(&path)?.filter(|state| state.bundle == was) else {
        return Ok(());
    };
    state.bundle = app.to_path_buf();
    write_atomic(
        &path,
        &toml::to_string(&state).expect("GameState always serializes"),
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::macapp::launch;
    use std::os::unix::fs::PermissionsExt as _;

    const ID: &str = "1207659013";

    pub(in crate::macapp) fn build(app: &Path, gogid: &str) {
        let (dir, name) = (app.parent().unwrap(), app.file_stem().unwrap());
        let b = bundle::layout(dir, name.to_str().unwrap());
        bundle::create_layout(&b).unwrap();
        bundle::write_info_plist(&b, "Game", "game", None).unwrap();
        launch::write_launcher(&b.macos, "Game").unwrap();
        std::fs::write(b.resources.join("launch.conf"), "").unwrap();
        let toml = format!(
            "schema = {}\ngogid = \"{gogid}\"\ntitle = \"Game\"\nruntime = \"wine/1\"\n\
             renderer = \"wined3d\"\nexe = 'C:\\GOG\\G\\g.exe'\nworkdir = 'C:\\GOG\\G'\n\
             [gogo]\npath = \"/gogo\"\nstate = \"/nowhere\"\n",
            launch::SCHEMA
        );
        std::fs::write(b.resources.join("gogo-launch.toml"), toml).unwrap();
    }

    #[test]
    fn a_moved_app_is_found_only_when_it_is_this_games_and_safe() {
        let tmp = tempfile::tempdir().unwrap();
        let _g = crate::test_util::env_lock();
        let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
        let folders = std::env::join_paths([&one, &two]).unwrap();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_TEST_APPLICATIONS", folders) };
        let home = tmp.path().join("home");
        // SAFETY: as above.
        unsafe { std::env::set_var("GOGO_HOME", &home) };
        let recorded = tmp.path().join("out/Game.app");
        let find = || locate(&recorded, ID);
        assert_eq!(find(), Located::Nowhere);
        // Not looked for in subfolders, nor under another name.
        build(&one.join("sub/Game.app"), ID);
        build(&one.join("Other.app"), ID);
        assert_eq!(find(), Located::Nowhere);
        // Another game's app of the same name.
        let (first, second) = (one.join("Game.app"), two.join("Game.app"));
        build(&first, "1");
        assert_eq!(find(), Located::Nowhere);
        build(&second, ID);
        assert_eq!(find(), Located::At(second.clone()));
        // The one a portable launcher recorded is looked for too.
        let root = GameDirs::for_game(ID).unwrap().root;
        std::fs::create_dir_all(&root).unwrap();
        let marker = format!("stamp=s\nbundle={}\n", recorded.display());
        std::fs::write(root.join("portable"), marker).unwrap();
        let portable = crate::macapp::portable::portable_target(ID);
        assert_eq!(portable.as_deref(), Some(&*second));
        // Writable by anyone.
        let mode = |mode| {
            std::fs::set_permissions(&second, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o777);
        assert_eq!(find(), Located::Nowhere);
        mode(0o755);
        std::fs::remove_dir_all(&first).unwrap();
        build(&first, ID);
        assert_eq!(find(), Located::Twice(first, second));
        // The recorded one wins while it is there.
        std::fs::create_dir_all(&recorded).unwrap();
        assert_eq!(find(), Located::At(recorded.clone()));
        unsafe {
            std::env::remove_var("GOGO_TEST_APPLICATIONS");
            std::env::remove_var("GOGO_HOME");
        }
    }

    #[test]
    fn a_new_path_is_recorded_unless_another_was_meanwhile() {
        let home = tempfile::tempdir().unwrap();
        let _g = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", home.path()) };
        let path = GameDirs::for_game(ID).unwrap().state_toml;
        let text = |bundle: &str| {
            format!(
                "schema = 1\ngogid = \"{ID}\"\nbundle = \"{bundle}\"\nruntime = \"wine/1\"\n\
                 renderer = \"wined3d\"\nverbs = [\"a\"]\nstamp = \"s\"\ngogo_version = \"0\"\n"
            )
        };
        write_atomic(&path, &text("/out/G.app")).unwrap();
        let (was, now) = (Path::new("/out/G.app"), Path::new("/Applications/G.app"));
        {
            let _busy = relocate::lock_game(ID).unwrap();
            assert!(record(ID, was, now).is_err());
        }
        record(ID, was, now).unwrap();
        let read = || std::fs::read_to_string(&path).unwrap();
        assert_eq!(read(), text("/Applications/G.app"), "and nothing else");
        record(ID, was, Path::new("/late/G.app")).unwrap();
        assert_eq!(read(), text("/Applications/G.app"));
        unsafe { std::env::remove_var("GOGO_HOME") };
    }
}
