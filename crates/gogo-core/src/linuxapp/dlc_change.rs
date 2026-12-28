//! DLC changes of a built game as a front end drives them (design 19, "As built
//! (#806)"): plan an add or a removal on either lane, run it, read what a stopped
//! change left, finish it or give it up.
//!
//! The work itself is [`super::dlc`], [`super::dlc_remove`], [`super::dlc_installer`]
//! and [`super::dlc_uninstall`]; this module gathers what they need (as the CLI's
//! `dlc` commands do) and gives answers a front end can word itself: plans are data
//! and refusals are [`Refusal`], never a sentence naming a command. What GOG is
//! asked is behind [`Source`].
//!
//! A front end plans, shows the plan, plans again when it is confirmed and compares
//! the digests, then runs. The run functions block while files are laid or Windows
//! programs run: call them off an async runtime's workers.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gog_warp::content_system::types::Manifest;
use serde::Deserialize;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::app::AppContext;
use crate::auth::TokenProvider;
use crate::config::{Config, UmuMode};
use crate::engine::FreeSpace;
use crate::engine::events::ProgressEvent;
use crate::engine::job::JobScope;
use crate::engine::select::Filters;
use crate::engine::task::{FileTask, Status};
use crate::gog::cache_upgrade::{self, Upgrade};
use crate::gog::catalog::{Os, Product};
use crate::gog::content::{DlcRef, Lane};
use crate::gog::depot::{self, BuildMatch, DepotError, DepotEvent, FetchSpec, InstalledBuild};
use crate::gog::dlc::{self as select, DlcInfo, DlcSelectError};
use crate::gog::dlc_filter::{self, DepotList};
use crate::gog::endpoints::Endpoints;
use crate::gog::error::{ApiError, AuthError};
use crate::gog::lay::{self, Direction, Journal};
use crate::gog::materialize::{self, Reflink};
use crate::gog::{build_manifest, language};
use crate::macapp::compat::{self, Os as HostOs};
use crate::macapp::error::MacAppError;
use crate::macapp::{catalog, relocate, store};

use super::dlc::{self, AddError, AddOptions, AddOutcome, Game, NewerBuild};
use super::dlc_installer::{self as di, InstallerDlc, VersionCheck};
use super::dlc_remove::{self as rm, RemoveOutcome};
use super::dlc_uninstall as du;
use super::proton::ProtonRef;
use super::snapshots::{self, AutoOptions};
use super::umu;
use super::{game, rollback, setup, update};

// — GOG —

/// What planning and running a DLC change ask of GOG.
#[allow(async_fn_in_trait)]
pub trait Source {
    /// The game's catalog entry (its DLC) and every product id the account owns.
    async fn catalog(&self, product: u64) -> Result<(Product, Vec<u64>), PlanError>;

    /// The build list and the installed build's manifest.
    async fn installed_build(
        &self,
        product: u64,
        build: Option<&str>,
    ) -> Result<InstalledBuild, DepotError>;

    /// What an older cache record of the installed build would become.
    async fn cache_upgrade(
        &self,
        root: &Path,
        manifest: &Manifest,
        build: &str,
        language: &str,
    ) -> Option<Result<Upgrade, String>>;

    /// The depot lists of `products` in `language`.
    async fn depot_lists(
        &self,
        manifest: &Manifest,
        products: &[String],
        language: &str,
    ) -> Result<Vec<DepotList>, DepotError>;

    /// The first of `ids` GOG refuses as not owned.
    async fn first_unowned(
        &self,
        ids: &[u64],
        generation: u32,
        manifest: &Manifest,
    ) -> Result<Option<u64>, DepotError>;

    /// [`depot::fetch_into`].
    async fn fetch(
        &self,
        spec: &FetchSpec<'_>,
        events: &UnboundedSender<DepotEvent>,
        cancel: &CancellationToken,
        free_space: &(dyn FreeSpace + Send + Sync),
    ) -> Result<(u64, u64), DepotError>;
}

/// [`Source`] over a signed-in session.
pub struct Gog<'a> {
    pub session: &'a dyn TokenProvider,
    pub http: reqwest::Client,
    pub endpoints: Endpoints,
}

impl<'a> Gog<'a> {
    pub fn new(session: &'a dyn TokenProvider, http: reqwest::Client) -> Self {
        Self {
            session,
            http,
            endpoints: Endpoints::default(),
        }
    }

    fn core(&self) -> Result<&gog_warp::Core, DepotError> {
        self.session
            .gog_warp_core()
            .ok_or_else(|| DepotError::Library("no signed-in session".into()))
    }
}

impl Source for Gog<'_> {
    async fn catalog(&self, product: u64) -> Result<(Product, Vec<u64>), PlanError> {
        let token = self.session.bearer().await?;
        let detail = self.endpoints.detail(&self.http, &token, product).await?;
        let owned = self.endpoints.owned_ids(&self.http, &token).await?;
        Ok((detail, owned))
    }

    async fn installed_build(
        &self,
        product: u64,
        build: Option<&str>,
    ) -> Result<InstalledBuild, DepotError> {
        depot::installed_build(self.core()?, product, build).await
    }

    async fn cache_upgrade(
        &self,
        root: &Path,
        manifest: &Manifest,
        build: &str,
        language: &str,
    ) -> Option<Result<Upgrade, String>> {
        let core = self.core().ok()?;
        cache_upgrade::check(core.reqwest_client(), root, manifest, build, language).await
    }

    async fn depot_lists(
        &self,
        manifest: &Manifest,
        products: &[String],
        language: &str,
    ) -> Result<Vec<DepotList>, DepotError> {
        let languages = [language.to_string()];
        dlc_filter::fetch_depots(
            self.core()?.reqwest_client(),
            manifest,
            Some((products, &languages)),
        )
        .await
    }

    async fn first_unowned(
        &self,
        ids: &[u64],
        generation: u32,
        manifest: &Manifest,
    ) -> Result<Option<u64>, DepotError> {
        depot::first_unowned(self.core()?, ids, generation, manifest).await
    }

    async fn fetch(
        &self,
        spec: &FetchSpec<'_>,
        events: &UnboundedSender<DepotEvent>,
        cancel: &CancellationToken,
        free_space: &(dyn FreeSpace + Send + Sync),
    ) -> Result<(u64, u64), DepotError> {
        depot::fetch_into(self.core()?, spec, events, cancel, free_space).await
    }
}

// — a stopped change —

/// Which way a DLC change goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Change {
    Add,
    Remove,
}

/// Where a stopped change stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Depot lane, in its download: no journal, no game file changed.
    Downloading,
    /// Depot lane, laying files: a journal, which finishing settles (forward, or
    /// back when what it lays is gone).
    Laying,
    /// Offline-installer lane, while its installers or uninstallers ran.
    Installers,
}

/// Why a stopped depot download can't be given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Keep {
    /// It stopped while game files were changing.
    FilesChanging,
    /// The depot cache holds partial files (`!Temp`) that aren't known to be
    /// this download's alone, or can't be removed without following a link.
    CacheScratch,
    /// Another download is writing into the depot cache now (only from
    /// [`abandon`]).
    CacheBusy,
    /// The download already put files into the depot cache that its record
    /// doesn't name.
    CacheChanged,
    /// It fetched into a place that is neither the game's staging dir nor its
    /// depot cache.
    UnknownSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDlc {
    pub id: u64,
    /// `None`: the record names ids only, and the game doesn't list this one.
    pub title: Option<String>,
}

/// A DLC change of a game that stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub change: Change,
    pub lane: Lane,
    pub stage: Stage,
    pub dlcs: Vec<PendingDlc>,
    /// The game already records the change; only its leftover record is there.
    pub complete: bool,
    /// Why [`abandon`] refuses it; `None`: it can be given up.
    pub keep: Option<Keep>,
}

