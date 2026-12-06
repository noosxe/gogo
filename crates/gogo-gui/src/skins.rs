//! The installed skins, and which one is chosen (design 25 §9, design 27 §10).

use std::io;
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
        let raw = crate::prefs::read_setting(&self.state, CHOICE, 128)?;
        let text = String::from_utf8(raw).ok()?;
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

/// Writes `line` to the file `name` in the GUI's state folder, atomically, through a
/// handle on the folder that was walked and checked once (so a link in a shared parent
/// can't send it elsewhere). `Ok` means it is kept: a folder that can't be synced
/// afterwards is only logged.
pub(crate) fn keep(state: &Path, name: &str, line: &str) -> io::Result<()> {
    let dir = gogo::state::PrivateDir::open(state, true)
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("the folder is not there"))?;
    dir.write_atomic(name, format!("{line}\n").as_bytes())
}

/// The GUI's state folder (design 25 §9). A `fictional` run has one only under
/// `GOGO_HOME`, so that it never reads or changes the real one.
pub(crate) fn state_folder(fictional: bool) -> Option<PathBuf> {
    let moved = std::env::var_os("GOGO_HOME").is_some_and(|h| !h.is_empty());
    (moved || !fictional).then(|| gogo::state::state_dir().join("gui"))
}

/// A temporary folder that is 0700 whatever the umask and the user's groups: the folder
/// the settings go in is walked and vetted, and a 0775 parent is refused unless the group
/// is a per-user one.
#[cfg(test)]
pub(crate) fn private_tmp() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .expect("a temporary folder")
}

#[cfg(test)]
mod tests {
    use std::fs;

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
        let tmp = private_tmp();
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

    /// A link in a folder others can write is not followed: nothing is kept in, or read
    /// from, the folder it points at.
    #[test]
    fn a_link_in_a_shared_folder_does_not_redirect_the_state_folder() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = private_tmp();
        let (victim, shared) = (tmp.path().join("victim"), tmp.path().join("shared"));
        fs::create_dir(&victim).expect("a folder");
        fs::create_dir(&shared).expect("a folder");
        fs::write(victim.join(CHOICE), "other").expect("a write");
        std::os::unix::fs::symlink(&victim, shared.join("gui")).expect("a link");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).expect("a mode");
        let skins = Skins::new(tmp.path().join("skins"), shared.join("gui"));
        assert!(skins.choose("mine").is_err());
        assert_eq!(skins.chosen(), None);
        assert_eq!(
            fs::read_to_string(victim.join(CHOICE)).expect("read"),
            "other"
        );
        assert_eq!(fs::read_dir(&victim).expect("the folder").count(), 1);
    }
}
