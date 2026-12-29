//! `game.play` and `exe.run` (design 26 §4.3, §4.5): the game's own launcher, started
//! as its menu entry starts it, and apart from the app, so closing the app leaves the
//! game running.
//!
//! The launcher does the rest: set-up that is due, its own refusals and, for a normal
//! launch, its dialog about a game that ended early. The app says when a launcher ends
//! with an error before the game ran, as it may have had no dialog to show or died
//! before it could. A launcher from version 19 says that the game ran by creating the
//! file the app names in its environment; with an older one, or no runtime dir to put
//! the file in, the app goes by whether the launcher had registered. An error exit
//! after the game ran is not said: many games end so on a normal quit. A one-off has
//! no dialog, so the app says when one ends with an error.
//!
//! On a Mac the launcher is the one inside the game's `.app`, for `game.play` alone. Its
//! alert about a start it refused is the only message: it says when that was shown, and
//! the app then says nothing.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use gogo::linuxapp::{dlc, exes, galaxy, game, launcher, rollback};
use gogo::macapp::launch::{self as mac, GameDirs, GameState};
use gogo::macapp::moved::{self, Located};
use gogo::macapp::{bundle, doctor, rebuild};
use gogo_contract::Value;
use gogo_gui_model::{Call, ErrorView};
use tokio::runtime::Handle;

use super::actions::{self, Actions};
use super::engine::Engine;
use super::errors;
use super::install::Installs;

#[cfg(all(test, target_os = "macos"))]
pub(super) mod mac_tests;
#[cfg(all(test, target_os = "linux"))]
mod tests;

/// A game here is a Mac app, not a Linux set-up.
const MAC: bool = cfg!(target_os = "macos");

/// Starts a game's launcher, behind a trait so that tests start nothing.
pub(crate) trait Launcher: Send + Sync {
    /// `started`, when there is one, is where the launcher says the game ran.
    fn start(
        &self,
        program: &Path,
        args: &[OsString],
        started: Option<&Path>,
    ) -> std::io::Result<Box<dyn Started>>;
}

/// A launcher that was started.
pub(crate) trait Started: Send {
    fn pid(&self) -> u32;
    /// How it ended, once it has.
    fn ended(&mut self) -> Option<Ended>;
}

/// How a launcher ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    Well,
    /// With a code that says something went wrong.
    Failed,
    /// By a signal: someone closed or stopped it, which is no error.
    Signalled,
    /// It could not be told how: logged, and not said as a failure.
    Unknown,
}

impl Ended {
    /// `code` is `None` for a process a signal killed. `launch.sh` traps HUP, INT and
    /// TERM and exits with 128 plus the signal's number, as a shell does for a KILL.
    fn of(code: Option<i32>) -> Ended {
        match code {
            Some(0) => Ended::Well,
            None | Some(129 | 130 | 137 | 143) => Ended::Signalled,
            Some(_) => Ended::Failed,
        }
    }
}

pub(crate) struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn start(
        &self,
        program: &Path,
        args: &[OsString],
        started: Option<&Path>,
    ) -> std::io::Result<Box<dyn Started>> {
        let inherited = std::env::vars_os().map(|(name, _)| name);
        let mut command = command(program, args, inherited);
        if let Some(started) = started {
            command.env(launcher::STARTED_ENV, started);
        }
        Ok(Box::new(command.spawn()?))
    }
}

/// The launcher's command. It inherits the app's environment, which is the user's
/// session (the display, `HOME`, `PATH`, `XDG_*`, `GOGO_HOME` and so on), as from the
/// menu entry, but for what is the app's own: its `GOGO_GUI_*` settings, and
/// `LD_LIBRARY_PATH`, with which a packaged or development build finds the app's
/// libraries, not the game's.
fn command(
    program: &Path,
    args: &[OsString],
    inherited: impl Iterator<Item = OsString>,
) -> Command {
    let mut command = Command::new(program);
    // No pipe the app could close under it.
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("LD_LIBRARY_PATH")
        // Only the app asks for the mark, and only where it will look.
        .env_remove(launcher::STARTED_ENV);
    for name in inherited {
        if name.to_string_lossy().starts_with("GOGO_GUI_") {
            command.env_remove(name);
        }
    }
    // A group of its own: a signal to the app's terminal doesn't end the game.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
}

