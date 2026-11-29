//! The installed skins, and which one is chosen (design 25 §9, design 27 §10).

use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use gogo_skin::SkinFolder;

/// The built-in skin's name, and the choice when there is no other.
pub(crate) const DEFAULT: &str = "default";

/// The file in the GUI's state folder that holds the chosen skin's name.
const CHOICE: &str = "active-skin";

/// The skin folder and where the choice is kept.
#[derive(Debug, Clone)]
pub(crate) struct Skins {
    pub(crate) folder: SkinFolder,
    state: PathBuf,
}

impl Skins {
    pub(crate) fn new(folder: impl Into<PathBuf>, state: impl Into<PathBuf>) -> Skins {
        Skins {
            folder: SkinFolder::new(folder.into()),
            state: state.into(),
        }
    }

    /// The places of design 25 §9, under `GOGO_HOME` when that is set. A `fictional` run
    /// has them only then, so that it never reads or changes the real ones.
    pub(crate) fn resolve(fictional: bool) -> Option<Skins> {
        state_folder(fictional)
            .map(|state| Skins::new(gogo::state::data_root().join("skins"), state))
    }

    /// What can be chosen: the built-in skins, then the installed ones. An installed
    /// skin can't take a built-in's name.
    pub(crate) fn choices(&self) -> Vec<String> {
        let mut choices = built_in_names();
        choices.extend(self.folder.names());
        choices
    }

    /// The name chosen before, installed or not. `None` when there is none that is shaped
    /// like a skin's name.
    pub(crate) fn chosen(&self) -> Option<String> {
        let mut text = String::new();
        File::open(self.state.join(CHOICE))
            .and_then(|f| f.take(128).read_to_string(&mut text))
            .ok()?;
        let name = text.trim();
        named(name).then(|| name.to_owned())
    }

    /// Keeps `name` as the choice. `Ok` means it is kept.
    pub(crate) fn choose(&self, name: &str) -> io::Result<()> {
        keep(&self.state, CHOICE, name)
    }
}

/// The names of the built-in skins, Default first.
pub(crate) fn built_in_names() -> Vec<String> {
    gogo_skins::builtin()
        .iter()
        .map(|skin| skin.name.to_owned())
        .collect()
}

/// Whether `name` is shaped like a skin's name (design 27 §2): safe to show and to keep.
pub(crate) fn named(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Writes `line` to the file `name` in the GUI's state folder, atomically. `Ok` means it
/// is kept: a folder that can't be synced afterwards is only logged.
pub(crate) fn keep(state: &Path, name: &str, line: &str) -> io::Result<()> {
    fs::create_dir_all(state)?;
    let new = state.join(format!(".{name}.{}", std::process::id()));
    let written = File::create(&new)
        .and_then(|mut file| {
            writeln!(file, "{line}")?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&new, state.join(name)));
    if let Err(e) = written {
        // There may be nothing to remove.
        let _ = fs::remove_file(&new);
        return Err(e);
    }
    if let Err(e) = File::open(state).and_then(|dir| dir.sync_all()) {
        tracing::warn!("{name} is saved, but its folder was not synced: {e}");
    }
    Ok(())
}

/// The GUI's state folder (design 25 §9). A `fictional` run has one only under
/// `GOGO_HOME`, so that it never reads or changes the real one.
pub(crate) fn state_folder(fictional: bool) -> Option<PathBuf> {
    let moved = std::env::var_os("GOGO_HOME").is_some_and(|h| !h.is_empty());
    (moved || !fictional).then(|| gogo::state::state_dir().join("gui"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A built-in's name can't be installed over, so it can't be shadowed either.
    #[test]
    fn every_built_in_name_is_reserved() {
        for name in built_in_names() {
            assert!(
                gogo_skin::import::RESERVED_NAMES.contains(&name.as_str()),
                "{name}"
            );
        }
    }

    #[test]
    fn the_choice_is_kept_and_only_a_name_is_read_back() {
        let tmp = tempfile::tempdir().expect("a temporary folder");
        let skins = Skins::new(tmp.path().join("skins"), tmp.path().join("gui"));
        assert_eq!(skins.chosen(), None);
        assert_eq!(skins.choices(), built_in_names());
        assert_eq!(skins.choices()[0], DEFAULT);

        skins.choose("mine").expect("a write");
        assert_eq!(skins.chosen().as_deref(), Some("mine"));
        assert_eq!(fs::read_dir(&skins.state).expect("the folder").count(), 1);

        // A write that fails leaves nothing behind.
        let kept = skins.state.join(CHOICE);
        fs::remove_file(&kept).expect("removed");
        fs::create_dir_all(kept.join("in-the-way")).expect("folders");
        assert!(skins.choose("mine").is_err());
        assert_eq!(fs::read_dir(&skins.state).expect("the folder").count(), 1);
        fs::remove_dir_all(&kept).expect("removed");

        for bad in ["../mine", "a/b", "Mine", ""] {
            fs::write(skins.state.join(CHOICE), bad).expect("a write");
            assert_eq!(skins.chosen(), None, "{bad:?}");
        }
    }
}
