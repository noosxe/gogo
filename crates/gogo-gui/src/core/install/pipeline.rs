//! The core pipelines behind installs, as a trait, so that tests drive the app without
//! running umu or Wine.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gogo::app::AppContext;
use gogo::auth::TokenProvider;
use gogo::config::Config;
use gogo::engine::FreeSpace;
use gogo::engine::events::ProgressEvent;
use gogo::engine::job::JobScope;
use gogo::gog::depot::{self, DepotError, DepotEvent};
use gogo::gog::lay::Direction;
use gogo::linuxapp::build::{self, LinuxAppOptions};
use gogo::linuxapp::dlc::{AddError, Game};
use gogo::linuxapp::dlc_change::{self as dc, PlanError, PlanOptions, Planned, RunError};
use gogo::linuxapp::dlc_installer::InstallerDlc;
use gogo::linuxapp::game;
use gogo::linuxapp::leftovers::{self, Processes, System};
use gogo::linuxapp::preview::{
    self, Answers, BuildPreview, BuildRequest, EntryPreview, Env, Preview, SetupPreview,
};
use gogo::linuxapp::proton::ProtonRef;
use gogo::linuxapp::setup::{self, SetupOptions};
use gogo::linuxapp::snapshots::{AutoOptions, Backends, SnapshotOptions};
use gogo::linuxapp::source::{self, Files, Source};
use gogo::linuxapp::update::{self as linux_update, UpdateOptions, UpdateOutcome, UpdatePlan};
use gogo::linuxapp::update_fetch::{self, Gog, Newer, PrepareError, Prepared, Wanted};
use gogo::linuxapp::{comet, galaxy_switch, rebuild};
use gogo::macapp::compat::{self, GalaxyMode, Os};
use gogo::macapp::launch::Library;
use gogo::macapp::lutris;
use gogo::macapp::prompt::PromptSpec;
use gogo::macapp::{MacAppError, RendererChoice, catalog};
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::super::errors;

/// What of a run failed.
#[derive(Debug)]
pub(crate) enum Failed {
    Pipeline(MacAppError),
    /// The game runs, so it isn't set up again.
    Running(MacAppError),
    /// The game files could not be had.
    Files(DepotError),
    /// The game is set up; installing Comet afterwards was not.
    Comet(MacAppError),
}

/// A build the user agreed to.
#[derive(Debug, Clone)]
pub(crate) struct Build {
    pub product: u64,
    pub source: Source,
    /// `--runtime`.
    pub runtime: Option<String>,
    pub renderer: RendererChoice,
    /// The `gogo` CLI the game's launcher will run.
    pub gogo: PathBuf,
}

/// One update to run.
pub(crate) struct UpdateRun<'a> {
    pub session: Arc<dyn TokenProvider>,
    pub game: &'a mut Game,
    pub plan: &'a UpdatePlan,
    /// Bytes a second.
    pub limit: Option<u64>,
    /// Stops the download.
    pub cancel: &'a CancellationToken,
    /// Whether core should stop: only while nothing is being laid.
    pub stop: &'a dyn Fn() -> bool,
    /// Called once the download is whole, before anything is laid.
    pub fetched: &'a dyn Fn(),
    pub progress: &'a mut dyn FnMut(&DepotEvent),
    pub emit: &'a mut dyn FnMut(&ProgressEvent),
}

/// Which DLC change to plan.
pub(crate) enum DlcAsk {
    Add(dc::Wanted),
    Remove(Vec<u64>),
    /// Exactly the change that stopped.
    Finish,
}

/// One depot-lane DLC add or removal to run.
pub(crate) struct DlcDepotRun<'a> {
    pub session: Arc<dyn TokenProvider>,
    pub ctx: &'a Arc<AppContext>,
    pub game: &'a mut Game,
    /// A [`Planned::DepotAdd`] or [`Planned::DepotRemove`].
    pub planned: &'a Planned,
    /// Bytes a second.
    pub limit: Option<u64>,
    /// Stops the download, and only that.
    pub cancel: &'a CancellationToken,
    /// The download is whole; nothing is laid yet.
    pub fetched: &'a dyn Fn(),
    pub progress: &'a mut dyn FnMut(&DepotEvent),
    pub emit: &'a mut dyn FnMut(&ProgressEvent),
}