impl Started for Child {
    fn pid(&self) -> u32 {
        self.id()
    }

    fn ended(&mut self) -> Option<Ended> {
        match self.try_wait() {
            Ok(status) => status.map(|s| Ended::of(s.code())),
            Err(_) => Some(Ended::Unknown),
        }
    }
}

/// How often a launcher is looked at before it has registered, and after.
const STARTING: Duration = Duration::from_millis(200);
const RUNNING: Duration = Duration::from_secs(1);

type Changed = dyn Fn(u64) + Send + Sync;
type Failed = dyn Fn(ErrorView) + Send + Sync;

pub(crate) struct Player {
    engine: Arc<Engine>,
    runtime: Handle,
    installs: Arc<Installs>,
    actions: Arc<Actions>,
    changed: Box<Changed>,
    failed: Box<Failed>,
}

impl Player {
    pub(super) fn new(
        engine: Arc<Engine>,
        runtime: Handle,
        installs: Arc<Installs>,
        actions: Arc<Actions>,
        changed: impl Fn(u64) + Send + Sync + 'static,
        failed: impl Fn(ErrorView) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Player {
            engine,
            runtime,
            installs,
            actions,
            changed: Box::new(changed),
            failed: Box::new(failed),
        })
    }

    /// `game.play` and `exe.run`: returns at once.
    pub(super) fn run(self: &Arc<Self>, call: &Call) -> Result<(), ErrorView> {
        let unknown = |what| ErrorView::usage("This action can't run", what);
        let id = call
            .text("id")
            .and_then(|id| id.parse::<u64>().ok())
            .ok_or_else(|| unknown("the game is unknown"))?;
        let number = |name| match call.arg(name) {
            Some(Value::Num(n)) => Some(*n as u64),
            _ => None,
        };
        let exe = if call.name() == "exe.run" {
            Some(number("n").ok_or_else(|| unknown("the program is unknown"))?)
        } else {
            number("exe")
        };
        // The Mac's launcher runs the game's own program only.
        if !cfg!(target_os = "linux") && (!MAC || exe.is_some()) {
            return Err(errors::unavailable());
        }
        // Marked before the jobs are looked at, on the thread that queues them: from
        // here on none is queued for this game, and none that waits begins.
        if !self.engine.begin_start(id) {
            return Err(ErrorView::usage(
                "The game is already starting",
                "Wait for it to show.",
            ));
        }
        if self.installs.live(id) || self.actions.working_on(id) {
            self.engine.end_start(id);
            return Err(ErrorView::usage(
                "The game is busy",
                "Start it once the queue has finished with it.",
            ));
        }
        let player = Arc::clone(self);
        self.runtime
            .spawn(async move { player.start(id, exe).await });
        Ok(())
    }

    async fn start(self: Arc<Self>, id: u64, exe: Option<u64>) {
        let started = self.check_and_start(id, exe).await;
        let (mut child, root, signs) = match started {
            Ok(started) => started,
            Err(error) => {
                self.engine.end_start(id);
                return (self.failed)(error);
            }
        };
        // The launcher registers itself once its checks and set-up are done; until
        // then only this knows the game is on its way.
        let mut registered = false;
        let ended = loop {
            if let Some(ended) = child.ended() {
                break ended;
            }
            if !registered && has_registered(&root, child.pid()) {
                registered = true;
                self.started(id);
            }
            tokio::time::sleep(if registered { RUNNING } else { STARTING }).await;
        };
        if !registered {
            self.engine.end_start(id);
        }
        // Read once the launcher has ended: it wrote the mark before it exited.
        let ran = signs.mark.as_deref().map(take);
        let told = signs.told(child.pid());
        (self.changed)(id);
        if ended == Ended::Unknown {
            tracing::warn!("could not tell how the launcher of game {id} ended");
            return;
        }
        if ended != Ended::Failed {
            return;
        }
        if exe.is_some() {
            tracing::warn!("a one-off run of game {id} ended with an error");
            (self.failed)(ErrorView::failed(
                "The program ended with an error",
                "The game's logs say why.",
            ));
        } else if ran.map_or(!registered, |ran| !ran) && told {
            tracing::warn!("the launcher of game {id} refused to start it and said why");
        } else if ran.map_or(!registered, |ran| !ran) {
            // Many games end with an error code on a normal quit, so only a launcher
            // that failed before the game ran is said: by its mark when it makes one,
            // else (an older launcher) before it registered. What it did not refuse is
            // its own dialog's to tell.
            tracing::warn!("the launcher of game {id} ended with an error before the game ran");
            (self.failed)(ErrorView::failed(
                "The game did not start",
                "The game's logs say why.",
            ));
        }
    }

    fn started(&self, id: u64) {
        self.engine.end_start(id);
        (self.changed)(id);
    }

    async fn check_and_start(
        &self,
        id: u64,
        exe: Option<u64>,
    ) -> Result<(Box<dyn Started>, PathBuf, Signs), ErrorView> {
        actions::built_for(&self.engine, id, !MAC).await?;
        let launcher = self.engine.launcher();
        tokio::task::spawn_blocking(move || {
            let (program, args, root) = if MAC { mac_ready(id)? } else { ready(id, exe)? };
            // A one-off is said on any error, so it needs no mark.
            let above = runtime_boundary();
            let mark = if MAC {
                mac_mark(&program, &std::env::temp_dir(), id, above.as_deref())
            } else if exe.is_none() {
                let runtime = std::env::var_os("XDG_RUNTIME_DIR");
                started_mark(&root, runtime, id, above.as_deref())
            } else {
                None
            };
            let signs = Signs {
                log: (MAC && mark.is_none()).then(|| LogEnd::of(id)),
                mark,
            };
            let child = launcher
                .start(&program, &args, signs.mark.as_deref())
                .map_err(|e| {
                    tracing::warn!("the launcher did not start: {}", e.kind());
                    ErrorView::failed("The game could not be started", "Run its setup again.")
                })?;
            Ok((child, root, signs))
        })
        .await
        .unwrap_or_else(|_| {
            Err(ErrorView::failed(
                "The game could not be started",
                "It stopped.",
            ))
        })
    }
}

