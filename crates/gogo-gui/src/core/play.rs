//! `game.play` and `exe.run` (design 26 §4.3, §4.5): the game's own launcher, started
//! as its menu entry starts it, and apart from the app, so closing the app leaves the
//! game running.
//!
//! The launcher does the rest: set-up that is due, its own refusals and, for a normal
//! launch, its dialog about a game that ended early. A one-off has no dialog, so the
//! app says when one ends with an error.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gogo::linuxapp::{dlc, exes, game, rollback};
use gogo::macapp::launch::GameDirs;
use gogo_contract::Value;
use gogo_gui_model::{Call, ErrorView};
use tokio::runtime::Handle;

use super::actions::{self, Actions};
use super::engine::Engine;
use super::install::Installs;
use super::{errors, lock};

#[cfg(all(test, target_os = "linux"))]
mod tests;

/// Starts a game's launcher, behind a trait so that tests start nothing.
pub(crate) trait Launcher: Send + Sync {
    fn start(&self, program: &Path, args: &[OsString]) -> std::io::Result<Box<dyn Started>>;
}

/// A launcher that was started.
pub(crate) trait Started: Send {
    fn pid(&self) -> u32;
    /// Once it has ended, whether it succeeded.
    fn ended(&mut self) -> Option<bool>;
}

pub(crate) struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn start(&self, program: &Path, args: &[OsString]) -> std::io::Result<Box<dyn Started>> {
        let mut command = Command::new(program);
        // No pipe the app could close under it.
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // A group of its own: a signal to the app's terminal doesn't end the game.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        Ok(Box::new(command.spawn()?))
    }
}

impl Started for Child {
    fn pid(&self) -> u32 {
        self.id()
    }

    fn ended(&mut self) -> Option<bool> {
        match self.try_wait() {
            Ok(status) => status.map(|s| s.success()),
            Err(_) => Some(false),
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
    /// Games asked to start whose launcher hasn't registered yet.
    starting: Mutex<HashSet<u64>>,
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
            starting: Mutex::default(),
            changed: Box::new(changed),
            failed: Box::new(failed),
        })
    }

    /// `game.play` and `exe.run`: returns at once.
    pub(super) fn run(self: &Arc<Self>, call: &Call) -> Result<(), ErrorView> {
        if !cfg!(target_os = "linux") {
            return Err(errors::unavailable());
        }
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
        if !lock(&self.starting).insert(id) {
            return Err(ErrorView::usage(
                "The game is already starting",
                "Wait for it to show.",
            ));
        }
        let player = Arc::clone(self);
        self.runtime
            .spawn(async move { player.start(id, exe).await });
        Ok(())
    }

    async fn start(self: Arc<Self>, id: u64, exe: Option<u64>) {
        let started = self.check_and_start(id, exe).await;
        let (mut child, root) = match started {
            Ok(started) => started,
            Err(error) => {
                lock(&self.starting).remove(&id);
                return (self.failed)(error);
            }
        };
        // The launcher registers itself once its checks and set-up are done; until
        // then only this knows the game is on its way.
        let record = root.join(".launchers").join(child.pid().to_string());
        let mut registered = false;
        let succeeded = loop {
            if let Some(succeeded) = child.ended() {
                break succeeded;
            }
            if !registered && record.exists() {
                registered = true;
                self.started(id);
            }
            tokio::time::sleep(if registered { RUNNING } else { STARTING }).await;
        };
        if !registered {
            lock(&self.starting).remove(&id);
        }
        (self.changed)(id);
        if exe.is_some() && !succeeded {
            (self.failed)(ErrorView::failed(
                "The program ended with an error",
                "The game's logs say why.",
            ));
        }
    }

    fn started(&self, id: u64) {
        lock(&self.starting).remove(&id);
        (self.changed)(id);
    }

    async fn check_and_start(
        &self,
        id: u64,
        exe: Option<u64>,
    ) -> Result<(Box<dyn Started>, PathBuf), ErrorView> {
        actions::built(&self.engine, id).await?;
        if self.installs.live(id) || self.actions.working_on(id) {
            return Err(ErrorView::usage(
                "The game is busy",
                "Start it once the queue has finished with it.",
            ));
        }
        let launcher = self.engine.launcher();
        tokio::task::spawn_blocking(move || {
            let (program, args, root) = ready(id, exe)?;
            let child = launcher.start(&program, &args).map_err(|e| {
                tracing::warn!("the launcher did not start: {}", e.kind());
                ErrorView::failed("The game could not be started", "Run its setup again.")
            })?;
            Ok((child, root))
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
        return Err(ErrorView::usage(
            "A DLC change stopped part way",
            "Finish or undo it with `gogo linux-app dlc` first.",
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