impl Pending {
    pub fn abandonable(&self) -> bool {
        self.keep.is_none()
    }

    pub fn ids(&self) -> Vec<u64> {
        self.dlcs.iter().map(|d| d.id).collect()
    }
}

/// `dlc-download.json`, an add's or a removal's.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Download {
    source: PathBuf,
    adding: Option<Vec<u64>>,
    removing: Option<Vec<u64>>,
    before: Option<depot::Snapshot>,
    #[serde(default)]
    fetched: bool,
    tree: Option<String>,
    #[serde(default)]
    scratch_before: bool,
}

fn read_download(root: &Path) -> std::io::Result<Option<Download>> {
    let text = match std::fs::read_to_string(root.join(dlc::DOWNLOAD)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} can't be read", dlc::DOWNLOAD),
        )
    };
    let d: Download = serde_json::from_str(&text).map_err(|_| invalid())?;
    if d.adding.is_some() == d.removing.is_some() {
        return Err(invalid());
    }
    Ok(Some(d))
}

impl Download {
    fn change(&self) -> (Change, &[u64]) {
        match (&self.adding, &self.removing) {
            (Some(ids), _) => (Change::Add, ids),
            (None, ids) => (Change::Remove, ids.as_deref().unwrap_or_default()),
        }
    }

    /// Whether the game records the change already.
    fn complete(&self, game: &Game) -> bool {
        let installed = game.installed();
        let (change, ids) = self.change();
        ids.iter()
            .all(|id| installed.contains(id) == (change == Change::Add))
    }
}

/// Whether a downloader's `!Temp` is anywhere in cache root `root` but `own`.
/// Level by level, so the usual one is found at once; links aren't followed, and
/// a dir that can't be read counts as holding one.
fn other_scratch(root: &Path, own: Option<&Path>) -> bool {
    let mut dirs = std::collections::VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = dirs.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return true;
        };
        for entry in entries {
            let Ok((entry, kind)) = entry.and_then(|e| e.file_type().map(|t| (e, t))) else {
                return true;
            };
            let path = entry.path();
            if own == Some(path.as_path()) {
                continue;
            }
            if entry.file_name() == depot::WARP_TEMP {
                return true;
            }
            if kind.is_dir() {
                dirs.push_back(path);
            }
        }
    }
    false
}

/// `!Temp` of the install dir `tree` as a path relative to the cache root, when
/// `tree` is made of plain names only.
fn scratch_of(tree: &str) -> Option<PathBuf> {
    let plain = !tree.contains('\\')
        && Path::new(tree)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    (plain && !tree.is_empty()).then(|| Path::new(tree).join(depot::WARP_TEMP))
}

/// Whether `rel` under `root` is there as directories all the way, none a link.
/// The root itself may be a link (a cache dir moved elsewhere).
fn real_dirs(root: &Path, rel: &Path) -> bool {
    let mut at = root.to_path_buf();
    rel.components().all(|c| {
        at.push(c);
        at.symlink_metadata().is_ok_and(|m| m.is_dir())
    })
}

/// What giving up the download `d` of `game` takes besides its record and
/// staging dir: the downloader's `!Temp` in the depot cache, when it left one.
/// `Err`: why it can't be given up. That is only when what it fetched is in the
/// game's own staging dir, or the depot cache is as it was before the download
/// but for that `!Temp` (design 19 §8.1).
fn verdict(game: &Game, d: &Download) -> Result<Option<PathBuf>, Keep> {
    if d.complete(game) || d.source == game.dirs.root.join(lay::STAGING) {
        return Ok(None);
    }
    if game.cache_root.as_ref() != Some(&d.source) {
        return Err(Keep::UnknownSource);
    }
    // A cache that is gone claims nothing.
    if matches!(d.source.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(None);
    }
    let Some(before) = d.before.as_ref().filter(|_| !d.fetched) else {
        return Err(Keep::CacheChanged);
    };
    // A switch of builds that didn't finish marked the record.
    if matches!(
        depot::check_cache(&d.source, &depot::CacheWant::default()),
        depot::CacheCheck::Interrupted { .. }
    ) {
        return Err(Keep::CacheChanged);
    }
    let rel = d.tree.as_deref().and_then(scratch_of);
    let own = rel.as_ref().map(|r| d.source.join(r));
    if other_scratch(&d.source, own.as_deref()) {
        return Err(Keep::CacheScratch);
    }
    let scratch = match (rel, own) {
        (Some(rel), Some(own)) if own.symlink_metadata().is_ok() => {
            if d.scratch_before || !real_dirs(&d.source, &rel) {
                return Err(Keep::CacheScratch);
            }
            Some((rel, own))
        }
        _ => None,
    };
    // The snapshot leaves a `!Temp` out near the root only.
    let inside = |p: &String| {
        scratch
            .as_ref()
            .is_some_and(|(rel, _)| Path::new(p).starts_with(rel))
    };
    let now = depot::Snapshot::take(&d.source);
    if !now.changed_since(before).iter().all(inside) || !now.gone_since(before).iter().all(inside) {
        return Err(Keep::CacheChanged);
    }
    Ok(scratch.map(|(_, own)| own))
}

