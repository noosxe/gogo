//! What is on this machine, read and never written (design 25 §2).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gogo::gog::catalog::Os;
use gogo::gog::content::{Content, Lane};
use gogo::macapp::apps::App;
use gogo::macapp::doctor::{Finding, Level};
use gogo::macapp::store;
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
    /// `download_stopped` or `half_laid`, for an update of a Linux build that
    /// stopped.
    pub stopped_update: Option<&'static str>,
    /// The DLC change of a Linux build that stopped.
    pub stopped_dlc: Option<StoppedDlc>,
    /// Built from GOG's offline installer, which no update patches.
    pub installer: bool,
    /// The installed and the newest build's ids, for the update of a depot build.
    pub update_ids: Option<(String, String)>,
    /// What a check of this session found about `update`.
    pub found: Option<Found>,
}

/// A DLC change that stopped, as `game(id)` says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoppedDlc {
    /// `add_stopped` or `remove_stopped`.
    pub state: &'static str,
    pub abandonable: bool,
}

/// What `updates.check` found of a newer build.
#[derive(Debug, Clone)]
pub(crate) struct Found {
    /// The build id it was checked from.
    pub from: String,
    /// The newer build's id.
    pub to: String,
    /// Bytes to download, at most.
    pub size: u64,
    pub removes_dlc: bool,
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

/// A catalog entry for this system, and what of it is here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shelved {
    pub id: String,
    /// The downloaded versions, without the runtimes derived from them.
    pub cached: Vec<String>,
    /// The version the catalog pins, as `cached` writes it. `None`: the newest is only
    /// known upstream.
    pub pinned: Option<String>,
    /// The games that name it, in their records, snapshots or overrides.
    pub used_by: Vec<u64>,
}

impl Built {
    /// Whether this machine can look into it: a Mac app only on a Mac.
    pub fn checkable(&self) -> bool {
        self.linux || cfg!(target_os = "macos")
    }
}

/// What the doctor found for one game: the counts by how bad, and each check.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Checks {
    pub ok: u64,
    pub warn: u64,
    pub fail: u64,
    pub rows: Vec<Check>,
    /// Unix seconds, once the run has ended.
    pub checked_at: f64,
}

/// One check, with nothing in it a skin may not see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Check {
    pub name: &'static str,
    pub result: &'static str,
    pub message: String,
    /// Empty if there is nothing to do.
    pub hint: String,
}

impl Checks {
    /// A note is not a check result: it is neither counted nor listed.
    fn of<'a>(findings: impl IntoIterator<Item = &'a Finding>) -> Checks {
        let mut checks = Checks::default();
        let home = super::errors::home();
        // A check's lines can be copied (design 26 §4.1).
        let shown = |text: &str| {
            super::text::core_line(
                &super::errors::clean(text),
                home.as_deref(),
                "Something about a folder outside your home: gogo's doctor in a terminal says it",
            )
        };
        for finding in findings {
            let (count, result) = match finding.level {
                Level::Ok => (&mut checks.ok, "ok"),
                Level::Warn => (&mut checks.warn, "warn"),
                Level::Fail => (&mut checks.fail, "fail"),
                Level::Info => continue,
            };
            *count += 1;
            checks.rows.push(Check {
                name: finding.check,
                result,
                message: shown(&finding.message),
                hint: finding.hint.as_deref().map(shown).unwrap_or_default(),
            });
        }
        checks
    }
}

/// The games set up here, by product id.
pub(crate) type Installed = HashMap<u64, Built>;

/// The install records could not be read. It holds no cause: that one names paths.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("The install records of this machine could not be read.")]
pub(crate) struct Unreadable;

/// The download records could not be read. It holds no cause: that one names paths.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("The download records of this machine could not be read.")]
pub(crate) struct UnreadRecords;

/// A game's files or settings could not be read. It holds no cause: that one names paths.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("This game's files or settings could not be read.")]
pub(crate) struct Unread;

