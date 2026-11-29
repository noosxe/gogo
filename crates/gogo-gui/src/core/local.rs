//! What is on this machine, read and never written (design 25 §2).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gogo::gog::catalog::Os;
use gogo::macapp::apps::App;
use gogo::state::State;

/// A downloaded file as the install records name it.
pub(crate) type FileKey = (u64, Option<u64>, String);

/// A game set up on this machine.
#[derive(Debug, Clone, Default)]
pub(crate) struct Built {
    /// As the install records it, if they do.
    pub title: Option<String>,
    /// A Linux build, else a macOS one.
    pub linux: bool,
    pub bytes: u64,
    pub runtime: Option<String>,
    /// The runtime is a folder of the user's own, so [`Built::runtime`] has no name.
    pub custom_runtime: bool,
    pub renderer: Option<String>,
    /// Version and build id, for a depot build that records both.
    pub installed_build: Option<(String, String)>,
    pub dlcs: Vec<u64>,
    /// How many DLC are installed, whatever lane recorded them.
    pub dlc_count: usize,
    /// Unix seconds.
    pub last_played: Option<f64>,
    /// The installed and the newest version, when the cached builds list has a newer
    /// build.
    pub update: Option<(String, String)>,
    /// The installed version, empty if not recorded, when no cached builds list says
    /// whether there is a newer build.
    pub unchecked: Option<String>,
    pub running: bool,
}

/// What was read about the products asked for.
#[derive(Debug, Clone, Default)]
pub(crate) struct Machine {
    /// The games set up here, from [`Local::installed`].
    pub built: HashMap<u64, Built>,
    /// Products with a depot download cache.
    pub depot_cache: HashSet<u64>,
    /// Bytes of downloaded files, per product.
    pub downloaded_bytes: HashMap<u64, u64>,
    /// Downloaded files that are still there, whole.
    pub downloaded: HashSet<FileKey>,
    /// The systems a product's cached catalog entry has installers for.
    pub platforms: HashMap<u64, Vec<Os>>,
}

/// The games set up here, by product id.
pub(crate) type Installed = HashMap<u64, Built>;

/// The install records could not be read. It holds no cause: that one names paths.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("The install records of this machine could not be read.")]
pub(crate) struct Unreadable;

pub(crate) trait Local: Send + Sync {
    /// The games set up here. Walks their folders for the sizes: call it off the
    /// runtime's workers.
    fn installed(&self) -> Result<Installed, Unreadable>;

    /// What the download records and caches say about `products`; [`Machine::built`]
    /// is left empty. Reads the disk: call it off the runtime's workers.
    fn read(&self, products: &[u64]) -> Machine;
}

/// This machine's state, as the CLI reads it.
pub(crate) struct ThisMachine {
    pub download_dir: PathBuf,
}

impl Local for ThisMachine {
    fn installed(&self) -> Result<Installed, Unreadable> {
        let apps = gogo::macapp::apps::list(&gogo::state::logs_root()).map_err(|_| Unreadable)?;
        Ok(apps
            .iter()
            .filter_map(|app| Some((app.gogid.parse().ok()?, built(app))))
            .collect())
    }

    fn read(&self, products: &[u64]) -> Machine {
        let mut machine = Machine::default();
        match State::load() {
            Ok(state) => {
                for r in state.installs {
                    let there = std::fs::metadata(self.download_dir.join(&r.path))
                        .is_ok_and(|m| m.is_file() && m.len() == r.size);
                    if there {
                        *machine.downloaded_bytes.entry(r.product_id).or_default() += r.size;
                        machine
                            .downloaded
                            .insert((r.product_id, r.dlc_id, r.file_id));
                    }
                }
            }
            Err(_) => tracing::warn!("the download records could not be read"),
        }
        let depot_base = gogo::gog::depot::default_cache_dir();
        for &id in products {
            if let Some((root, ..)) = gogo::gog::depot::cache_roots(depot_base.as_deref(), id, None)
                && gogo::state::local::read_cache(&root).is_some()
            {
                machine.depot_cache.insert(id);
            }
            let platforms = gogo::state::cache::load_typed_product(id)
                .map(|p| platforms(&p))
                .unwrap_or_default();
            machine.platforms.insert(id, platforms);
        }
        machine
    }
}