/// Remove every `*.state` file under `dir`; links aren't followed.
fn drop_states(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            drop_states(&entry.path())?;
        } else if entry.file_name().to_string_lossy().ends_with(".state") {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// Remove the downloader's `!Temp`. Its chunk states go first, for good: a stop
/// part way must not leave a state without the partial file it describes, which
/// gog-warp would resume into a file with holes.
fn drop_scratch(scratch: &Path) -> std::io::Result<()> {
    drop_states(scratch)?;
    materialize::sync_filesystem(scratch)?;
    materialize::remove_tree(scratch)
}

fn of_journal(j: &Journal) -> Pending {
    let installer = j.lane == di::LANE;
    let (change, dlcs) = if j.is_removal() {
        (Change::Remove, &j.removing)
    } else {
        (Change::Add, &j.adding)
    };
    Pending {
        change,
        lane: if installer {
            Lane::Installer
        } else {
            Lane::Depot
        },
        stage: if installer {
            Stage::Installers
        } else {
            Stage::Laying
        },
        dlcs: dlcs
            .iter()
            .map(|d| PendingDlc {
                id: d.id,
                title: Some(d.title.clone()),
            })
            .collect(),
        complete: false,
        keep: (!installer).then_some(Keep::FilesChanging),
    }
}

/// The DLC change of `game` (freshly loaded) that stopped, if any. An update's
/// journal or download is not one. Reads local files only; for a download into
/// the depot cache, that walks the cache.
pub fn pending(game: &Game) -> std::io::Result<Option<Pending>> {
    let root = &game.dirs.root;
    if let Some(j) = lay::read_journal(root)? {
        return Ok((!j.is_update()).then(|| of_journal(&j)));
    }
    let Some(d) = read_download(root)? else {
        return Ok(None);
    };
    let (change, ids) = d.change();
    Ok(Some(Pending {
        change,
        lane: Lane::Depot,
        stage: Stage::Downloading,
        dlcs: ids
            .iter()
            .map(|id| PendingDlc {
                id: *id,
                title: game
                    .content
                    .dlc
                    .iter()
                    .find(|r| r.id == *id)
                    .map(|r| r.title.clone()),
            })
            .collect(),
        complete: d.complete(game),
        keep: verdict(game, &d).err(),
    }))
}

// — giving up —

/// What [`abandon`] gave up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Abandoned {
    pub change: Change,
    pub lane: Lane,
    /// DLC of the change that the game doesn't record now.
    pub unrecorded: Vec<u64>,
    /// DLC of the change that the game records.
    pub recorded: Vec<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum AbandonError {
    #[error("this stopped DLC change can't be given up ({0:?})")]
    Kept(Keep),
    /// The game runs, a move holds it, or its files can't be read.
    #[error(transparent)]
    Game(#[from] MacAppError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Remove the download's staging dir and record. A symlink at either is removed
/// itself, never followed.
fn discard(root: &Path) -> std::io::Result<()> {
    let staging = root.join(lay::STAGING);
    if staging.symlink_metadata().is_ok() {
        materialize::remove_tree(&staging)?;
    }
    // The record last: a stop in between leaves it, to give up again.
    match std::fs::remove_file(root.join(dlc::DOWNLOAD)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Give up the stopped depot download of `game` (its lock held): the downloader's
/// `!Temp` in the cache first, under the cache's lock, then [`discard`].
fn give_up(game: &Game) -> Result<(), AbandonError> {
    let Some(d) = read_download(&game.dirs.root)? else {
        return Ok(());
    };
    // The game's lock doesn't keep `gogo depot` or a build out of the cache: the
    // cache's own does, and everything is judged under it.
    let _clearing = match game.cache_root.as_ref() {
        Some(cache) if *cache == d.source && !d.complete(game) && cache.exists() => {
            Some(depot::hold_root(cache, true)?.ok_or(AbandonError::Kept(Keep::CacheBusy))?)
        }
        _ => None,
    };
    if let Some(scratch) = verdict(game, &d).map_err(AbandonError::Kept)? {
        drop_scratch(&scratch)?;
    }
    discard(&game.dirs.root)?;
    Ok(())
}

fn abandoned(game: &Game, p: &Pending) -> Abandoned {
    let installed = game.installed();
    let (recorded, unrecorded) = p.ids().into_iter().partition(|id| installed.contains(id));
    Abandoned {
        change: p.change,
        lane: p.lane,
        unrecorded,
        recorded,
    }
}

/// Give up the stopped DLC change of `game`: an offline-installer one by
/// [`di::abandon`] or [`du::abandon`], a depot download that changed no game file
/// by dropping its record, its staging dir and the `!Temp` it left in the depot
/// cache. Under the game's lock, refused while it runs. `None` when nothing is
/// pending.
pub fn abandon(game: &mut Game) -> Result<Option<Abandoned>, AbandonError> {
    dlc::settle_rebuild(game, &mut |_| {})?;
    let Some(p) = pending(game)? else {
        return Ok(None);
    };
    if p.stage == Stage::Installers {
        // These lock the game and refuse a running one themselves.
        match p.change {
            Change::Add => drop(di::abandon(game)?),
            Change::Remove => drop(du::abandon(game)?),
        }
        return Ok(Some(abandoned(game, &p)));
    }
    let _lock = relocate::lock_game(&game.gogid)?;
    game::refuse_running(&game.gogid, &game.dirs.root, &game.dirs.prefix)?;
    *game = game.reload()?;
    let Some(p) = pending(game)? else {
        return Ok(None);
    };
    if p.stage == Stage::Laying {
        return Err(AbandonError::Kept(Keep::FilesChanging));
    }
    give_up(game)?;
    Ok(Some(abandoned(game, &p)))
}

// — refusals —

/// Why there is no plan, or why a planned run didn't start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// A stopped DLC change: it is finished or given up first.
    #[error("a DLC change of the game stopped part way")]
    Pending(Box<Pending>),
    #[error("an update of the game stopped part way")]
    UpdatePending,
    #[error("no DLC change of the game is stopped")]
    NothingPending,
    /// A wanted DLC is unknown, not owned, or not in the installed build.
    #[error(transparent)]
    Selection(Box<DlcSelectError>),
    /// Offline-installer lane: GOG has no Windows installer of the DLC.
    #[error("DLC \"{title}\" ({id}) has no Windows offline installer")]
    NoInstaller { id: u64, title: String },
    #[error("the game's installer is in {recorded}, not {asked}")]
    LanguageMismatch { recorded: String, asked: String },
    /// Offline-installer lane: GOG's DLC installers are for another version of
    /// the game than the installed one.
    #[error("the game is version {installed}, and GOG's DLC installers are for {current}")]
    VersionDiffers { installed: String, current: String },
    #[error("GOG no longer serves the installed build {build_id}")]
    BuildGone { build_id: String },
    #[error("the installed build isn't known")]
    BuildUnknown,
    /// An add, or a removal that must download, on a generation 1 build.
    #[error("the installed build is generation 1")]
    Generation1,
    /// A removal with no manifest of the installed build to check files by.
    #[error("there is no manifest of the installed build {build_id}")]
    NoManifest { build_id: String },
    /// Offline-installer lane: the DLC's uninstaller can't be used. `detail` is
    /// for logs (it names commands and paths).
    #[error("the DLC can't be removed by its uninstaller")]
    CannotUninstall { detail: String },
    /// `[linux] umu` was never chosen, so no installer can run.
    #[error("how umu runs isn't chosen")]
    NoUmuChoice,
}

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Depot(#[from] DepotError),
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Game(#[from] MacAppError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// — plans —

/// The DLC an add takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wanted {
    /// Every DLC owned, in the installed build (or with an installer) and not
    /// installed.
    All,
    Ids(Vec<u64>),
}

/// What every plan takes besides the game.
#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    /// `[snapshots]`, to say whether one is taken.
    pub snapshots: AutoOptions,
    /// gogo's cache root ([`depot::default_cache_dir`]); depot lane.
    pub cache_base: Option<PathBuf>,
    /// The language of the base installer, as asked after
    /// [`Planned::NeedsLanguage`]; offline-installer adds only.
    pub language: Option<String>,
}

/// A depot-lane add, ready for [`run_depot_add`].
#[derive(Debug)]
pub struct DepotAdd {
    pub plan: dlc::AddPlan,
    /// A snapshot is taken first.
    pub autosnapshot: bool,
    /// It continues a download that stopped.
    pub resume: bool,
    manifest: Manifest,
    generation: u32,
    infos: Vec<DlcInfo>,
    deps_root: Option<PathBuf>,
}

/// A depot-lane removal, ready for [`run_depot_remove`].
#[derive(Debug)]
pub struct DepotRemove {
    pub plan: rm::RemovePlan,
    pub resume: bool,
    manifest: Manifest,
    deps_root: Option<PathBuf>,
}

/// What running installers may download first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RuntimeNeeds {
    pub proton: bool,
    pub umu: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallerWanted {
    pub id: u64,
    pub title: String,
    /// The installer's size in the catalog.
    pub size: Option<u64>,
    /// A stopped add ran it already: it runs again.
    pub resumed: bool,
}

/// An offline-installer add: [`download_installers`], then [`run_installers`].
#[derive(Debug)]
pub struct InstallerAdd {
    pub gogid: String,
    pub title: String,
    pub dlcs: Vec<InstallerWanted>,
    pub language: String,
    /// The version label of the game's installer GOG serves now.
    pub version: Option<String>,
    /// The installed game's version couldn't be compared with it.
    pub version_unchecked: bool,
    /// Bytes of installers still to download.
    pub download_size: u64,
    pub download_dir: PathBuf,
    /// `C:\GOG\<name>`.
    pub into: String,
    pub runtime: RuntimeNeeds,
    pub autosnapshot: bool,
    pub resume: bool,
    product: Box<Product>,
}

/// An offline-installer removal, ready for [`run_uninstallers`].
#[derive(Debug)]
pub struct InstallerRemove {
    pub title: String,
    pub plan: du::RemovePlan,
    pub runtime: RuntimeNeeds,
    pub resume: bool,
}

/// What a plan came to.
#[derive(Debug)]
pub enum Planned {
    /// Nothing to add (every DLC asked for, or every one to be had, is
    /// installed) or nothing to remove.
    Nothing(Change),
    /// An offline-installer game with no recorded language: ask, and plan again
    /// with [`PlanOptions::language`].
    NeedsLanguage {
        choices: Vec<String>,
        suggested: Option<String>,
    },
    DepotAdd(Box<DepotAdd>),
    DepotRemove(Box<DepotRemove>),
    InstallerAdd(Box<InstallerAdd>),
    InstallerRemove(Box<InstallerRemove>),
    /// Only from [`plan_finish`]: a depot journal, settled by [`finish_recover`].
    Recover {
        change: Change,
        dlcs: Vec<DlcRef>,
    },
    /// Only from [`plan_finish`]: the change is recorded already, and
    /// [`finish_clear`] drops its leftover record.
    Clear {
        change: Change,
    },
}

fn digest_of(parts: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

impl Planned {
    /// What the user agreed to: a plan made again with another digest must be
    /// shown again.
    pub fn digest(&self) -> u64 {
        match self {
            Planned::Nothing(c) => digest_of((0u8, c)),
            Planned::NeedsLanguage { choices, suggested } => digest_of((1u8, choices, suggested)),
            Planned::DepotAdd(a) => {
                let p = &a.plan;
                let dlcs: Vec<_> = p
                    .dlcs
                    .iter()
                    .map(|d| (&d.id, &d.title, d.download_size, d.disk_size))
                    .collect();
                let scripts: Vec<_> = p
                    .scripts
                    .iter()
                    .map(|s| (s.id, s.registry_values))
                    .collect();
                digest_of((
                    2u8,
                    (&p.gogid, &p.build_id, &p.language, &p.game_dir),
                    (dlcs, scripts, &p.installed, &p.already, &p.from_cache),
                    (&p.source_root, &p.game_files),
                    (p.download_size, p.disk_size, p.extra_bytes),
                    format!("{:?}{:?}", p.depot_cache, p.newer),
                    (a.autosnapshot, a.resume),
                ))
            }
            Planned::DepotRemove(r) => {
                let p = &r.plan;
                let removed: Vec<_> = p.removed.iter().map(|e| (&e.path, e.size)).collect();
                let restored: Vec<_> = p
                    .restored
                    .iter()
                    .map(|r| (&r.file.path, r.file.size, format!("{:?}", r.from)))
                    .collect();
                let ids = |v: &[DlcRef]| v.iter().map(|d| d.id).collect::<Vec<_>>();
                digest_of((
                    3u8,
                    (&p.gogid, &p.build_id, &p.language, &p.game_dir),
                    (ids(&p.installed), ids(&p.removing), ids(&p.cache_keeps)),
                    (removed, restored),
                    (p.autosnapshot, r.resume),
                ))
            }
            Planned::InstallerAdd(a) => {
                let dlcs: Vec<_> = a
                    .dlcs
                    .iter()
                    .map(|d| (d.id, &d.title, d.size, d.resumed))
                    .collect();
                digest_of((
                    4u8,
                    (&a.gogid, &a.into, &a.language, &a.version),
                    (dlcs, a.version_unchecked, a.download_size, &a.download_dir),
                    (a.runtime, a.autosnapshot, a.resume),
                ))
            }
            Planned::InstallerRemove(r) => {
                let dlcs: Vec<_> = r
                    .plan
                    .removing
                    .iter()
                    .map(|d| {
                        (
                            d.id,
                            d.uninstaller.as_ref().map(|u| u.number),
                            d.resumed,
                            d.log_missing,
                        )
                    })
                    .collect();
                digest_of((
                    5u8,
                    (&r.plan.gogid, &r.plan.into, dlcs),
                    (r.runtime, r.plan.autosnapshot, r.resume),
                ))
            }
            Planned::Recover { change, dlcs } => {
                digest_of((6u8, change, dlcs.iter().map(|d| d.id).collect::<Vec<_>>()))
            }
            Planned::Clear { change } => digest_of((7u8, change)),
        }
    }
}

fn title_of(game: &Game) -> String {
    game::read_launch_toml(&game.dirs)
        .map(|(t, _)| t.title)
        .unwrap_or_else(|_| game.gogid.clone())
}

fn language_of(game: &Game) -> String {
    update::language_of(game)
}

fn product_of(game: &Game) -> u64 {
    game.gogid.parse().unwrap_or(0)
}

fn takes_snapshot(game: &Game, opts: &AutoOptions) -> bool {
    snapshots::auto_skipped(&game.gogid, &game.dirs, opts).is_ok_and(|s| s.is_none())
}

/// A new change starts only on a game with none stopped.
fn clear_to_start(game: &Game) -> Result<(), PlanError> {
    let root = &game.dirs.root;
    if update::download_pending(root) || lay::read_journal(root)?.is_some_and(|j| j.is_update()) {
        return Err(Refusal::UpdatePending.into());
    }
    if let Some(p) = pending(game)? {
        return Err(Refusal::Pending(Box::new(p)).into());
    }
    Ok(())
}

/// The plan of adding `wanted` to `game` (freshly loaded). Writes nothing in the
/// game or the depot cache.
pub async fn plan_add<S: Source>(
    source: &S,
    ctx: &Arc<AppContext>,
    game: &Game,
    wanted: &Wanted,
    opts: &PlanOptions,
) -> Result<Planned, PlanError> {
    clear_to_start(game)?;
    match game.content.lane {
        Lane::Depot => depot_add(source, game, wanted, opts, false).await,
        Lane::Installer => installer_add(source, ctx, game, wanted, opts, &[]).await,
    }
}

/// The plan of removing the installed DLC `ids` from `game` (freshly loaded).
/// Ids that aren't installed are left out.
pub async fn plan_remove<S: Source>(
    source: &S,
    game: &Game,
    ids: &[u64],
    opts: &PlanOptions,
) -> Result<Planned, PlanError> {
    clear_to_start(game)?;
    match game.content.lane {
        Lane::Depot => depot_remove(source, game, ids, opts, false).await,
        Lane::Installer => installer_remove(game, ids, opts, &[]),
    }
}

/// The plan of finishing exactly the change that stopped.
pub async fn plan_finish<S: Source>(
    source: &S,
    ctx: &Arc<AppContext>,
    game: &Game,
    opts: &PlanOptions,
) -> Result<Planned, PlanError> {
    let Some(p) = pending(game)? else {
        return Err(Refusal::NothingPending.into());
    };
    let ids = p.ids();
    match (p.stage, p.change) {
        (Stage::Laying, change) => Ok(Planned::Recover {
            change,
            dlcs: p
                .dlcs
                .into_iter()
                .map(|d| DlcRef {
                    id: d.id,
                    title: d.title.unwrap_or_else(|| d.id.to_string()),
                })
                .collect(),
        }),
        (Stage::Downloading, change) if p.complete => Ok(Planned::Clear { change }),
        (Stage::Downloading, Change::Add) => {
            depot_add(source, game, &Wanted::Ids(ids), opts, true).await
        }
        (Stage::Downloading, Change::Remove) => depot_remove(source, game, &ids, opts, true).await,
        (Stage::Installers, Change::Add) => {
            let pending = di::pending(&game.dirs.root);
            installer_add(source, ctx, game, &Wanted::Ids(Vec::new()), opts, &pending).await
        }
        (Stage::Installers, Change::Remove) => {
            let pending = du::pending(&game.dirs.root);
            installer_remove(game, &[], opts, &pending)
        }
    }
}

async fn depot_add<S: Source>(
    source: &S,
    game: &Game,
    wanted: &Wanted,
    opts: &PlanOptions,
    resume: bool,
) -> Result<Planned, PlanError> {
    let id = product_of(game);
    let title = title_of(game);
    let (detail, owned) = source.catalog(id).await?;
    let language = language_of(game);
    let build_id = game.content.build_id.clone();
    let ib = source.installed_build(id, build_id.as_deref()).await?;
    let Some((version, generation, manifest)) = ib.listed else {
        return Err(match build_id {
            Some(build_id) if ib.matched == BuildMatch::Gone => Refusal::BuildGone { build_id },
            _ => Refusal::BuildUnknown,
        }
        .into());
    };
    if generation == 1 {
        return Err(Refusal::Generation1.into());
    }
    let build = build_id.unwrap_or_default();
    let mdlcs = select::manifest_dlcs(&manifest, &language);
    let infos = select::available(&detail.expanded_dlcs, &owned, Some(&mdlcs));
    let lane = select::Lane::Depot {
        build_id: build.clone(),
    };
    let installed = game.installed();
    let ids: Vec<u64> = match wanted {
        Wanted::All => infos
            .iter()
            .filter(|d| d.owned && d.in_build && !installed.contains(&d.id))
            .map(|d| d.id)
            .collect(),
        Wanted::Ids(ids) => {
            let mut out = Vec::new();
            for id in ids {
                if installed.contains(id) || out.contains(id) {
                    continue;
                }
                select::check_id(*id, &title, &infos, &lane)
                    .map_err(|e| Refusal::Selection(Box::new(e)))?;
                out.push(*id);
            }
            out
        }
    };
    if ids.is_empty() {
        return Ok(Planned::Nothing(Change::Add));
    }
    let newer = match &ib.matched {
        BuildMatch::Older {
            newest_id,
            newest_version,
        } => Some(NewerBuild {
            build_id: newest_id.clone(),
            version: newest_version.clone(),
        }),
        _ => None,
    };
    let upgrade = match &game.cache_root {
        Some(root) => {
            source
                .cache_upgrade(root, &manifest, &build, &language)
                .await
        }
        None => None,
    };
    let plan = dlc::plan_add(&dlc::PlanInput {
        game,
        title: &title,
        version: Some(version),
        newer,
        tree_name: manifest.install_directory().to_string(),
        infos: &infos,
        wanted: &ids,
        cache_upgrade: upgrade.as_ref(),
    });
    let deps_root =
        depot::cache_roots(opts.cache_base.as_deref(), id, None).map(|(_, _, deps)| deps);
    Ok(Planned::DepotAdd(Box::new(DepotAdd {
        // A resumed download took its snapshot on its first try.
        autosnapshot: !resume && takes_snapshot(game, &opts.snapshots),
        resume,
        plan,
        manifest,
        generation,
        infos,
        deps_root,
    })))
}

async fn depot_remove<S: Source>(
    source: &S,
    game: &Game,
    ids: &[u64],
    opts: &PlanOptions,
    resume: bool,
) -> Result<Planned, PlanError> {
    let installed = game.installed();
    let removing: Vec<u64> = ids
        .iter()
        .copied()
        .filter(|id| installed.contains(id))
        .collect();
    if removing.is_empty() {
        return Ok(Planned::Nothing(Change::Remove));
    }
    let id = product_of(game);
    let title = title_of(game);
    let language = language_of(game);
    let Some(build) = game.content.build_id.clone() else {
        return Err(Refusal::BuildUnknown.into());
    };
    // The installed build's manifest: kept in the game dir, else GOG's listing.
    let kept = build_manifest::load(&game.dirs.root).filter(|s| s.build_id == build);
    let (version, generation, manifest) = match kept {
        Some(s) => (game.content.version.clone(), s.generation, s.manifest),
        None => match source.installed_build(id, Some(&build)).await?.listed {
            Some((v, g, m)) => (Some(v), g, m),
            None => return Err(Refusal::NoManifest { build_id: build }.into()),
        },
    };
    let mut products = vec![game.gogid.clone()];
    products.extend(installed.iter().map(u64::to_string));
    let depots = source.depot_lists(&manifest, &products, &language).await?;
    let plan = rm::plan_remove(&rm::PlanInput {
        game,
        title: &title,
        version,
        generation,
        tree_name: manifest.install_directory().to_string(),
        depots: &depots,
        removing: &removing,
        autosnapshot: takes_snapshot(game, &opts.snapshots),
    })
    // Its one refusal: a download on a generation 1 build.
    .map_err(|why| {
        tracing::info!("{}", crate::redact::scrub_text(&why));
        Refusal::Generation1
    })?;
    let deps_root =
        depot::cache_roots(opts.cache_base.as_deref(), id, None).map(|(_, _, deps)| deps);
    Ok(Planned::DepotRemove(Box::new(DepotRemove {
        plan,
        resume,
        manifest,
        deps_root,
    })))
}

/// What running the game's Windows programs would download first. Nothing is
/// downloaded or asked.
pub fn runtime_needs(game: &Game) -> Result<RuntimeNeeds, PlanError> {
    let (baked, _) = game::read_launch_toml(&game.dirs)?;
    let l4 = compat::load_user_for(&game.gogid, HostOs::Linux)?;
    let runtime = l4.entry.runtime.clone().unwrap_or(baked.runtime.clone());
    let r = ProtonRef::parse(&runtime).map_err(MacAppError::Proton)?;
    let proton = match setup::find_proton(&r)? {
        Some(b) => setup::changed_managed(&r, &b.dir).is_some(),
        None => true,
    };
    let umu = match umu::stored_at(&Config::path()) {
        None => return Err(Refusal::NoUmuChoice.into()),
        Some(UmuMode::System) => false,
        Some(UmuMode::Zipapp) => {
            store::installed(catalog::UMU, setup::pinned_version(catalog::UMU)).is_none()
        }
    };
    Ok(RuntimeNeeds { proton, umu })
}

/// The Windows installers of the DLC `ids` of `product` in `language`, as the
/// download engine would take them now.
async fn installer_tasks(
    ctx: &Arc<AppContext>,
    product: &Product,
    ids: &[u64],
    language: &str,
) -> Vec<FileTask> {
    let filters = Filters {
        os: Some(Os::Windows),
        language: Some(language.to_string()),
        kinds: Vec::new(),
        with_dlcs: true,
        only_dlcs: Some(ids.to_vec()),
    };
    let mut tasks = crate::engine::plan(ctx, std::slice::from_ref(product), &filters, false).await;
    tasks.retain(|t| t.dlc_id.is_some());
    tasks
}

fn missing_bytes(tasks: &[FileTask]) -> u64 {
    tasks
        .iter()
        .filter(|t| !matches!(t.status, Status::Present))
        .map(|t| t.total_size)
        .sum()
}

async fn installer_add<S: Source>(
    source: &S,
    ctx: &Arc<AppContext>,
    game: &Game,
    wanted: &Wanted,
    opts: &PlanOptions,
    pending: &[lay::AddingDlc],
) -> Result<Planned, PlanError> {
    let asked = opts.language.as_deref();
    if let (Some(recorded), Some(asked)) = (&game.content.language, asked)
        && !language::same_language(asked, recorded)
    {
        return Err(Refusal::LanguageMismatch {
            recorded: recorded.clone(),
            asked: asked.into(),
        }
        .into());
    }
    let id = product_of(game);
    let title = title_of(game);
    let (detail, owned) = source.catalog(id).await?;
    let installed = game.installed();
    // Never assumed: a DLC installer in another language than the game's may not
    // fit it.
    let Some(language) = game.content.language.clone().or(asked.map(str::to_string)) else {
        let mut choices: Vec<String> = detail
            .downloads
            .iter()
            .flat_map(|d| &d.installers)
            .filter(|e| e.os == Some(Os::Windows))
            .filter_map(|e| e.language.clone())
            .collect();
        choices.sort();
        choices.dedup();
        let configured = &ctx.cfg.gog.language;
        let suggested = choices
            .iter()
            .find(|c| language::same_language(configured, c))
            .cloned();
        return Ok(Planned::NeedsLanguage { choices, suggested });
    };
    let infos = select::installer_infos(&detail.expanded_dlcs, &owned, &language);
    let resume = !pending.is_empty();
    let ids: Vec<u64> = match wanted {
        _ if resume => pending.iter().map(|p| p.id).collect(),
        Wanted::All => infos
            .iter()
            .filter(|d| d.owned && d.in_build && !installed.contains(&d.id))
            .map(|d| d.id)
            .collect(),
        Wanted::Ids(ids) => {
            let mut out = Vec::new();
            for id in ids {
                if installed.contains(id) || out.contains(id) {
                    continue;
                }
                select::check_id(*id, &title, &infos, &select::Lane::Installer)
                    .map_err(|e| Refusal::Selection(Box::new(e)))?;
                out.push(*id);
            }
            out
        }
    };
    if ids.is_empty() {
        return Ok(Planned::Nothing(Change::Add));
    }
    let dlcs: Vec<InstallerWanted> = ids
        .iter()
        .map(|id| {
            let info = infos.iter().find(|d| d.id == *id);
            let stopped = pending.iter().find(|p| p.id == *id);
            InstallerWanted {
                id: *id,
                title: stopped
                    .map(|p| p.title.clone())
                    .or_else(|| info.map(|d| d.title.clone()))
                    .unwrap_or_else(|| id.to_string()),
                size: info.and_then(|d| d.download_size),
                resumed: stopped.is_some(),
            }
        })
        .collect();
    if let Some(d) = dlcs
        .iter()
        .find(|d| !infos.iter().any(|i| i.id == d.id && i.in_build))
    {
        return Err(Refusal::NoInstaller {
            id: d.id,
            title: d.title.clone(),
        }
        .into());
    }
    let version = select::installer_version(&detail, &language);
    let version_unchecked =
        match di::version_check(game.content.version.as_deref(), version.as_deref()) {
            VersionCheck::Same => false,
            VersionCheck::Differs { installed, current } => {
                return Err(Refusal::VersionDiffers { installed, current }.into());
            }
            VersionCheck::Unknown => true,
        };
    let (into, _) = di::install_dir(game)?;
    let tasks = installer_tasks(ctx, &detail, &ids, &language).await;
    Ok(Planned::InstallerAdd(Box::new(InstallerAdd {
        gogid: game.gogid.clone(),
        title,
        dlcs,
        language,
        version,
        version_unchecked,
        download_size: missing_bytes(&tasks),
        download_dir: PathBuf::from(ctx.cfg.download.dir.clone().unwrap_or_default()),
        into,
        runtime: runtime_needs(game)?,
        autosnapshot: !resume && takes_snapshot(game, &opts.snapshots),
        resume,
        product: Box::new(detail),
    })))
}

fn installer_remove(
    game: &Game,
    ids: &[u64],
    opts: &PlanOptions,
    pending: &[lay::AddingDlc],
) -> Result<Planned, PlanError> {
    let resume = !pending.is_empty();
    let refs: Vec<DlcRef> = if resume {
        pending
            .iter()
            .map(|p| DlcRef {
                id: p.id,
                title: p.title.clone(),
            })
            .collect()
    } else {
        game.content
            .refs()
            .into_iter()
            .filter(|r| ids.contains(&r.id))
            .collect()
    };
    if refs.is_empty() {
        return Ok(Planned::Nothing(Change::Remove));
    }
    let resumed: Vec<u64> = pending.iter().map(|p| p.id).collect();
    // A rerun took its snapshot on the first try.
    let autosnapshot = !resume && takes_snapshot(game, &opts.snapshots);
    let plan =
        du::plan(game, &refs, &resumed, autosnapshot).map_err(|e| Refusal::CannotUninstall {
            detail: e.to_string(),
        })?;
    // With only records to drop, nothing runs.
    let runtime = if plan.removing.iter().any(|d| d.uninstaller.is_some()) {
        runtime_needs(game)?
    } else {
        RuntimeNeeds::default()
    };
    Ok(Planned::InstallerRemove(Box::new(InstallerRemove {
        title: title_of(game),
        plan,
        runtime,
        resume,
    })))
}

// — runs —

/// Why a run ended without doing what was planned.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// Nothing was changed.
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// [`AddError::Interrupted`] is a stop asked for, not a failure.
    #[error(transparent)]
    Change(#[from] AddError),
    #[error(transparent)]
    Depot(#[from] DepotError),
}

/// How a depot-lane change runs.
pub struct DepotRun<'a> {
    pub snapshots: AutoOptions,
    /// Bytes a second.
    pub limit: Option<u64>,
    pub disk_check: bool,
    pub free_space: &'a (dyn FreeSpace + Send + Sync),
    /// Stops the download.
    pub cancel: &'a CancellationToken,
    /// Whether core should stop. Also asked between files while they are laid:
    /// answer `false` there to let the lay finish.
    pub stop: &'a dyn Fn() -> bool,
    /// The download is whole; nothing is laid yet.
    pub fetched: &'a dyn Fn(),
    pub progress: &'a mut dyn FnMut(&DepotEvent),
}

/// What the download closure needs of a [`DepotRun`] and its plan.
struct Fetch<'a> {
    manifest: &'a Manifest,
    build_id: &'a str,
    deps_root: Option<&'a Path>,
    limit: Option<u64>,
    disk_check: bool,
    free_space: &'a (dyn FreeSpace + Send + Sync),
    cancel: &'a CancellationToken,
    fetched: &'a dyn Fn(),
}

impl Fetch<'_> {
    async fn run<S: Source>(
        &self,
        source: &S,
        inputs: depot::DownloadInputs,
        root: PathBuf,
        progress: &mut dyn FnMut(&DepotEvent),
    ) -> Result<(), DepotError> {
        let deps_root = self.deps_root.ok_or(DepotError::NoCacheDir)?;
        let support_root = root.join("gog-support");
        let spec = FetchSpec {
            manifest: self.manifest,
            build_id: self.build_id,
            inputs: &inputs,
            old_manifest: None,
            install_root: &root,
            support_root: &support_root,
            deps_root,
            limit: self.limit,
            disk_check: self.disk_check,
        };
        let (events, mut said) = tokio::sync::mpsc::unbounded_channel();
        let fetch = source.fetch(&spec, &events, self.cancel, self.free_space);
        tokio::pin!(fetch);
        // Never dropped early: a cancel goes through the token.
        loop {
            tokio::select! {
                ended = &mut fetch => {
                    while let Ok(event) = said.try_recv() {
                        progress(&event);
                    }
                    ended?;
                    (self.fetched)();
                    return Ok(());
                }
                Some(event) = said.recv() => progress(&event),
            }
        }
    }
}

/// Run a planned depot-lane add: GOG is asked that the DLC is owned before any
/// file is fetched, then [`dlc::add`].
pub async fn run_depot_add<S: Source>(
    source: &S,
    game: &mut Game,
    add: &DepotAdd,
    run: DepotRun<'_>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<AddOutcome, RunError> {
    let plan = &add.plan;
    let fetching: Vec<u64> = plan
        .dlcs
        .iter()
        .filter(|d| d.download_size > 0)
        .filter_map(|d| d.id.parse().ok())
        .collect();
    if let Some(bad) = source
        .first_unowned(&fetching, add.generation, &add.manifest)
        .await?
    {
        let mut infos = add.infos.clone();
        for d in infos.iter_mut().filter(|d| d.id == bad) {
            d.owned = false;
        }
        let lane = select::Lane::Depot {
            build_id: plan.build_id.clone(),
        };
        let e = select::check_id(bad, &plan.title, &infos, &lane)
            .expect_err("an unowned DLC is refused");
        return Err(Refusal::Selection(Box::new(e)).into());
    }
    let opts = AddOptions {
        snapshots: AutoOptions {
            skip: !add.autosnapshot,
            ..run.snapshots
        },
        ..AddOptions::default()
    };
    let download = Fetch {
        manifest: &add.manifest,
        build_id: &plan.build_id,
        deps_root: add.deps_root.as_deref(),
        limit: run.limit,
        disk_check: run.disk_check,
        free_space: run.free_space,
        cancel: run.cancel,
        fetched: run.fetched,
    };
    let progress = run.progress;
    let fetch = async |inputs: depot::DownloadInputs, root: PathBuf| {
        download.run(source, inputs, root, progress).await
    };
    Ok(dlc::add(game, plan, fetch, &opts, emit, run.stop).await?)
}

/// Run a planned depot-lane removal ([`rm::remove`]).
pub async fn run_depot_remove<S: Source>(
    source: &S,
    game: &mut Game,
    remove: &DepotRemove,
    run: DepotRun<'_>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<RemoveOutcome, RunError> {
    let plan = &remove.plan;
    let opts = AddOptions {
        snapshots: AutoOptions {
            skip: !plan.autosnapshot,
            ..run.snapshots
        },
        ..AddOptions::default()
    };
    let download = Fetch {
        manifest: &remove.manifest,
        build_id: &plan.build_id,
        deps_root: remove.deps_root.as_deref(),
        limit: run.limit,
        disk_check: run.disk_check,
        free_space: run.free_space,
        cancel: run.cancel,
        fetched: run.fetched,
    };
    let progress = run.progress;
    let fetch = async |inputs: depot::DownloadInputs, root: PathBuf| {
        download.run(source, inputs, root, progress).await
    };
    Ok(rm::remove(game, plan, fetch, &opts, emit, run.stop).await?)
}

/// Why the DLC installers aren't all here.
#[derive(Debug, thiserror::Error)]
pub enum InstallersError {
    #[error("stopped during the DLC installers' download")]
    Cancelled,
    #[error("not enough disk space for the DLC installers")]
    Space,
    #[error("{0} DLC installer file(s) failed to download")]
    Failed(u32),
    /// No setup `.exe` of the DLC came of the download.
    #[error("no downloaded setup .exe for DLC {0}")]
    Missing(u64),
}

/// A file the download planned: which record is its download.
fn is_record_of(t: &FileTask, r: &crate::state::records::InstallRecord) -> bool {
    r.dlc_id == t.dlc_id
        && r.entry_id == t.entry.id
        && r.file_id == t.file.id
        && r.version == t.entry.version
}

/// Download (when missing) the installers of `add`, through the download engine
/// into `download.dir`; their setup `.exe`s, in the plan's order. `scope` stops
/// it and carries its progress (subscribe before calling).
pub async fn download_installers(
    ctx: &Arc<AppContext>,
    scope: &JobScope,
    add: &InstallerAdd,
) -> Result<Vec<InstallerDlc>, InstallersError> {
    let ids: Vec<u64> = add.dlcs.iter().map(|d| d.id).collect();
    let tasks = installer_tasks(ctx, &add.product, &ids, &add.language).await;
    // The files GOG serves now: only their records count below, never an older
    // download of the same DLC.
    let wanted = tasks.clone();
    if tasks.iter().any(|t| !matches!(t.status, Status::Present)) {
        let summary = crate::engine::execute_job(ctx, scope, tasks).await;
        if scope.cancel_token().is_cancelled() {
            return Err(InstallersError::Cancelled);
        }
        if summary.failed > 0 {
            return Err(InstallersError::Failed(summary.failed));
        }
        // The disk preflight's class: nothing was downloaded.
        if summary.worst_exit_class == Some(6) {
            return Err(InstallersError::Space);
        }
    }
    if scope.cancel_token().is_cancelled() {
        return Err(InstallersError::Cancelled);
    }
    let root = PathBuf::from(ctx.cfg.download.dir.clone().unwrap_or_default());
    let state = ctx.state.lock().expect("state lock");
    add.dlcs
        .iter()
        .map(|d| {
            let rec = state
                .installs
                .iter()
                .rev()
                .find(|r| {
                    r.product_id == add.product.id
                        && r.dlc_id == Some(d.id)
                        && r.path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                        && wanted.iter().any(|t| is_record_of(t, r))
                        && root.join(&r.path).is_file()
                })
                .ok_or(InstallersError::Missing(d.id))?;
            Ok(InstallerDlc {
                id: d.id,
                title: d.title.clone(),
                setup: root.join(&rec.path),
                version: rec.version.clone(),
            })
        })
        .collect()
}

/// How installers or uninstallers run.
pub struct InstallerRun<'a> {
    pub snapshots: AutoOptions,
    /// The game's umu: [`setup::game_runner`] in production.
    pub runner: &'a mut di::Runner<'a>,
    /// Asked before each one; `true` ends the run with the journal kept
    /// ([`AddError::Interrupted`]). One that runs is never stopped.
    pub stop: &'a dyn Fn() -> bool,
    /// Told as each one starts how many are still to start after it: at 0 a stop
    /// no longer takes effect.
    pub starting: &'a mut dyn FnMut(usize),
}

/// Run the downloaded installers of `add` in the game's prefix ([`di::add`]).
pub fn run_installers(
    game: &mut Game,
    add: &InstallerAdd,
    installers: Vec<InstallerDlc>,
    run: InstallerRun<'_>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<AddOutcome, AddError> {
    let plan = di::AddPlan {
        dlcs: installers,
        language: Some(add.language.clone()),
    };
    let opts = di::AddOptions {
        snapshots: AutoOptions {
            skip: !add.autosnapshot,
            ..run.snapshots
        },
        ..di::AddOptions::default()
    };
    di::add_reporting(game, &plan, run.runner, &opts, emit, run.stop, run.starting)
}

/// Run the uninstallers of `remove` in the game's prefix ([`du::remove`]).
pub fn run_uninstallers(
    game: &mut Game,
    remove: &InstallerRemove,
    run: InstallerRun<'_>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<du::RemoveOutcome, AddError> {
    let opts = du::RemoveOptions {
        snapshots: AutoOptions {
            skip: !remove.plan.autosnapshot,
            ..run.snapshots
        },
        ..du::RemoveOptions::default()
    };
    du::remove_reporting(
        game,
        &remove.plan.refs(),
        run.runner,
        &opts,
        emit,
        run.stop,
        run.starting,
    )
}

/// Settle the depot journal of a stopped add or removal: forward, or back when
/// what it lays is gone. After a finished add, the game's setup runs for the
/// DLC's install scripts. `None` when no journal is there any more.
pub fn finish_recover(
    game: &mut Game,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<Option<Direction>, AddError> {
    for message in rollback::settle_pending(&game.gogid, &snapshots::Backends::real())? {
        emit(&ProgressEvent::Warn { message });
    }
    let _lock = relocate::lock_game(&game.gogid)?;
    game::refuse_running(&game.gogid, &game.dirs.root, &game.dirs.prefix)?;
    *game = game.reload()?;
    let Some(p) = pending(game)?.filter(|p| p.stage == Stage::Laying) else {
        return Ok(None);
    };
    let direction = dlc::recover_locked(game, Reflink::Try, emit)?;
    // A removal's recovery runs setup itself.
    if p.change == Change::Add
        && direction == Some(Direction::Forward)
        && let Err(e) = setup::setup(
            &game.gogid,
            &setup::SetupOptions {
                refresh: false,
                prompt: None,
                runtime_snapshot: None,
                rebuilding: false,
            },
            emit,
        )
    {
        emit(&ProgressEvent::Warn {
            message: format!("the DLC is in place, but setup (GOG's install scripts) failed: {e}"),
        });
    }
    Ok(direction)
}

/// Drop the leftover record of a change the game records already.
pub fn finish_clear(game: &mut Game) -> Result<(), AbandonError> {
    dlc::settle_rebuild(game, &mut |_| {})?;
    let _lock = relocate::lock_game(&game.gogid)?;
    game::refuse_running(&game.gogid, &game.dirs.root, &game.dirs.prefix)?;
    *game = game.reload()?;
    if pending(game)?.is_some_and(|p| p.stage == Stage::Downloading && p.complete) {
        discard(&game.dirs.root)?;
    }
    Ok(())
}

/// GOG as a test makes it up, with no network: one game on a build `1.0` and its
/// DLC, each with a depot of one file, `dlc-<id>.pak`, and a Windows installer of
/// the same version. It downloads nothing.
#[cfg(any(test, feature = "test-util"))]
pub struct MadeUp {
    pub product: u64,
    /// The install directory of the build: the tree's name in the depot cache.
    pub tree: String,
    /// Each DLC's id and title.
    pub dlcs: Vec<(u64, String)>,
    pub owned: Vec<u64>,
}

#[cfg(any(test, feature = "test-util"))]
impl MadeUp {
    fn installer(id: &str, size: u64) -> serde_json::Value {
        serde_json::json!({
            "installers": [{
                "id": id, "name": "Setup", "os": "windows", "language": "en",
                "version": "1.0", "total_size": size,
                "files": [{"id": "f1", "size": size, "downlink": "http://127.0.0.1:1/f1"}]
            }]
        })
    }

    fn manifest(&self) -> Result<Manifest, DepotError> {
        let mut ids = vec![self.product];
        ids.extend(self.dlcs.iter().map(|(id, _)| *id));
        let products: Vec<_> = ids
            .iter()
            .map(|id| {
                serde_json::json!({
                    "name": self.tree, "productId": id.to_string(),
                    "temp_executable": "", "temp_arguments": ""
                })
            })
            .collect();
        let depots: Vec<_> = ids
            .iter()
            .map(|id| {
                serde_json::json!({
                    "compressedSize": 100, "size": 200, "languages": ["en-US"],
                    "manifest": "0123456789abcdef", "productId": id.to_string()
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "baseProductId": self.product.to_string(), "installDirectory": self.tree,
            "platform": "windows", "products": products, "depots": depots
        }))
        .map_err(DepotError::library)
    }
}

#[cfg(any(test, feature = "test-util"))]
impl Source for MadeUp {
    async fn catalog(&self, _: u64) -> Result<(Product, Vec<u64>), PlanError> {
        let dlcs: Vec<_> = self
            .dlcs
            .iter()
            .map(|(id, title)| {
                serde_json::json!({
                    "id": id, "title": title,
                    "downloads": Self::installer(&format!("en{id}"), 300)
                })
            })
            .collect();
        let product = serde_json::from_value(serde_json::json!({
            "id": self.product, "title": "Made Up", "expanded_dlcs": dlcs,
            "downloads": Self::installer("en1installer0", 900)
        }))
        .map_err(DepotError::library)?;
        Ok((product, self.owned.clone()))
    }

    async fn installed_build(&self, _: u64, _: Option<&str>) -> Result<InstalledBuild, DepotError> {
        Ok(InstalledBuild {
            matched: BuildMatch::Newest,
            listed: Some(("1.0".into(), 2, self.manifest()?)),
            newest: None,
        })
    }

    async fn cache_upgrade(
        &self,
        _: &Path,
        _: &Manifest,
        _: &str,
        _: &str,
    ) -> Option<Result<Upgrade, String>> {
        None
    }

    async fn depot_lists(
        &self,
        _: &Manifest,
        products: &[String],
        _: &str,
    ) -> Result<Vec<DepotList>, DepotError> {
        Ok(products
            .iter()
            .map(|product| {
                let path = format!("{}/dlc-{product}.pak", self.tree);
                DepotList {
                    product: product.clone(),
                    languages: vec!["en-US".into()],
                    manifest: "0123456789abcdef".into(),
                    sizes: [(path.clone(), 200)].into(),
                    md5s: Default::default(),
                    paths: vec![path],
                }
            })
            .collect())
    }

    async fn first_unowned(
        &self,
        _: &[u64],
        _: u32,
        _: &Manifest,
    ) -> Result<Option<u64>, DepotError> {
        Ok(None)
    }

    async fn fetch(
        &self,
        _: &FetchSpec<'_>,
        _: &UnboundedSender<DepotEvent>,
        _: &CancellationToken,
        _: &(dyn FreeSpace + Send + Sync),
    ) -> Result<(u64, u64), DepotError> {
        Err(DepotError::Library("nothing to download".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_states_go_before_the_partial_files_and_no_link_is_followed() {
        let t = tempfile::tempdir().unwrap();
        let outside = t.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("x.state"), b"keep").unwrap();
        let temp = t.path().join("!Temp");
        std::fs::create_dir_all(temp.join("a/b")).unwrap();
        std::fs::write(temp.join("a/b/f.download"), b"part").unwrap();
        std::fs::write(temp.join("a/b/f.state"), b"state").unwrap();
        std::os::unix::fs::symlink(&outside, temp.join("link")).unwrap();
        drop_states(&temp).unwrap();
        assert!(!temp.join("a/b/f.state").exists());
        assert!(temp.join("a/b/f.download").is_file());
        assert!(outside.join("x.state").is_file());
        drop_scratch(&temp).unwrap();
        assert!(!temp.exists());
        assert!(outside.join("x.state").is_file());
    }

    #[test]
    fn only_plain_install_dirs_name_a_scratch() {
        assert_eq!(scratch_of("Game"), Some(PathBuf::from("Game/!Temp")));
        assert_eq!(scratch_of("A/B"), Some(PathBuf::from("A/B/!Temp")));
        for bad in ["", "..", "/abs", "a/../b", "A\\B"] {
            assert_eq!(scratch_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_root_held_by_a_download_cant_be_cleared() {
        let t = tempfile::tempdir().unwrap();
        let a = depot::hold_root(t.path(), false).unwrap().unwrap();
        let b = depot::hold_root(t.path(), false).unwrap().unwrap();
        assert!(depot::hold_root(t.path(), true).unwrap().is_none());
        drop((a, b));
        let clearing = depot::hold_root(t.path(), true).unwrap().unwrap();
        assert!(depot::hold_root(t.path(), false).unwrap().is_none());
        drop(clearing);
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0);
    }

    /// Only a targeted run keeps everything in `!Temp` (gog-warp roots every
    /// write of an `upgrade_from` run there), and an add's is one.
    #[test]
    fn an_adds_download_is_targeted() {
        let inputs = depot::add_inputs("en-US", &[], &["1".into()]);
        assert!(inputs.targeted && inputs.switch_from.is_none());
    }
}