/// How a built game runs, with nothing in it a skin may not see. A Mac app has only its
/// renderer, runtime and arguments: nothing can be chosen for it here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Runner {
    /// `linux` or `mac`.
    pub platform: &'static str,
    pub renderer: String,
    pub renderer_options: Vec<String>,
    pub runtime_id: String,
    pub runtime_version: String,
    pub runtime_options: Vec<String>,
    pub wayland: bool,
    pub hdr: bool,
    pub monitor: Option<String>,
    /// The game's own Galaxy setting; `None` leaves it to the default.
    pub galaxy_own: Option<bool>,
    /// What the next launch does.
    pub galaxy_on: bool,
    /// Comet is here without a download.
    pub comet: bool,
    pub wrapper: Vec<String>,
    /// The game's `extra_args`; all the arguments of a Mac app.
    pub args: Vec<String>,
}

/// One variable of a game's next launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnvVar {
    pub name: String,
    /// `None` for a secret: its value is not read.
    pub value: Option<String>,
    pub source: &'static str,
    /// The sources it wins over.
    pub beats: Vec<&'static str>,
    /// gogo sets it itself.
    pub locked: bool,
    /// The per-game override sets it, so it can be unset.
    pub own: bool,
    /// The name is not a valid variable name (shown spelt out): no Edit, no Reveal.
    pub stray: bool,
    /// For a `stray` row the user's own layer sets, its stored name as `stored_key`
    /// writes it, so it can be removed; empty otherwise.
    pub stored: String,
}

/// A game's compat values and where each comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Compat {
    /// Key, value and the layer it comes from.
    pub items: Vec<(String, String, &'static str)>,
    /// The protonfix module the game would get, when the build is here to say.
    pub protonfix: Option<String>,
}

/// A game's autosnapshot setting and its snapshots, newest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Snapshots {
    pub auto: bool,
    pub items: Vec<Snapshot>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Snapshot {
    pub n: u64,
    /// Unix seconds.
    pub date: f64,
    pub kind: &'static str,
    pub label: String,
    /// The version, else the build id; empty if neither was recorded.
    pub build: String,
    pub dlc_count: u64,
    /// As last measured; nothing is measured here.
    pub exclusive: Option<u64>,
    pub estimate: bool,
}

/// An executable of a game's play tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Exe {
    pub n: u64,
    pub name: String,
    pub category: String,
    pub primary: bool,
    /// What gogo's launcher runs.
    pub launched: bool,
    /// 32 or 64; 0 for a file that isn't a program or isn't there.
    pub bits: u64,
}

/// What this machine alone knows of a game's cloud saves.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Saves {
    /// The cached cloud configuration has them off.
    pub disabled: bool,
    /// Unix seconds, from the sync record.
    pub last_sync: Option<f64>,
}

pub(crate) trait Local: Send + Sync {
    /// The games set up here. Walks their folders for the sizes: call it off the
    /// runtime's workers.
    fn installed(&self) -> Result<Installed, Unreadable>;

    /// What the download records and caches say about `products`; [`Machine::built`]
    /// is left empty. Reads the disk: call it off the runtime's workers.
    fn read(&self, products: &[u64]) -> Result<Machine, UnreadRecords>;

    /// `linux-app doctor` on the built game `id`, or `mac-app doctor` when it isn't
    /// `linux`; `None` if it could not run. It starts processes and walks the game's
    /// folders: only for a check the user asked for, off the runtime's workers.
    fn doctor(&self, _id: u64, _linux: bool, _signed_in: bool) -> Option<Checks> {
        None
    }

    /// `linux-app compat`, `galaxy`, `display`, `wrapper` and `args` of the built game
    /// `id`, or what a Mac app runs with when it isn't `linux`; `None` when it isn't
    /// known. It reads the game's folders and may walk them: call it off the runtime's
    /// workers.
    fn runner(&self, _id: u64, _linux: bool) -> Result<Option<Runner>, Unread> {
        Ok(None)
    }

    /// `linux-app env list` of `id`, built or not, or what the launcher of the Mac app
    /// `id` sets when it isn't `linux`. No secret value is read.
    fn env(&self, _id: u64, _linux: bool) -> Result<Option<Vec<EnvVar>>, Unread> {
        Ok(None)
    }