fn has_registered(root: &Path, pid: u32) -> bool {
    if MAC {
        doctor::registered(root, pid)
    } else {
        game::registered(root, pid)
    }
}

/// What a launcher leaves to say how its start went, to read once it has ended.
struct Signs {
    /// Where it says that the game ran.
    mark: Option<PathBuf>,
    /// A Mac launcher that isn't asked for a mark: its log, for its alerts.
    log: Option<LogEnd>,
}

impl Signs {
    /// Did the launcher `pid` tell the user itself why the game did not start? Linux's
    /// does not say.
    fn told(&self, pid: u32) -> bool {
        match (&self.mark, &self.log) {
            (Some(mark), _) if MAC => {
                let mut told = mark.clone().into_os_string();
                told.push(mac::TOLD_SUFFIX);
                take(Path::new(&told))
            }
            (None, Some(log)) => log.has_alert(pid),
            _ => false,
        }
    }
}

/// A game's `launch.log` and its length before a launcher started.
struct LogEnd {
    log: PathBuf,
    end: usize,
}

impl LogEnd {
    fn of(id: u64) -> LogEnd {
        // As the launcher finds it.
        let dir = std::env::var_os("GOGO_LOG_DIR")
            .filter(|dir| !dir.is_empty())
            .map_or_else(
                || gogo::state::logs_root().join(id.to_string()),
                PathBuf::from,
            );
        let log = dir.join("launch.log");
        let end = log.metadata().map_or(0, |m| m.len() as usize);
        LogEnd { log, end }
    }