/// How installers or uninstallers are run.
pub(crate) struct DlcInstallerRun<'a> {
    pub game: &'a mut Game,
    /// Asked before each one.
    pub stop: &'a dyn Fn() -> bool,
    /// Told as each starts how many are still to start after it.
    pub starting: &'a mut dyn FnMut(usize),
    pub emit: &'a mut dyn FnMut(&ProgressEvent),
}

fn no_dlc() -> DepotError {
    DepotError::Library("these pipelines don't change DLC".to_string())
}

/// How installs reach gogo-core. Every method blocks: call it off the runtime's
/// workers.
pub(crate) trait Pipelines: Send + Sync {
    /// What `game.move` is run with; only tests pretend anything.
    fn move_faults(&self) -> gogo::macapp::relocate::Faults {
        gogo::macapp::relocate::Faults::default()
    }

    /// Plan the update of `game`, to `build` when one is named. Writes nothing in
    /// the game.
    fn update_plan(
        &self,
        _session: Arc<dyn TokenProvider>,
        _game: &Game,
        _title: &str,
        _build: Option<&str>,
    ) -> Result<Prepared, PrepareError> {
        Err(PrepareError::Net(no_updates()))
    }

    /// Whether `game`'s branch has a newer build, and what getting it costs.
    fn update_check(
        &self,
        _session: Arc<dyn TokenProvider>,
        _game: &Game,
    ) -> Result<Option<Newer>, DepotError> {
        Err(no_updates())
    }

    /// `[snapshots] auto` and `keep_auto`, for an update.
    fn auto_snapshots(&self) -> AutoOptions {
        let (backends, keep_auto) = self.snapshots();
        AutoOptions {
            skip: false,
            keep_auto,
            backends,
        }
    }

    /// Run a planned update: only after the user confirmed.
    fn update_run(&self, _run: UpdateRun<'_>) -> Result<UpdateOutcome, AddError> {
        Err(AddError::Depot(no_updates()))
    }

    /// Plan a DLC change of `game`. Writes nothing.
    fn dlc_plan(
        &self,
        _session: Arc<dyn TokenProvider>,
        _ctx: &Arc<AppContext>,
        _game: &Game,
        _ask: &DlcAsk,
        _opts: &PlanOptions,
    ) -> Result<Planned, PlanError> {
        Err(PlanError::Depot(no_dlc()))
    }

    /// Run a planned depot-lane DLC change: only after the user confirmed. What
    /// core warns about once it is done.
    fn dlc_depot_run(&self, _run: DlcDepotRun<'_>) -> Result<Vec<String>, RunError> {
        Err(RunError::Depot(no_dlc()))
    }