    /// `linux-app compat` of `id`, built or not, or the settings of the Mac app `id` when
    /// it isn't `linux`.
    fn compat(&self, _id: u64, _linux: bool) -> Result<Option<Compat>, Unread> {
        Ok(None)
    }

    /// `snapshot list` of the built Linux game `id`, without settling anything: an
    /// interrupted rollback is left as it is.
    fn snapshots(&self, _id: u64) -> Result<Option<Snapshots>, Unread> {
        Ok(None)
    }

    /// `linux-app exes` of the built Linux game `id`: its play tasks.
    fn exes(&self, _id: u64) -> Result<Option<Vec<Exe>>, Unread> {
        Ok(None)
    }

    /// The sync record and the cached cloud configuration of the built game `id`.
    /// Nothing is asked of the cloud.
    fn saves(&self, _id: u64, _linux: bool) -> Result<Option<Saves>, Unread> {
        Ok(None)
    }

    /// The renderers, else the runtimes, as `renderers list` and `runtimes list`
    /// choose them, from local files only. Call it off the runtime's workers.
    fn shelf(&self, _renderers: bool) -> Vec<Shelved> {
        Vec::new()
    }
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

    fn read(&self, products: &[u64]) -> Result<Machine, UnreadRecords> {
        let mut machine = Machine::default();
        let state = State::load().map_err(|_| UnreadRecords)?;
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
        Ok(machine)
    }

    fn doctor(&self, id: u64, linux: bool, signed_in: bool) -> Option<Checks> {
        if !linux {
            use gogo::macapp::doctor::{Host, Limits, check};
            let report = check(&id.to_string(), &Host::detect(), Limits::default()).ok()?;
            return Some(Checks::of(&report.findings));
        }
        use gogo::linuxapp::doctor::{Host, doctor};
        let mut host = Host::detect();
        // The app knows already: the token store is not asked again.
        host.signed_in = Some(Box::new(move || signed_in));
        let report = doctor(&id.to_string(), &host).ok()?;
        Some(Checks::of(&report.findings))
    }

    fn runner(&self, id: u64, linux: bool) -> Result<Option<Runner>, Unread> {
        if !linux {
            return super::reads::mac_runner(id);
        }
        super::reads::runner(id)
    }

    fn env(&self, id: u64, linux: bool) -> Result<Option<Vec<EnvVar>>, Unread> {
        if !linux {
            return super::reads::mac_env(id);
        }
        super::reads::env(id).map(Some)
    }

    fn compat(&self, id: u64, linux: bool) -> Result<Option<Compat>, Unread> {
        if !linux {
            return super::reads::mac_compat(id);
        }
        super::reads::compat(id)
    }

    fn snapshots(&self, id: u64) -> Result<Option<Snapshots>, Unread> {
        super::reads::snapshots(id).map(Some)
    }

    fn exes(&self, id: u64) -> Result<Option<Vec<Exe>>, Unread> {
        super::reads::exes(id).map(Some)
    }

    fn saves(&self, id: u64, linux: bool) -> Result<Option<Saves>, Unread> {
        if !linux {
            return super::reads::mac_saves(id);
        }
        super::reads::saves(id)
    }

    fn shelf(&self, renderers: bool) -> Vec<Shelved> {
        use gogo::macapp::catalog::{self, Kind, Status};
        let mut here = store::load_manifest();
        here.extend(store::load_renderer_manifest());
        let os = catalog::Os::current();
        catalog::entries()
            .iter()
            .filter(|e| e.runs_on_os(os) && !matches!(e.kind, Kind::Tool { .. }))
            .filter(|e| matches!(e.kind, Kind::Renderer { .. }) == renderers)
            .filter_map(|e| {
                let cached: Vec<String> = here
                    .iter()
                    .filter(|m| m.id == e.id && !store::is_derived(&m.version))
                    .map(|m| shown_version(&m.version).to_string())
                    .collect();
                // A retired entry only matters while copies of it remain.
                if cached.is_empty() && matches!(e.status, Status::Gone { .. }) {
                    return None;
                }
                let used_by = store::users_of(e.id);
                Some(Shelved {
                    id: e.id.to_string(),
                    cached,
                    pinned: e
                        .discovery
                        .as_ref()
                        .and_then(|d| d.pinned_version())
                        .map(|v| shown_version(v).to_string()),
                    used_by: used_by.iter().filter_map(|g| g.parse().ok()).collect(),
                })
            })
            .collect()
    }
}