    /// Did the launcher `pid` come to an alert since? It logs one before it shows it, so
    /// this can't tell one that could not be shown, unless the launcher said that too.
    fn has_alert(&self, pid: u32) -> bool {
        let log = std::fs::read(&self.log).unwrap_or_default();
        let new = String::from_utf8_lossy(log.get(self.end..).unwrap_or_default());
        new.contains(&format!(" [{pid}] dialog: "))
            && !new.contains(&format!(" [{pid}] the dialog could not be shown"))
    }
}

/// Was `mark` [`made`]? It is removed.
fn take(mark: &Path) -> bool {
    let made = made(mark);
    let _ = std::fs::remove_file(mark);
    made
}

/// [`started_mark`] for the launcher `program` of a Mac app, in the user's own temp dir:
/// a Mac has no runtime dir.
fn mac_mark(program: &Path, temp: &Path, id: u64, above: Option<&Path>) -> Option<PathBuf> {
    // It is under /var, a link; the checks want the real path.
    let temp = temp.canonicalize().ok()?;
    mark_in(program, mac::STARTED_SINCE, Some(temp.into()), id, above)
}

/// Where a launcher of this version says the game ran: a file of its own in the
/// session's runtime dir, which a launcher before [`launcher::STARTED_SINCE`], or no
/// runtime dir, leaves out (the app then goes by registration). Nothing stale is left
/// there: the file is gone before the launcher starts, and again once it has ended.
fn started_mark(
    root: &Path,
    runtime: Option<OsString>,
    id: u64,
    above: Option<&Path>,
) -> Option<PathBuf> {
    let script = root.join(game::LAUNCH_SH);
    mark_in(&script, launcher::STARTED_SINCE, runtime, id, above)
}