    /// Download the installers of an offline-installer add, until `scope` is
    /// cancelled.
    fn dlc_installers(
        &self,
        _ctx: &Arc<AppContext>,
        _scope: &JobScope,
        _add: &dc::InstallerAdd,
        _progress: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<Vec<InstallerDlc>, dc::InstallersError> {
        Err(dc::InstallersError::Failed(1))
    }

    /// Run the downloaded installers of an add in the game's prefix.
    fn dlc_installer_add(
        &self,
        _add: &dc::InstallerAdd,
        _installers: Vec<InstallerDlc>,
        _run: DlcInstallerRun<'_>,
    ) -> Result<Vec<String>, AddError> {
        Err(AddError::Depot(no_dlc()))
    }

    /// Run the uninstallers of a removal in the game's prefix.
    fn dlc_installer_remove(
        &self,
        _remove: &dc::InstallerRemove,
        _run: DlcInstallerRun<'_>,
    ) -> Result<Vec<String>, AddError> {
        Err(AddError::Depot(no_dlc()))
    }

    /// Settle the depot journal of a stopped DLC change.
    fn dlc_recover(
        &self,
        _game: &mut Game,
        _emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<Option<Direction>, AddError> {
        Err(AddError::Depot(no_dlc()))
    }

    /// What installing the catalogue entry `id` on its own would do. Reads the
    /// release from GitHub; writes nothing.
    fn preview_entry(
        &self,
        _id: &str,
        _version: Option<&str>,
        _answers: &Answers,
    ) -> Result<Preview<EntryPreview>, MacAppError> {
        unreachable!("not supported")
    }

    /// Install what [`preview_entry`](Self::preview_entry) showed. `false`: `stop`
    /// ended it. `committed` once it can't.
    fn install_entry(
        &self,
        _preview: &EntryPreview,
        _answers: &Answers,
        _stop: &CancellationToken,
        _committed: &mut dyn FnMut() -> bool,
        _emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<bool, MacAppError> {
        unreachable!("not supported")
    }

    /// The processes `doctor.stop_leftovers` looks at and signals.
    fn processes(&self) -> Arc<dyn Processes> {
        unreachable!("not supported")
    }

    /// How long a leftover process gets to end by itself.
    fn stop_grace(&self) -> Duration {
        leftovers::GRACE
    }

    /// Whether this system has these pipelines.
    fn supported(&self) -> bool;

    /// What setting up `gogid` would do, on `runtime` if given. Writes nothing.
    fn preview_setup(
        &self,
        gogid: &str,
        runtime: Option<&str>,
        answers: &Answers,
    ) -> Result<Preview<SetupPreview>, MacAppError>;

    /// Store the answers and set `gogid` up: only after the user confirmed. A
    /// `runtime` is written to the game first, as `--retarget` does.
    fn setup(
        &self,
        gogid: &str,
        runtime: Option<&str>,
        answers: &Answers,
        emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed>;

    /// Whether the catalogue runtime `id` is here and whole.
    fn runtime_here(&self, id: &str) -> Result<bool, MacAppError>;

    /// The Comet a game turned on would download first: its version and bytes.
    /// `None` when none is needed, offered, or its size can't be read.
    fn comet_download(&self) -> Option<(String, u64)>;

    /// Turn Comet on for `gogid` and install it: only after the user confirmed.
    fn comet(&self, gogid: &str, emit: &mut dyn FnMut(&ProgressEvent)) -> Result<(), Failed>;

    /// The `gogo` CLI a built game's launcher will run: never this app.
    fn gogo_cli(&self) -> Option<PathBuf>;

    /// Where a build's game files come from. Writes nothing.
    fn source(
        &self,
        session: Arc<dyn TokenProvider>,
        request: &source::Request,
    ) -> Result<Source, DepotError>;

    /// What a build would do. Writes nothing.
    fn preview_build(
        &self,
        request: &BuildRequest<'_>,
        answers: &Answers,
    ) -> Result<Preview<BuildPreview>, MacAppError>;

    /// Download a build's game files into the depot cache, until `cancel`.
    fn fetch(
        &self,
        session: Arc<dyn TokenProvider>,
        build: &Build,
        limit: Option<u64>,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(&DepotEvent),
    ) -> Result<(), DepotError>;

    /// Store the answers and build the game: only after the user confirmed, and
    /// with its files there.
    fn build(
        &self,
        session: Arc<dyn TokenProvider>,
        build: &Build,
        answers: &Answers,
        emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed>;

    /// Where free space is measured.
    fn data_root(&self) -> PathBuf;

    /// The snapshot backends, and `[snapshots] keep_auto`.
    fn snapshots(&self) -> (Backends, usize);
}

/// Run the set-up `work` on `runtime`, as `--retarget` does, but keep the game as
/// it was if it fails: set-up reads the runtime from the override file, so the key
/// is written first and put back after a failure. A running game is refused, since
/// set-up would change its prefix.
pub(in crate::core) fn on_runtime<T>(
    gogid: &str,
    runtime: &str,
    emit: &mut dyn FnMut(&ProgressEvent),
    work: impl FnOnce(&mut dyn FnMut(&ProgressEvent)) -> Result<T, MacAppError>,
) -> Result<T, MacAppError> {
    let dirs = gogo::macapp::launch::GameDirs::for_game(gogid)?;
    game::refuse_running(gogid, &dirs.root, &dirs.prefix)?;
    // A killed rebuild is undone before the override file is read and written, as
    // `--retarget` does: its undo could otherwise take the new key back.
    for message in rebuild::settle(gogid, false)? {
        emit(&ProgressEvent::Warn { message });
    }
    let before = compat::load_user_for(gogid, Os::Linux)?.entry.runtime;
    compat::set_user_keys_for(gogid, &[("runtime", Some(runtime))], Os::Linux)?;
    work(emit).inspect_err(|_| {
        let back = [("runtime", before.as_deref())];
        if let Err(e) = compat::set_user_keys_for(gogid, &back, Os::Linux) {
            tracing::warn!("the runtime was not put back: {}", errors::logged(&e));
        }
    })
}

/// Install Comet, then turn it on for `gogid`: a download that fails leaves the
/// game's settings as they were.
pub(in crate::core) fn enable_comet(
    gogid: &str,
    install: impl FnOnce() -> Result<(), MacAppError>,
) -> Result<(), Failed> {
    install().map_err(Failed::Comet)?;
    galaxy_switch::set_galaxy(gogid, Some(GalaxyMode::Comet))
        .map(drop)
        .map_err(Failed::Pipeline)
}

/// This machine's pipelines.
pub(crate) struct Core {
    /// `[snapshots] auto` and `keep_auto`.
    pub snapshots: bool,
    pub keep_auto: usize,
    /// `library.dir`.
    pub library: Option<PathBuf>,
    pub download_dir: PathBuf,
    pub free_space: Arc<dyn FreeSpace>,
}

/// `gogo` beside this program, else the first on `PATH`. One that is this program
/// under another name is passed over: a launcher would start the app.
pub(super) fn find_gogo(current_exe: Option<PathBuf>, path: Option<OsString>) -> Option<PathBuf> {
    let this = current_exe.as_ref().and_then(|exe| exe.canonicalize().ok());
    let beside = current_exe.and_then(|exe| Some(exe.parent()?.join("gogo")));
    let on_path = path
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("gogo"));
    beside.into_iter().chain(on_path).find(|p| {
        is_executable(p)
            && p.canonicalize()
                .is_ok_and(|real| Some(&real) != this.as_ref())
    })
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

fn no_updates() -> DepotError {
    DepotError::Library("these pipelines don't update".to_string())
}

fn signed_out() -> DepotError {
    DepotError::Library("the sign-in can't reach GOG's builds".to_string())
}

impl Pipelines for Core {
    fn supported(&self) -> bool {
        cfg!(target_os = "linux")
    }

    fn processes(&self) -> Arc<dyn Processes> {
        Arc::new(System)
    }

    fn preview_entry(
        &self,
        id: &str,
        version: Option<&str>,
        answers: &Answers,
    ) -> Result<Preview<EntryPreview>, MacAppError> {
        preview::entry_preview(id, version, answers, &Env::real()?)
    }

    fn install_entry(
        &self,
        preview: &EntryPreview,
        answers: &Answers,
        stop: &CancellationToken,
        committed: &mut dyn FnMut() -> bool,
        emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<bool, MacAppError> {
        preview::install_entry(preview, answers, &Env::real()?, stop, committed, emit)
    }

    fn update_plan(
        &self,
        session: Arc<dyn TokenProvider>,
        game: &Game,
        title: &str,
        build: Option<&str>,
    ) -> Result<Prepared, PrepareError> {
        let core = session.gog_warp_core().ok_or_else(signed_out)?;
        let wanted = Wanted {
            title,
            build,
            discard_stale: false,
        };
        Handle::current().block_on(update_fetch::prepare(
            &Gog(core),
            game,
            &wanted,
            &mut |note| tracing::info!("update: {}", errors::log_line(&note)),
        ))
    }

    fn update_check(
        &self,
        session: Arc<dyn TokenProvider>,
        game: &Game,
    ) -> Result<Option<Newer>, DepotError> {
        let core = session.gog_warp_core().ok_or_else(signed_out)?;
        Handle::current().block_on(update_fetch::check(&Gog(core), game))
    }

    fn auto_snapshots(&self) -> AutoOptions {
        AutoOptions {
            skip: !self.snapshots,
            keep_auto: self.keep_auto,
            backends: Backends::real(),
        }
    }

    fn update_run(&self, run: UpdateRun<'_>) -> Result<UpdateOutcome, AddError> {
        let UpdateRun {
            session,
            game,
            plan,
            limit,
            cancel,
            stop,
            fetched,
            progress,
            emit,
        } = run;
        let core = session
            .gog_warp_core()
            .ok_or_else(|| AddError::Depot(signed_out()))?;
        let product = plan.gogid.parse().unwrap_or(0);
        // As the card said: one is taken, or none is.
        let options = UpdateOptions {
            snapshots: AutoOptions {
                skip: !plan.autosnapshot,
                ..self.auto_snapshots()
            },
            ..UpdateOptions::default()
        };
        Handle::current().block_on(async {
            let context = if plan.keeping().is_empty() {
                Default::default()
            } else {
                let token = session
                    .bearer()
                    .await
                    .map_err(|e| AddError::Depot(DepotError::library(e)))?;
                update_fetch::dlc_context(&token, product).await?
            };
            let depot = update_fetch::depot_options(plan, context, limit, true);
            let fetch = async || {
                let (events, mut said) = mpsc::unbounded_channel();
                let run = depot::run(
                    core,
                    product,
                    &plan.title,
                    &depot,
                    &events,
                    cancel,
                    self.free_space.as_ref(),
                );
                tokio::pin!(run);
                // Never dropped early: a cancel goes through the token.
                loop {
                    tokio::select! {
                        ended = &mut run => {
                            ended.map(drop)?;
                            fetched();
                            return Ok(());
                        }
                        Some(event) = said.recv() => progress(&event),
                    }
                }
            };
            linux_update::update(game, plan, fetch, &options, emit, stop).await
        })
    }

    fn dlc_plan(
        &self,
        session: Arc<dyn TokenProvider>,
        ctx: &Arc<AppContext>,
        game: &Game,
        ask: &DlcAsk,
        opts: &PlanOptions,
    ) -> Result<Planned, PlanError> {
        let source = dc::Gog::new(session.as_ref(), ctx.http.clone());
        Handle::current().block_on(async {
            match ask {
                DlcAsk::Add(wanted) => dc::plan_add(&source, ctx, game, wanted, opts).await,
                DlcAsk::Remove(ids) => dc::plan_remove(&source, game, ids, opts).await,
                DlcAsk::Finish => dc::plan_finish(&source, ctx, game, opts).await,
            }
        })
    }

    fn dlc_depot_run(&self, run: DlcDepotRun<'_>) -> Result<Vec<String>, RunError> {
        let DlcDepotRun {
            session,
            ctx,
            game,
            planned,
            limit,
            cancel,
            fetched,
            progress,
            emit,
        } = run;
        let source = dc::Gog::new(session.as_ref(), ctx.http.clone());
        let run = dc::DepotRun {
            snapshots: self.auto_snapshots(),
            limit,
            disk_check: ctx.disk_check,
            free_space: self.free_space.as_ref(),
            cancel,
            // A cancel goes through the token: files being laid are never stopped.
            stop: &|| false,
            fetched,
            progress,
        };
        Handle::current().block_on(async {
            match planned {
                Planned::DepotAdd(add) => dc::run_depot_add(&source, game, add, run, emit)
                    .await
                    .map(|done| done.warnings),
                Planned::DepotRemove(remove) => {
                    dc::run_depot_remove(&source, game, remove, run, emit)
                        .await
                        .map(|done| done.warnings)
                }
                _ => Err(RunError::Depot(no_dlc())),
            }
        })
    }

    fn dlc_installers(
        &self,
        ctx: &Arc<AppContext>,
        scope: &JobScope,
        add: &dc::InstallerAdd,
        progress: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<Vec<InstallerDlc>, dc::InstallersError> {
        let mut events = scope.subscribe();
        Handle::current().block_on(async {
            let download = dc::download_installers(ctx, scope, add);
            tokio::pin!(download);
            // Never dropped early: a cancel goes through the scope.
            loop {
                tokio::select! {
                    ended = &mut download => return ended,
                    event = events.recv() => match event {
                        Ok(event) => progress(&event),
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => return (&mut download).await,
                    },
                }
            }
        })
    }

    fn dlc_installer_add(
        &self,
        add: &dc::InstallerAdd,
        installers: Vec<InstallerDlc>,
        run: DlcInstallerRun<'_>,
    ) -> Result<Vec<String>, AddError> {
        let (gogid, dirs) = (run.game.gogid.clone(), run.game.dirs.clone());
        let mut runner =
            |emit: &mut dyn FnMut(&ProgressEvent)| setup::game_runner(&gogid, &dirs, emit);
        let change = dc::InstallerRun {
            snapshots: self.auto_snapshots(),
            runner: &mut runner,
            stop: run.stop,
            starting: run.starting,
        };
        dc::run_installers(run.game, add, installers, change, run.emit).map(|done| done.warnings)
    }

    fn dlc_installer_remove(
        &self,
        remove: &dc::InstallerRemove,
        run: DlcInstallerRun<'_>,
    ) -> Result<Vec<String>, AddError> {
        let (gogid, dirs) = (run.game.gogid.clone(), run.game.dirs.clone());
        let mut runner =
            |emit: &mut dyn FnMut(&ProgressEvent)| setup::game_runner(&gogid, &dirs, emit);
        let change = dc::InstallerRun {
            snapshots: self.auto_snapshots(),
            runner: &mut runner,
            stop: run.stop,
            starting: run.starting,
        };
        dc::run_uninstallers(run.game, remove, change, run.emit).map(|done| done.warnings)
    }

    fn dlc_recover(
        &self,
        game: &mut Game,
        emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<Option<Direction>, AddError> {
        dc::finish_recover(game, emit)
    }

    fn preview_setup(
        &self,
        gogid: &str,
        runtime: Option<&str>,
        answers: &Answers,
    ) -> Result<Preview<SetupPreview>, MacAppError> {
        preview::setup_on(gogid, runtime, answers, &Env::real()?)
    }

    fn setup(
        &self,
        gogid: &str,
        runtime: Option<&str>,
        answers: &Answers,
        emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed> {
        let (snapshots, keep_auto) = (self.snapshots, self.keep_auto);
        let run = |emit: &mut dyn FnMut(&ProgressEvent)| {
            answers.store(&Config::path())?;
            // The only question left is setup's own about Galaxy.
            let known = answers.clone();
            let replay = move |spec: &PromptSpec| known.replay(spec);
            setup::setup(
                gogid,
                &SetupOptions {
                    refresh: false,
                    prompt: Some(&replay),
                    runtime_snapshot: Some(AutoOptions {
                        skip: !snapshots,
                        keep_auto,
                        ..AutoOptions::default()
                    }),
                    rebuilding: false,
                },
                emit,
            )
        };
        let outcome = match runtime {
            Some(runtime) => on_runtime(gogid, runtime, emit, run),
            None => run(emit),
        }
        .map_err(Failed::Pipeline)?;
        if outcome.galaxy_asked_on && answers.install_comet == Some(true) {
            let env = Env::real().map_err(Failed::Comet)?;
            preview::install_comet(&env, emit).map_err(Failed::Comet)?;
        }
        Ok(())
    }

    fn runtime_here(&self, id: &str) -> Result<bool, MacAppError> {
        let reference = ProtonRef::parse(id).map_err(MacAppError::Proton)?;
        Ok(setup::find_proton(&reference)?
            .is_some_and(|build| setup::changed_managed(&reference, &build.dir).is_none()))
    }

    fn comet_download(&self) -> Option<(String, u64)> {
        let env = Env::real().ok()?;
        let mode = comet::mode_at(&env.config).ok()?;
        if !galaxy_switch::offer_applies(&env.host, &mode) {
            return None;
        }
        let entry = catalog::find(catalog::COMET)?;
        // As the CLI: a size that can't be read means no offer.
        let size = lutris::block_on_detached(catalog::probe(entry, None, &env.http, &env.api))
            .ok()?
            .size;
        let version = setup::pinned_version(catalog::COMET).unwrap_or_default();
        Some((version.to_string(), size))
    }

    fn comet(&self, gogid: &str, emit: &mut dyn FnMut(&ProgressEvent)) -> Result<(), Failed> {
        let env = Env::real().map_err(Failed::Comet)?;
        enable_comet(gogid, || preview::install_comet(&env, emit))
    }

    fn gogo_cli(&self) -> Option<PathBuf> {
        find_gogo(std::env::current_exe().ok(), std::env::var_os("PATH"))
    }

    fn source(
        &self,
        session: Arc<dyn TokenProvider>,
        request: &source::Request,
    ) -> Result<Source, DepotError> {
        let core = session.gog_warp_core().ok_or_else(signed_out)?;
        Handle::current().block_on(source::resolve(core, request))
    }

    fn preview_build(
        &self,
        request: &BuildRequest<'_>,
        answers: &Answers,
    ) -> Result<Preview<BuildPreview>, MacAppError> {
        preview::build(request, answers, &Env::real()?)
    }

    fn fetch(
        &self,
        session: Arc<dyn TokenProvider>,
        build: &Build,
        limit: Option<u64>,
        cancel: &CancellationToken,
        progress: &mut dyn FnMut(&DepotEvent),
    ) -> Result<(), DepotError> {
        let core = session.gog_warp_core().ok_or_else(signed_out)?;
        let mut options = build.source.options.clone();
        options.limit = limit;
        let (events, mut said) = mpsc::unbounded_channel();
        Handle::current().block_on(async {
            let title = build.product.to_string();
            let run = depot::run(
                core,
                build.product,
                &title,
                &options,
                &events,
                cancel,
                self.free_space.as_ref(),
            );
            tokio::pin!(run);
            // Never dropped early: a cancel goes through the token.
            loop {
                tokio::select! {
                    ended = &mut run => return ended.map(drop),
                    Some(event) = said.recv() => progress(&event),
                }
            }
        })
    }

    fn build(
        &self,
        session: Arc<dyn TokenProvider>,
        build: &Build,
        answers: &Answers,
        emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed> {
        // Said in the app's words; core refuses it too.
        let gogid = build.product.to_string();
        let dirs = gogo::macapp::launch::GameDirs::for_game(&gogid).map_err(Failed::Pipeline)?;
        game::refuse_running(&gogid, &dirs.root, &dirs.prefix).map_err(Failed::Running)?;
        answers.store(&Config::path()).map_err(Failed::Pipeline)?;
        let (installer, game_tree, depot_content) = match &build.source.files {
            Files::Installer(exe) => (Some(exe.clone()), None, None),
            _ => {
                let core = session
                    .gog_warp_core()
                    .ok_or_else(|| Failed::Files(signed_out()))?;
                let tree =
                    gogo::gog::lane::find_game_tree(&build.source.root).ok_or_else(|| {
                        Failed::Files(DepotError::Library(
                            "the depot cache holds no game".to_string(),
                        ))
                    })?;
                let content = Handle::current()
                    .block_on(source::content(core, &build.source, build.product, &tree))
                    .map_err(Failed::Files)?;
                (None, Some(tree), Some(content))
            }
        };
        let library = match &self.library {
            Some(dir) => {
                Library::resolve(dir, Some(&self.download_dir)).map_err(Failed::Pipeline)?
            }
            None => None,
        };
        let snapshots = if self.snapshots {
            SnapshotOptions::on(Backends::real())
        } else {
            SnapshotOptions::off("[snapshots] auto = false")
        };
        let options = LinuxAppOptions {
            installer,
            game_tree,
            runtime: build.runtime.clone(),
            renderer: build.renderer,
            gogo_path: Some(build.gogo.clone()),
            library,
            depot_content,
            snapshots: SnapshotOptions {
                keep_auto: self.keep_auto,
                ..snapshots
            },
            ..LinuxAppOptions::default()
        };
        let known = answers.clone();
        let replay = move |spec: &PromptSpec| known.replay(spec);
        let plan = build::plan(&options, Some(&replay), emit).map_err(Failed::Pipeline)?;
        let built = build::execute(&plan, Some(&replay), emit).map_err(Failed::Pipeline)?;
        if built.setup.galaxy_asked_on && answers.install_comet == Some(true) {
            let env = Env::real().map_err(Failed::Comet)?;
            preview::install_comet(&env, emit).map_err(Failed::Comet)?;
        }
        Ok(())
    }

    fn data_root(&self) -> PathBuf {
        gogo::state::data_root()
    }

    fn snapshots(&self) -> (Backends, usize) {
        (Backends::real(), self.keep_auto)
    }
}

/// For the tests of everything else: no pipeline to run.
#[cfg(test)]
pub(crate) struct NoPipelines;

#[cfg(test)]
impl Pipelines for NoPipelines {
    fn supported(&self) -> bool {
        false
    }

    fn preview_setup(
        &self,
        _: &str,
        _: Option<&str>,
        _: &Answers,
    ) -> Result<Preview<SetupPreview>, MacAppError> {
        unreachable!("not supported")
    }

    fn setup(
        &self,
        _: &str,
        _: Option<&str>,
        _: &Answers,
        _: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed> {
        unreachable!("not supported")
    }

    fn runtime_here(&self, _: &str) -> Result<bool, MacAppError> {
        unreachable!("not supported")
    }

    fn comet_download(&self) -> Option<(String, u64)> {
        unreachable!("not supported")
    }

    fn comet(&self, _: &str, _: &mut dyn FnMut(&ProgressEvent)) -> Result<(), Failed> {
        unreachable!("not supported")
    }

    fn gogo_cli(&self) -> Option<PathBuf> {
        unreachable!("not supported")
    }

    fn source(&self, _: Arc<dyn TokenProvider>, _: &source::Request) -> Result<Source, DepotError> {
        unreachable!("not supported")
    }

    fn preview_build(
        &self,
        _: &BuildRequest<'_>,
        _: &Answers,
    ) -> Result<Preview<BuildPreview>, MacAppError> {
        unreachable!("not supported")
    }

    fn fetch(
        &self,
        _: Arc<dyn TokenProvider>,
        _: &Build,
        _: Option<u64>,
        _: &CancellationToken,
        _: &mut dyn FnMut(&DepotEvent),
    ) -> Result<(), DepotError> {
        unreachable!("not supported")
    }

    fn build(
        &self,
        _: Arc<dyn TokenProvider>,
        _: &Build,
        _: &Answers,
        _: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed> {
        unreachable!("not supported")
    }

    fn data_root(&self) -> PathBuf {
        unreachable!("not supported")
    }

    fn snapshots(&self) -> (Backends, usize) {
        unreachable!("not supported")
    }
}