/// The systems `product` has installers for.
pub(crate) fn platforms(product: &gogo::gog::catalog::Product) -> Vec<Os> {
    let installers = product.downloads.iter().flat_map(|d| &d.installers);
    let mut out: Vec<Os> = Vec::new();
    for os in installers.filter_map(|e| e.os) {
        if !out.contains(&os) {
            out.push(os);
        }
    }
    out
}

fn built(app: &App) -> Built {
    let content = app.content.as_ref();
    use gogo::gog::build_hint::State;
    let hint = app.build.as_ref().filter(|b| b.state == State::Newer);
    let unchecked = match &app.build {
        Some(b) if b.state != State::Unknown => None,
        Some(b) => Some(b.version.clone()),
        None => Some(content.and_then(|c| c.version.clone()).unwrap_or_default()),
    };
    Built {
        unchecked,
        title: app.title.clone(),
        linux: app.linux,
        bytes: app.bytes,
        runtime: app.runtime.clone().filter(|r| !is_path(r)),
        custom_runtime: app.runtime.as_deref().is_some_and(is_path),
        renderer: app.renderer.clone().filter(|r| !is_path(r)),
        installed_build: content.and_then(|c| Some((c.version.clone()?, c.build_id.clone()?))),
        dlcs: content
            .map(|c| c.dlc.iter().map(|d| d.id).collect())
            .unwrap_or_default(),
        dlc_count: app.dlcs.len(),
        last_played: app.last_launch.as_deref().and_then(local_seconds),
        update: hint.map(|b| {
            let newest = b.newest.as_ref().map(|n| n.version.clone());
            (b.version.clone(), newest.unwrap_or_default())
        }),
        running: app.linux && running(&app.root),
    }
}

/// Whether a value that names a runtime, renderer or tool holds a local path
/// (`path:<dir>`, an absolute or a home-relative one), which a skin never gets.
pub(super) fn is_path(value: &str) -> bool {
    value.starts_with("path:") || value.starts_with('/') || value.starts_with('~')
}

fn running(root: &Path) -> bool {
    gogo::linuxapp::game::live_launcher(root).is_some()
}

/// `YYYY-MM-DD HH:MM` in the local zone, as the launch logs are named.
fn local_seconds(text: &str) -> Option<f64> {
    let civil = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", text).ok()?;
    let zoned = civil.to_zoned_datetime(jiff::tz::TimeZone::system()).ok()?;
    Some(zoned.timestamp().as_second() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real reader over a scratch home: a game dir with nothing but a file.
    #[test]
    fn installed_games_are_read_from_the_data_dir_and_nothing_is_written() {
        let scratch = crate::core::tests::scratch();
        let home = gogo::state::set_test_home(scratch.path().to_path_buf());
        let game = home.join("games/1207");
        std::fs::create_dir_all(&game).expect("a game dir");
        std::fs::write(game.join("file"), [0u8; 7]).expect("a file");
        let this = ThisMachine {
            download_dir: home.join("downloads"),
        };

        let installed = this.installed().expect("readable");

        let built = &installed[&1207];
        assert_eq!((built.linux, built.bytes), (false, 7));
        assert!(built.update.is_none() && !built.custom_runtime);
        assert_eq!(built.unchecked.as_deref(), Some(""));
        let left: Vec<_> = std::fs::read_dir(&home)
            .expect("the home")
            .map(|e| e.expect("an entry").file_name())
            .collect();
        assert_eq!(left, ["games"]);
    }

    #[test]
    fn a_runtime_given_by_its_folder_is_not_shown() {
        assert!(is_path("path:/somewhere/proton"));
        assert!(is_path("/somewhere") && is_path("~/somewhere"));
        assert!(!is_path("ge-proton/10-1"));
        assert!(local_seconds("2001-02-03 04:05").is_some());
        assert!(local_seconds("yesterday").is_none());
    }
}