/// [`started_mark`] for the launcher `script`, which honours it from version `since`.
fn mark_in(
    script: &Path,
    since: u32,
    runtime: Option<OsString>,
    id: u64,
    above: Option<&Path>,
) -> Option<PathBuf> {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let script = std::fs::read_to_string(script).ok()?;
    let version: u32 = launcher::version_of(&script)?.parse().ok()?;
    if version < since {
        return None;
    }
    // A runtime dir that is a real dir of this user nobody else can enter, and a
    // dir of ours in it made the same way: anything else, and the app goes without,
    // for a file in a shared dir could be a link someone planted for the launcher.
    let dir = runtime_subdir(runtime.as_deref(), above).ok()?;
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mark = dir.join(format!("started-{id}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_file(&mark);
    Some(mark)
}

/// The runtime dir's dir of the app's, as [`galaxy::private_runtime_subdir`] makes it.
#[cfg(not(test))]
fn runtime_subdir(
    runtime: Option<&std::ffi::OsStr>,
    _above: Option<&Path>,
) -> Result<PathBuf, String> {
    galaxy::private_runtime_subdir(runtime, "gogo-gui")
}

/// In a test, the walk of the runtime dir's ancestors stops at `above`: the scratch
/// home has the machine's own dirs above it.
#[cfg(test)]
fn runtime_subdir(
    runtime: Option<&std::ffi::OsStr>,
    above: Option<&Path>,
) -> Result<PathBuf, String> {
    galaxy::private_runtime_subdir_above(runtime, "gogo-gui", above)
}

/// Where that walk stops: nowhere, but in a test, which runs in a scratch home.
#[cfg(not(test))]
fn runtime_boundary() -> Option<PathBuf> {
    None
}

#[cfg(test)]
fn runtime_boundary() -> Option<PathBuf> {
    std::env::var_os("GOGO_HOME").and_then(|home| Path::new(&home).parent().map(Path::to_path_buf))
}

/// Did the launcher make the file: a regular file, not a link to one?
fn made(mark: &Path) -> bool {
    std::fs::symlink_metadata(mark).is_ok_and(|m| m.is_file())
}

/// The program to start, its arguments and the game's dir; or why it must not start.
fn ready(id: u64, exe: Option<u64>) -> Result<(PathBuf, Vec<OsString>, PathBuf), ErrorView> {
    let gogid = id.to_string();
    let no_setup = || ErrorView::usage("The game is not set up", "Run its setup first.");
    let dirs = GameDirs::for_game(&gogid).map_err(|_| no_setup())?;
    let launch_sh = dirs.root.join(game::LAUNCH_SH);
    if !launch_sh.is_file() || !dirs.launch_conf.is_file() {
        return Err(no_setup());
    }
    if dlc::journal_exists(&dirs.root) {
        if gogo::gog::lay::read_journal(&dirs.root)
            .ok()
            .flatten()
            .is_some_and(|j| j.is_update())
        {
            return Err(ErrorView::usage(
                "An update stopped part way",
                "Finish or undo it from the game's page.",
            ));
        }
        return Err(ErrorView::usage(
            "A DLC change stopped part way",
            "Finish or abandon it on the game's DLC tab first.",
        ));
    }
    if rollback::pending(&gogid) {
        return Err(ErrorView::usage(
            "A rollback stopped part way",
            "Finish it from the game's snapshots first.",
        ));
    }
    game::refuse_running(&gogid, &dirs.root, &dirs.prefix).map_err(|e| {
        tracing::debug!("{}", errors::logged(&e));
        ErrorView::usage("The game is running", "Quit it first.")
    })?;
    let Some(n) = exe else {
        return Ok((launch_sh, Vec::new(), dirs.root));
    };
    let plan = exes::plan_run(&gogid, &n.to_string(), &[]).map_err(|e| {
        tracing::warn!("{}", errors::logged(&e));
        ErrorView::usage(
            "That program can't be run",
            "It is not in the game's files, or the game has changed.",
        )
    })?;
    let args = plan.argv();
    Ok((plan.launch_sh, args, dirs.root))
}

/// [`ready`] for a game that is a Mac app: the launcher inside the bundle gogo recorded,
/// or inside the same one in an Applications folder, which is then recorded.
fn mac_ready(id: u64) -> Result<(PathBuf, Vec<OsString>, PathBuf), ErrorView> {
    let gogid = id.to_string();
    // A stopped rebuild may have left the app under a hidden name; a running one has it
    // there for a moment.
    let stopped = || {
        rebuild::unsettled(&gogid).then(|| {
            ErrorView::usage(
                "A rebuild of this game isn't done",
                format!(
                    "If none is running, run `gogo mac-app setup {gogid}`, then start the game \
                     again."
                ),
            )
        })
    };
    let no_setup = || {
        stopped()
            .unwrap_or_else(|| ErrorView::usage("The game is not set up", "Run its setup first."))
    };
    let not_found = || {
        stopped().unwrap_or_else(|| {
            ErrorView::usage(
                "The game's app was not found",
                "Put it in Applications or back where it was, or build it again.",
            )
        })
    };
    let dirs = GameDirs::for_game(&gogid).map_err(|_| no_setup())?;
    let state = GameState::load(&dirs.state_toml)
        .ok()
        .flatten()
        .ok_or_else(no_setup)?;
    let app = match moved::locate(&state.bundle, &gogid) {
        Located::At(app) => app,
        Located::Twice(one, other) => {
            let shown = |app: PathBuf| errors::path(&app.display().to_string());
            return Err(ErrorView::usage(
                "The game's app is in two places",
                format!(
                    "It is at {} and at {}. Remove the one you don't use, or choose one with \
                     `gogo mac-app setup {gogid} --bundle <path>`.",
                    shown(one),
                    shown(other)
                ),
            ));
        }
        Located::Nowhere => return Err(not_found()),
    };
    let program = bundle::launcher_of(&app, &gogid).ok_or_else(not_found)?;
    if doctor::live_launcher(&dirs.root).is_some() || !doctor::prefix_procs(&dirs.prefix).is_empty()
    {
        return Err(ErrorView::usage("The game is running", "Quit it first."));
    }
    // It was moved. The game starts without this too: it is looked for again then.
    if app != state.bundle
        && let Err(e) = moved::record(&gogid, &state.bundle, &app)
    {
        tracing::warn!("a moved app was not recorded: {}", errors::logged(&e));
    }
    Ok((program, Vec::new(), dirs.root))
}