/// A release tag's leading `v` dropped, as the CLI's listings show it.
fn shown_version(v: &str) -> &str {
    v.strip_prefix('v')
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(v)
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
    let mut update = hint.map(|b| {
        let newest = b.newest.as_ref();
        // A build with no version name goes by its id.
        let label = newest.map(|n| match (&n.id, n.version.trim()) {
            (Some(id), "") => id.clone(),
            _ => n.version.clone(),
        });
        (b.version.clone(), label.unwrap_or_default())
    });
    let mut update_ids = hint.and_then(|b| Some((b.id.clone()?, b.newest.as_ref()?.id.clone()?)));
    // A stopped download is what Update continues, so it is what the update is.
    let pending = content.and_then(|c| c.build_id.as_deref()).and_then(|id| {
        let cache = gogo::state::cache::cache_dir();
        gogo::linuxapp::update::stopped_download(&app.root, Some(&cache), &app.gogid, id)
            .map(|to| (id.to_string(), to))
    });
    if let (Some(update), Some((from, to))) = (&mut update, pending) {
        update.1 = to.label();
        update_ids = Some((from, to.build_id));
    }
    Built {
        update,
        update_ids,
        installer: content.is_some_and(|c| c.lane == Lane::Installer),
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
        running: running(app.linux, &app.root),
        stopped_update: app
            .linux
            .then(|| stopped_update(&app.root, &app.gogid, content))
            .flatten(),
        stopped_dlc: app
            .linux
            .then(|| stopped_dlc(&app.root, &app.gogid))
            .flatten(),
        found: None,
    }
}

/// The DLC change of the game in `root` that stopped. An update's is not one. Core
/// may walk the depot cache for it, so it is asked only where a record of a change is.
fn stopped_dlc(root: &Path, gogid: &str) -> Option<StoppedDlc> {
    use gogo::linuxapp::{dlc, dlc_change};
    if !dlc::journal_exists(root) && !root.join(dlc::DOWNLOAD).exists() {
        return None;
    }
    let cache = gogo::gog::depot::default_cache_dir();
    let read = dlc::load_game(gogid, cache.as_deref())
        .map_err(|e| super::errors::logged(&e))
        .and_then(|game| {
            dlc_change::pending(&game).map_err(|e| super::errors::clean(&e.to_string()))
        });
    let pending = match read {
        Ok(pending) => pending?,
        Err(e) => {
            tracing::warn!(
                "a stopped DLC change could not be read: {}",
                super::errors::log_line(&e.to_string())
            );
            return None;
        }
    };
    Some(StoppedDlc {
        state: match pending.change {
            dlc_change::Change::Add => "add_stopped",
            dlc_change::Change::Remove => "remove_stopped",
        },
        abandonable: pending.abandonable(),
    })
}

/// An update of the game in `root` that stopped: while it laid its files, else
/// while it downloaded for the build still installed, if it can be continued.
fn stopped_update(root: &Path, gogid: &str, content: Option<&Content>) -> Option<&'static str> {
    if gogo::gog::lay::read_journal(root)
        .ok()
        .flatten()
        .is_some_and(|j| j.is_update())
    {
        return Some("half_laid");
    }
    let installed = content?.build_id.as_deref()?;
    let cache = gogo::state::cache::cache_dir();
    gogo::linuxapp::update::stopped_download(root, Some(&cache), gogid, installed)
        .map(|_| "download_stopped")
}

/// Whether a value that names a runtime, renderer or tool holds a local path
/// (`path:<dir>`, an absolute or a home-relative one), which a skin never gets.
pub(super) fn is_path(value: &str) -> bool {
    value.starts_with("path:") || value.starts_with('/') || value.starts_with('~')
}

