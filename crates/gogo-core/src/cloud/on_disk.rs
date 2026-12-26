//! What this machine alone knows of a Mac-built game's cloud saves, for the desktop app:
//! no network, no account, nothing written. The game can write any of these files, so
//! each is read with a size limit and never through a link.

use std::path::Path;

use super::client_id::{self, InfoId};
use super::error::CloudError;
use super::{record, remote_config};
use crate::macapp::guarded;
use crate::macapp::launch::GameDirs;

/// The largest file read; gogo's and GOG's own are far smaller.
const MAX_FILE: u64 = 16 << 20;

/// What the files say of a game's saves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDisk {
    /// The cached cloud configuration has no cloud saves for the game. False too when
    /// there is none, or the game's client id isn't known.
    pub disabled: bool,
    /// When the sync record says the saves were last synced (RFC 3339).
    pub last_sync: Option<String>,
}

fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    guarded::read_up_to(path, MAX_FILE)
}

/// The saves of the game `gogid`; `None` when it isn't set up here.
pub fn of_mac_game(gogid: u64) -> Result<Option<OnDisk>, CloudError> {
    let dirs =
        GameDirs::for_game(&gogid.to_string()).map_err(|e| CloudError::Game(e.to_string()))?;
    if !dirs.root.is_dir() {
        return Ok(None);
    }
    let record = record::load_by(&record::default_dir(), gogid, read)?;
    let client = client_id(&dirs, gogid);
    let config = client.as_deref().and_then(remote_config::load_cached);
    Ok(Some(OnDisk {
        disabled: config.is_some_and(|c| !c.windows_storage().is_some_and(|s| s.enabled)),
        // Another client's record is no record, as for `saves status`.
        last_sync: record
            .filter(|r| client.as_ref().is_none_or(|c| *c == r.client_id))
            .and_then(|r| r.last_sync)
            .map(|at| at.to_string()),
    }))
}

/// As [`super::locations::Game::client_id`] finds it.
fn client_id(dirs: &GameDirs, gogid: u64) -> Option<String> {
    let drive_c = dirs.prefix.join("drive_c");
    let info = crate::linuxapp::dlc_installer::info_in(&dirs.game, gogid).or_else(|| {
        // A link could lead anywhere, and the search walks what is there.
        let own = drive_c.symlink_metadata().is_ok_and(|m| m.is_dir());
        own.then(|| crate::linuxapp::dlc_installer::find_info(&drive_c, gogid))?
    });
    match info.map(|p| client_id::read_info_by(&p, read)) {
        Some(InfoId::Id(id)) => Some(id),
        _ => client_id::kept_manifest_id_by(&dirs.root, read),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macapp::guarded;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const INFO: &str = r#"{"gameId":"10","clientId":"123456"}"#;
    const MANIFEST: &str = r#"{"manifest":{"clientId":"777"}}"#;

    #[test]
    fn the_client_is_found_in_the_games_own_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = GameDirs::at(dir.path().join("game"));
        assert_eq!(client_id(&dirs, 10), None);

        let manifest = crate::gog::build_manifest::path(&dirs.root);
        write(&manifest, MANIFEST);
        assert_eq!(client_id(&dirs, 10).as_deref(), Some("777"));

        // A prefix whose drive is a link: what it leads to is not searched.
        let outside = dir.path().join("outside");
        write(&outside.join("GOG/goggame-10.info"), INFO);
        std::fs::create_dir_all(&dirs.prefix).unwrap();
        let drive_c = dirs.prefix.join("drive_c");
        std::os::unix::fs::symlink(&outside, &drive_c).unwrap();
        assert_eq!(client_id(&dirs, 10).as_deref(), Some("777"));

        std::fs::remove_file(&drive_c).unwrap();
        std::fs::rename(&outside, &drive_c).unwrap();
        assert_eq!(client_id(&dirs, 10).as_deref(), Some("123456"));

        // The depot lane's files come first; a link or one that is too large is not used.
        let info = dirs.game.join("goggame-10.info");
        write(&info, &INFO.replace("123456", "55"));
        assert_eq!(client_id(&dirs, 10).as_deref(), Some("55"));
        let elsewhere = dir.path().join("elsewhere.info");
        std::fs::rename(&info, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &info).unwrap();
        assert_eq!(client_id(&dirs, 10).as_deref(), Some("777"), "a link");
        std::fs::rename(&elsewhere, &info).unwrap();
        let file = std::fs::File::options().write(true).open(&info).unwrap();
        file.set_len(MAX_FILE + 1).unwrap();
        assert_eq!(client_id(&dirs, 10).as_deref(), Some("777"));
        assert!(guarded::read_up_to(&info, MAX_FILE + 1).is_ok());
    }
}
