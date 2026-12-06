//! Which folder `game.open_folder` means (design 26 §4.3). The app finds it from what
//! is on this machine; a skin names only the kind and never sees the path. Nothing is
//! written, and a folder that isn't there is not made.

use std::path::{Path, PathBuf};

use gogo::cloud::locations::{self, Game, Lane};
use gogo::cloud::remote_config;
use gogo::macapp::launch::GameDirs;
use gogo::state::State;
use gogo_gui_model::ErrorView;

use super::engine::unread_records;
use super::local::UnreadRecords;

#[cfg(all(test, target_os = "linux"))]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Which {
    /// A built game's files, else its downloads.
    Game,
    Prefix,
    Logs,
    Saves,
}

impl Which {
    pub(super) fn from_word(word: &str) -> Option<Which> {
        match word {
            "game" => Some(Which::Game),
            "prefix" => Some(Which::Prefix),
            "logs" => Some(Which::Logs),
            "saves" => Some(Which::Saves),
            _ => None,
        }
    }

    /// Off Linux the app knows only the downloads.
    pub(super) fn supported(self) -> bool {
        cfg!(target_os = "linux") || self == Which::Game
    }
}

/// Why there is nothing to open.
pub(super) fn missing(which: Which) -> ErrorView {
    let why = match which {
        Which::Game => "Nothing of this game is on this machine.",
        Which::Prefix => "This game has no prefix on this machine.",
        Which::Logs => "This game has not written a launch log yet.",
        Which::Saves => "No save folder of this game is known on this machine yet.",
    };
    ErrorView::usage("There is no folder to open", why)
}

/// The folder, if it is there. Only the game's downloads need the download records,
/// and without them the downloads can't be told from none.
pub(super) fn find(
    id: u64,
    which: Which,
    download_dir: &Path,
) -> Result<Option<PathBuf>, ErrorView> {
    let gogid = id.to_string();
    let linux = cfg!(target_os = "linux");
    let dir = match which {
        Which::Game => {
            let built = linux
                .then(|| Game::find(&gogid, Lane::host()).ok())
                .flatten()
                .map(|game| game.layout.game_files)
                .filter(|dir| dir.is_dir());
            match built {
                Some(dir) => Some(dir),
                None => downloads(id, download_dir)?,
            }
        }
        Which::Prefix => linux
            .then(|| GameDirs::for_game(&gogid).ok())
            .flatten()
            .map(|dirs| dirs.prefix),
        Which::Logs => linux.then(|| gogo::state::logs_root().join(&gogid)),
        Which::Saves => linux.then(|| saves(&gogid)).flatten(),
    };
    Ok(dir.filter(|dir| dir.is_dir()))
}

/// The folder of the game's downloaded files: the base game's, else a DLC's.
fn downloads(id: u64, download_dir: &Path) -> Result<Option<PathBuf>, ErrorView> {
    let mut records = State::load()
        .map_err(|_| unread_records(&UnreadRecords))?
        .installs;
    records.retain(|r| r.product_id == id);
    records.sort_by_key(|r| r.dlc_id.is_some());
    Ok(records
        .iter()
        .filter_map(|r| Some(download_dir.join(r.path.parent()?)))
        .find(|dir| dir.is_dir()))
}

/// The first cloud-save location that is there, by the cached cloud configuration.
fn saves(gogid: &str) -> Option<PathBuf> {
    let game = Game::find(gogid, Lane::host()).ok()?;
    let client = game.client_id().ok()?;
    let config = remote_config::load_cached(&client)?;
    locations::resolve(&config, &client, &game.layout)
        .locations
        .into_iter()
        .map(|location| location.path)
        .find(|dir| dir.is_dir())
}