/// By the record of the game's launcher. On a Mac each record costs a `ps`, so this is
/// only as fresh as the last read: nothing polls it.
fn running(linux: bool, root: &Path) -> bool {
    if linux {
        gogo::linuxapp::game::live_launcher(root).is_some()
    } else {
        cfg!(target_os = "macos") && gogo::macapp::doctor::live_launcher(root).is_some()
    }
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

    #[cfg(target_os = "linux")]
    #[test]
    fn the_shelves_hold_what_is_cached_and_who_names_it() {
        let scratch = crate::core::tests::scratch();
        let home = gogo::state::set_test_home(scratch.path().to_path_buf());
        let write = |path: &str, text: &str| {
            let path = home.join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("a folder");
            std::fs::write(path, text).expect("a file");
        };
        let entry = |version: &str| {
            format!(
                r#"{{"id":"ge-proton","version":"{version}","sha256":"","fetched_at":"",
                    "upstream_url":"","entry_rel":"proton","bytes":1}}"#
            )
        };
        write(
            "runtimes/manifest.json",
            &format!("[{},{}]", entry("v10.1"), entry("10.1+made-up-1")),
        );
        write(
            "games/10/state.toml",
            "gogid = \"10\"\nruntime = \"ge-proton/10.1\"\nrenderer = \"cnc-ddraw\"\n",
        );
        let this = ThisMachine {
            download_dir: home.join("downloads"),
        };
        let pin = |id: &str| {
            let entry = gogo::macapp::catalog::find(id).expect("in the catalog");
            let pinned = entry.discovery.as_ref().and_then(|d| d.pinned_version());
            Some(shown_version(pinned.expect("pinned")).to_string())
        };

        let runtimes = this.shelf(false);
        let renderers = this.shelf(true);

        assert_eq!(
            runtimes,
            [Shelved {
                id: "ge-proton".to_string(),
                cached: vec!["10.1".to_string()],
                pinned: pin("ge-proton"),
                used_by: vec![10],
            }]
        );
        assert_eq!(
            renderers,
            [Shelved {
                id: "cnc-ddraw".to_string(),
                cached: Vec::new(),
                pinned: pin("cnc-ddraw"),
                used_by: vec![10],
            }]
        );
    }

    #[test]
    fn notes_are_not_counted_as_checks() {
        let found = |level| Finding {
            check: "made-up",
            level,
            message: String::new(),
            hint: None,
            detail: Vec::new(),
        };
        let findings = [Level::Ok, Level::Info, Level::Warn, Level::Fail, Level::Ok].map(found);
        let checks = Checks::of(&findings);
        assert_eq!((checks.ok, checks.warn, checks.fail), (2, 1, 1));
        assert_eq!(checks.rows.len(), 4);
    }

    #[test]
    fn is_path_and_local_seconds_read_their_inputs() {
        assert!(is_path("path:/somewhere/proton"));
        assert!(is_path("/somewhere") && is_path("~/somewhere"));
        assert!(!is_path("ge-proton/10-1"));
        assert!(local_seconds("2001-02-03 04:05").is_some());
        assert!(local_seconds("yesterday").is_none());
    }
}

#[cfg(test)]
mod check_line_tests {
    use super::*;

    #[test]
    fn a_checks_lines_hold_no_part_of_a_folder_outside_home() {
        let finding = |message: &str, hint: &str| Finding {
            check: "runtime",
            level: Level::Fail,
            message: message.into(),
            hint: Some(hint.into()),
            detail: Vec::new(),
        };
        let found = [
            finding("/mnt/made up/My Games/Proton is gone", "mount /games"),
            finding("the runtime is not installed", "install it"),
        ];
        let rows = Checks::of(&found).rows;
        for text in [&rows[0].message, &rows[0].hint] {
            assert!(text.contains("folder outside your home"), "{text}");
            assert!(
                !text.contains("Games") && !text.contains("/games"),
                "{text}"
            );
        }
        assert_eq!(rows[1].message, "the runtime is not installed");
        assert_eq!(rows[1].hint, "install it");
    }
}
