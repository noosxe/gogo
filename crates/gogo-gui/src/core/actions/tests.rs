//! The actions over the real core, on a made-up home: as `core::local_tests`, each
//! test runs its body in a child process of its own.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use std::sync::Arc;

use gogo::app::AppContext;
use gogo::auth::TokenProvider;
use gogo::config::{ProtonDir, UmuMode};
use gogo::engine::events::ProgressEvent;
use gogo::engine::job::JobScope;
use gogo::gog::depot::{DepotError, DepotEvent};
use gogo::gog::lay::Direction;
use gogo::linuxapp::dlc::{AddError, Game};
use gogo::linuxapp::dlc_change::{self as dc, PlanError, PlanOptions, Planned, RunError};
use gogo::linuxapp::dlc_installer::InstallerDlc;
use gogo::linuxapp::envargs;
use gogo::linuxapp::leftovers::{Leftover, Processes};
use gogo::linuxapp::preview::{
    Answers, Ask, BuildPreview, BuildRequest, Download, EntryPreview, Item, Preview, Question,
    SetupPreview, Tools,
};
use gogo::linuxapp::proton::{SteamKind, SteamRoot};
use gogo::linuxapp::rebuild;
use gogo::linuxapp::rollback::{self, RbStep, RollbackOptions};
use gogo::linuxapp::snapshots::{self, Backends};
use gogo::linuxapp::source::{self, Source};
use gogo::linuxapp::update::{self as linux_update, UpdateOptions, UpdateOutcome};
use gogo::linuxapp::update_fetch::{self, MadeUp, Newer, PrepareError, Prepared, Wanted};
use gogo::macapp::MacAppError;
use gogo::macapp::compat::{self, Os};
use gogo::macapp::launch::GameDirs;
use gogo::macapp::relocate::Faults;
use gogo::macapp::store::ManifestEntry;
use gogo::snapshot::fake::{Fake, FakeStep};
use gogo_contract::{Value, actions};
use gogo_gui_model::{
    DWELL, Effect, HOLD, InputEvent, Invocation, JobKind, JobState, JobTable, Modal, Model,
    Outcome, Press, PromptAnswer, PromptSpec, Secret, Signal, Strength, Ticket,
};
use gogo_skin::expr::Scope as _;
use gogo_ui_shell::ShellApp;
use gogo_ui_text::{FontSet, MonoAlphabet};
use tokio_util::sync::CancellationToken;
use wiremock::MockServer;

use super::super::CoreBackend;
use super::super::account::Account;
use super::super::install::{
    Build, DlcAsk, DlcDepotRun, DlcInstallerRun, Failed, Pipelines, UpdateRun, enable_comet,
    on_runtime,
};
use super::super::local::ThisMachine;
use super::super::local_tests::{ID, build_game, isolated_in, root, tree};
use super::super::tests::{NoCloud, SignedIn, field, gog, rig_cloud, rig_with, value};
use super::update;
use crate::app::{App, SAID};
use crate::data::Data;
use crate::s1::Driven as Window;
use crate::s1::{Log, files_under};

mod dlc;

fn isolated(test: &str, comet: bool) -> bool {
    isolated_in("core::actions::tests", test, comet)
}

/// The processes `procs` lists, one `pid started` per line. Signals are written to
/// `signalled` and end the process, unless `stubborn` is there.
struct Table;

impl Processes for Table {
    fn in_prefix(&self, _: &std::path::Path) -> Vec<Leftover> {
        std::fs::read_to_string(marker("procs"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (pid, started) = line.split_once(' ')?;
                Some(Leftover {
                    pid: pid.parse().ok()?,
                    name: "made-up.exe".to_string(),
                    started: started.to_string(),
                })
            })
            .collect()
    }

    fn signal(&self, prefix: &std::path::Path, process: &Leftover, kill: bool) {
        let mut said = std::fs::read_to_string(marker("signalled")).unwrap_or_default();
        said.push_str(&format!("{} {kill}\n", process.pid));
        std::fs::write(marker("signalled"), said).expect("recorded");
        if !marker("stubborn").is_file() {
            let left: String = self
                .in_prefix(prefix)
                .iter()
                .filter(|p| p.pid != process.pid)
                .map(|p| format!("{} {}\n", p.pid, p.started))
                .collect();
            std::fs::write(marker("procs"), left).expect("ended");
        }
    }
}

/// Runtimes and Comet as files say, with no download. A set-up writes what core
/// would and a marker.
struct Stub;

fn marker(name: &str) -> PathBuf {
    root().join(name)
}

impl Pipelines for Stub {
    fn dlc_plan(
        &self,
        _: Arc<dyn TokenProvider>,
        ctx: &Arc<AppContext>,
        game: &Game,
        ask: &DlcAsk,
        opts: &PlanOptions,
    ) -> Result<Planned, PlanError> {
        dlc::plan(ctx, game, ask, opts)
    }

    fn dlc_depot_run(&self, run: DlcDepotRun<'_>) -> Result<Vec<String>, RunError> {
        dlc::depot_run(run)
    }

    fn dlc_installers(
        &self,
        _: &Arc<AppContext>,
        scope: &JobScope,
        add: &dc::InstallerAdd,
        _: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<Vec<InstallerDlc>, dc::InstallersError> {
        dlc::installers(scope, add)
    }

    fn dlc_installer_add(
        &self,
        _: &dc::InstallerAdd,
        installers: Vec<InstallerDlc>,
        run: DlcInstallerRun<'_>,
    ) -> Result<Vec<String>, AddError> {
        dlc::installer_add(installers, run)
    }

    fn dlc_installer_remove(
        &self,
        remove: &dc::InstallerRemove,
        run: DlcInstallerRun<'_>,
    ) -> Result<Vec<String>, AddError> {
        dlc::installer_remove(remove, run)
    }

    fn dlc_recover(
        &self,
        game: &mut Game,
        _: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<Option<Direction>, AddError> {
        dlc::recover(game)
    }

    /// Core's planning over made-up builds; `up-to-date` makes the installed one
    /// the newest.
    fn update_plan(
        &self,
        _: Arc<dyn TokenProvider>,
        game: &Game,
        title: &str,
        build: Option<&str>,
    ) -> Result<Prepared, PrepareError> {
        if marker("offline").is_file() {
            return Err(PrepareError::Net(DepotError::Library(
                "https://secret.example/token".to_string(),
            )));
        }
        let source = MadeUp {
            product: game.gogid.clone(),
            tree: TREE.to_string(),
            newest: if marker("up-to-date").is_file() {
                "B1".to_string()
            } else {
                "B2".to_string()
            },
        };
        let wanted = Wanted {
            title,
            build,
            discard_stale: false,
        };
        tokio::runtime::Handle::current().block_on(update_fetch::prepare(
            &source,
            game,
            &wanted,
            &mut |_| {},
        ))
    }

    /// Core's check over the made-up builds, keeping their list as a real one does.
    fn update_check(
        &self,
        _: Arc<dyn TokenProvider>,
        game: &Game,
    ) -> Result<Option<Newer>, DepotError> {
        if marker("offline").is_file() {
            return Err(DepotError::Library(
                "https://secret.example/token".to_string(),
            ));
        }
        let source = MadeUp {
            product: ID.to_string(),
            tree: TREE.to_string(),
            newest: "B2".to_string(),
        };
        let handle = tokio::runtime::Handle::current();
        let base = gogo::state::cache::cache_dir();
        handle.block_on(source.keep_listing(&base))?;
        handle.block_on(update_fetch::check(&source, game))
    }

    /// Core's update over a download that only edits the made-up cache. `slow`
    /// waits for the cancel, `fail` fails.
    fn update_run(&self, run: UpdateRun<'_>) -> Result<UpdateOutcome, AddError> {
        let UpdateRun {
            game,
            plan,
            cancel,
            stop,
            fetched,
            progress,
            emit,
            ..
        } = run;
        let options = UpdateOptions {
            reflink: gogo::gog::materialize::Reflink::Never,
            snapshots: snapshots::AutoOptions {
                skip: !plan.autosnapshot,
                ..self.auto_snapshots()
            },
            run_setup: false,
            fail_at: marker("break-lay")
                .is_file()
                .then_some(gogo::gog::lay::Step::Backup),
        };
        let fetch = async || {
            std::fs::write(marker("downloading"), b"")?;
            if marker("slow").is_file() {
                // Past the pace, so that the job reports it.
                tokio::time::sleep(Duration::from_millis(250)).await;
                progress(&DepotEvent::Downloading {
                    downloaded: 3,
                    written: 3,
                    total_download: 12,
                    total_size: 12,
                });
                cancel.cancelled().await;
                return Err(DepotError::Library("cancelled".to_string()));
            }
            if marker("fail").is_file() {
                return Err(DepotError::Library(
                    "https://secret.example/token".to_string(),
                ));
            }
            let tree = plan.cache_root.join(TREE);
            std::fs::write(
                tree.join("data.pak"),
                format!("data of {}", plan.to.build_id),
            )?;
            let held: Vec<String> = plan.keeping().iter().map(|d| d.id.to_string()).collect();
            gogo::gog::depot::write_record(&plan.cache_root, &plan.to.build_id, "en-US", &held)?;
            // As a Cancel (or a closing window) just as the download ends: with
            // the app told, or with the download finished behind its back.
            if marker("stop-at-end").is_file() {
                if !marker("untold").is_file() {
                    fetched();
                }
                cancel.cancel();
                return Ok(());
            }
            fetched();
            Ok(())
        };
        tokio::runtime::Handle::current().block_on(linux_update::update(
            game, plan, fetch, &options, emit, stop,
        ))
    }

    /// As if the target were on another filesystem, while the marker says so.
    fn move_faults(&self) -> Faults {
        Faults {
            across_filesystems: marker("across").is_file(),
            ..Faults::default()
        }
    }

    fn supported(&self) -> bool {
        true
    }

    /// A made-up table: no process of this machine is looked at or signalled.
    fn processes(&self) -> Arc<dyn Processes> {
        Arc::new(Table)
    }

    fn stop_grace(&self) -> Duration {
        Duration::from_millis(20)
    }

    /// GE-Proton asks where it goes while `steam` is there; `cached` has it already.
    fn preview_entry(
        &self,
        id: &str,
        _version: Option<&str>,
        answers: &Answers,
    ) -> Result<Preview<EntryPreview>, MacAppError> {
        if marker("offline").is_file() {
            return Err(MacAppError::RuntimeDownloadFailed {
                url: "https://secret.example/token".to_string(),
                reason: "made up".to_string(),
            });
        }
        if marker("steam").is_file() && answers.proton_dir.is_none() {
            let entry = gogo::macapp::catalog::find(id).expect("an entry");
            return Ok(Preview::Ask(Question {
                ask: Ask::ProtonDir(vec![ProtonDir::Store, ProtonDir::Steam]),
                spec: gogo::linuxapp::proton::prompt_spec(
                    entry,
                    Some(500),
                    &[SteamRoot {
                        kind: SteamKind::Native,
                        path: root().join("steam"),
                    }],
                    &root().join("runtimes"),
                    &root().join("config.toml"),
                ),
            }));
        }
        Ok(Preview::Ready(EntryPreview {
            id: gogo::macapp::catalog::find(id).expect("an entry").id,
            version: "V9".to_string(),
            asset: "v9.tar.gz".to_string(),
            bytes: if marker("bigger").is_file() { 900 } else { 500 },
            sha256: None,
            cached: marker("cached").is_file(),
            into: None,
        }))
    }

    /// `slow` waits for the stop, `unpacking` can't be stopped and waits for its
    /// marker to go.
    fn install_entry(
        &self,
        preview: &EntryPreview,
        answers: &Answers,
        stop: &CancellationToken,
        committed: &mut dyn FnMut() -> bool,
        _: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<bool, MacAppError> {
        std::fs::write(marker("downloading"), b"")?;
        // Bounded, so a failed test ends instead of waiting for ever.
        let given_up = Instant::now() + Duration::from_secs(30);
        while marker("slow").is_file() && Instant::now() < given_up {
            if stop.is_cancelled() {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // As if the stop came just as the download ended.
        while marker("late-stop").is_file() && !stop.is_cancelled() && Instant::now() < given_up {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !committed() {
            return Ok(false);
        }
        while marker("unpacking").is_file() && Instant::now() < given_up {
            std::thread::sleep(Duration::from_millis(5));
        }
        if marker("fail").is_file() {
            return Err(MacAppError::RuntimeInvalid {
                path: "/made/up".into(),
                reason: "https://secret.example/token".to_string(),
            });
        }
        let said = format!("{} {:?}", preview.version, answers.proton_dir);
        std::fs::write(marker(&format!("installed-{}", preview.id)), said)?;
        Ok(true)
    }

    fn preview_setup(
        &self,
        gogid: &str,
        runtime: Option<&str>,
        _: &Answers,
    ) -> Result<Preview<SetupPreview>, MacAppError> {
        let runtime = runtime.unwrap_or("ge-proton").to_string();
        Ok(Preview::Ready(SetupPreview {
            title: "Made Up".to_string(),
            dirs: GameDirs::for_game(gogid)?,
            prefix_exists: true,
            runtime_change: None,
            tools: Tools {
                umu: UmuMode::System,
                runtime: runtime.clone(),
                downloads: vec![Download {
                    item: Item::Proton,
                    version: runtime,
                    bytes: 500,
                    into: None,
                }],
                galaxy: false,
                install_comet: false,
            },
        }))
    }

    fn setup(
        &self,
        gogid: &str,
        runtime: Option<&str>,
        _: &Answers,
        emit: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed> {
        // As core does: through the same guard around the set-up itself.
        let work = || {
            if marker("fail").is_file() {
                return Err(MacAppError::Proton("made up".to_string()));
            }
            Ok(std::fs::write(marker("set-up"), b"")?)
        };
        match runtime {
            Some(runtime) => on_runtime(gogid, runtime, emit, |_| work()),
            None => work(),
        }
        .map_err(Failed::Pipeline)
    }

    fn runtime_here(&self, id: &str) -> Result<bool, MacAppError> {
        Ok(marker(&format!("here-{id}")).is_file())
    }

    fn comet_download(&self) -> Option<(String, u64)> {
        (!marker("comet").is_file()).then(|| ("1.0".to_string(), 100))
    }

    fn comet(&self, gogid: &str, _: &mut dyn FnMut(&ProgressEvent)) -> Result<(), Failed> {
        enable_comet(gogid, || {
            if marker("fail").is_file() {
                return Err(MacAppError::Comet("made up".to_string()));
            }
            Ok(std::fs::write(marker("comet"), b"")?)
        })
    }

    fn gogo_cli(&self) -> Option<PathBuf> {
        unreachable!("no build")
    }

    fn source(&self, _: Arc<dyn TokenProvider>, _: &source::Request) -> Result<Source, DepotError> {
        unreachable!("no build")
    }

    fn preview_build(
        &self,
        _: &BuildRequest<'_>,
        _: &Answers,
    ) -> Result<Preview<BuildPreview>, MacAppError> {
        unreachable!("no build")
    }

    fn fetch(
        &self,
        _: Arc<dyn TokenProvider>,
        _: &Build,
        _: Option<u64>,
        _: &CancellationToken,
        _: &mut dyn FnMut(&DepotEvent),
    ) -> Result<(), DepotError> {
        unreachable!("no build")
    }

    fn build(
        &self,
        _: Arc<dyn TokenProvider>,
        _: &Build,
        _: &Answers,
        _: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed> {
        unreachable!("no build")
    }

    fn data_root(&self) -> PathBuf {
        root()
    }

    fn snapshots(&self) -> (Backends, usize) {
        let fake = Fake::new();
        if marker("fail-snapshot").is_file() {
            fake.fail_at(FakeStep::Snapshot);
        }
        (Backends::fixed(Arc::new(fake)), 5)
    }
}

/// The app over the made-up home, as a user presses it.
pub(crate) struct Driven {
    pub model: Model<CoreBackend>,
    _server: MockServer,
    _rig: tempfile::TempDir,
    input: u64,
    now: Duration,
}

/// What update-all came to, once the model has handled its plan.
#[derive(Debug, PartialEq)]
enum UpdateAll {
    NothingToDo,
    Shown(String),
    Started(usize),
}

impl Driven {
    pub(crate) async fn new() -> Self {
        Self::over(Arc::new(SignedIn(true)), Arc::new(NoCloud)).await
    }

    /// [`Driven::new`] signed in as `account`, with `cloud` for the saves.
    pub(crate) async fn over(
        account: Arc<dyn Account>,
        cloud: Arc<dyn crate::core::saves::Cloud>,
    ) -> Self {
        let server = gog().await;
        let this = ThisMachine {
            download_dir: root().join("downloads"),
        };
        let rig = rig_cloud(&server, account, Arc::new(this), Arc::new(Stub), cloud);
        Driven {
            model: rig.model,
            _server: server,
            _rig: rig.dir,
            input: 0,
            now: Duration::ZERO,
        }
    }

    /// Wait for the plan card and press its confirm control. Its title and lines.
    pub(crate) async fn confirm(&mut self) -> String {
        self.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let Some(Modal::PlanCard { ticket, plan, .. }) = self.model.modal() else {
            unreachable!("just seen");
        };
        let said = format!("{plan:?}");
        let press = self.press(ticket);
        assert_eq!(self.model.confirm(ticket, press), Outcome::Accepted);
        self.model.pump();
        said
    }

    /// Wait for a question and answer it. The question, as asked.
    pub(crate) async fn answer(
        &mut self,
        answer: impl FnOnce(&PromptSpec) -> PromptAnswer,
    ) -> PromptSpec {
        self.until("a question", |d| {
            matches!(d.model.modal(), Some(Modal::Prompt { .. }))
        })
        .await;
        let Some(Modal::Prompt { ticket, spec, .. }) = self.model.modal() else {
            unreachable!("just seen");
        };
        let spec = spec.clone();
        let answer = answer(&spec);
        let press = self.press(ticket);
        assert_eq!(self.model.answer(ticket, answer, press), Outcome::Accepted);
        self.model.pump();
        spec
    }

    /// A fresh press on the screen `ticket`, after it was shown long enough.
    pub(crate) fn press(&mut self, ticket: Ticket) -> Press {
        let latest = InputEvent(self.input);
        self.model.presented(ticket, latest, self.now);
        self.now += DWELL;
        Press {
            event: self.event(),
            at: self.now,
            repeat: false,
        }
    }

    pub(crate) fn event(&mut self) -> InputEvent {
        self.input += 1;
        InputEvent(self.input)
    }

    /// Invoke `action` on the game with these arguments.
    pub(crate) fn invoke(&mut self, action: &str, args: &[(&str, Value)]) {
        let mut invocation =
            Invocation::new(actions::action(action).expect("an action")).arg("id", Value::str(ID));
        for (name, v) in args {
            invocation = invocation.arg(name, v.clone());
        }
        let event = self.event();
        if invocation.spec.binding == actions::Binding::AppOnly {
            self.model.invoke_app(&invocation, event);
        } else {
            self.model.invoke(&invocation, event);
        }
        self.model.pump();
    }

    pub(crate) async fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let started = Instant::now();
        loop {
            self.model.pump();
            crate::dialog::assert_modal_says_kind_once(self.model.modal());
            if done(self) {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "{what} never happened: {:?}",
                self.model.modal()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Asks update-all as the user does, and waits for the model to have handled the
    /// plan: it says there is nothing to do, or it shows a screen, or it starts a job.
    /// The transient "planning" screen is no outcome.
    async fn update_all_outcome(&mut self) -> UpdateAll {
        apply_all(self);
        let started = Instant::now();
        loop {
            self.model.pump();
            crate::dialog::assert_modal_says_kind_once(self.model.modal());
            if self.model.take_effects().contains(&Effect::NothingToDo {
                action: "updates.apply_all",
            }) {
                return UpdateAll::NothingToDo;
            }
            match self.model.modal() {
                Some(Modal::Planning { .. }) | None => {}
                other => return UpdateAll::Shown(format!("{other:?}")),
            }
            let jobs = self.model.jobs().ids().count();
            if jobs > 0 {
                return UpdateAll::Started(jobs);
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "update-all was never handled: {:?}",
                self.model.modal()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The error screen's title and message, once there is one; then closed.
    pub(crate) async fn error(&mut self) -> String {
        self.until("an error", |d| {
            matches!(d.model.modal(), Some(Modal::Error { .. }))
        })
        .await;
        let Some(Modal::Error { ticket, error }) = self.model.modal() else {
            unreachable!("just seen");
        };
        let said = format!("{}: {}", error.title, error.message);
        self.model.cancel(ticket);
        self.model.pump();
        said
    }

    /// Every write asked so far is done.
    pub(crate) async fn written(&mut self) {
        let actions = self.model.backend().actions();
        let started = Instant::now();
        while actions.busy() {
            self.model.pump();
            assert!(started.elapsed() < Duration::from_secs(20), "never written");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        self.model.pump();
    }
}

fn overrides() -> PathBuf {
    gogo::macapp::compat::user_path(ID)
}

fn settings() -> String {
    std::fs::read_to_string(overrides()).unwrap_or_default()
}

fn run<F: Future<Output = ()>>(body: F) {
    tokio::runtime::Runtime::new()
        .expect("a runtime")
        .block_on(body);
}

/// Replace the file at `path` in one step: the app may be reading it, and a read of a
/// half-written one raises an error screen.
fn rewrite(path: &std::path::Path, text: &str) {
    let new = path.with_extension("new");
    std::fs::write(&new, text).expect("the new file");
    std::fs::rename(&new, path).expect("put in place");
}

#[test]
fn the_runner_setters_write_the_games_override() {
    if !isolated("the_runner_setters_write_the_games_override", true) {
        return;
    }
    build_game();
    std::fs::write(marker("comet"), b"").expect("Comet is here");
    run(async {
        let mut app = Driven::new().await;
        let runner = value(&mut app.model, "game.runner", &[ID]).await;
        assert_eq!(field(&runner, "renderer"), &Value::str("proton-default"));

        // Core's label for "nothing set" changes nothing.
        app.invoke(
            "runner.set_renderer",
            &[("renderer", Value::str("proton-default"))],
        );
        app.written().await;
        assert_eq!(settings(), "");
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
        // What the build already runs with is not yet the game's own setting.
        let launch = root().join("games").join(ID).join("gogo-launch.toml");
        let baked = std::fs::read_to_string(&launch).expect("the launch file");
        rewrite(&launch, &baked.replace("\"wined3d\"", "\"d7vk\""));
        app.invoke("runner.set_renderer", &[("renderer", Value::str("d7vk"))]);
        app.written().await;
        assert!(settings().contains("renderer = \"d7vk\""), "{}", settings());
        rewrite(&launch, &baked);

        app.invoke("runner.set_renderer", &[("renderer", Value::str("dxvk"))]);
        app.written().await;
        assert!(settings().contains("renderer = \"dxvk\""), "{}", settings());
        app.until("the new renderer in game.runner", |d| {
            let key = gogo_gui_model::SourceKey::new("game.runner", &[ID]).unwrap();
            d.model
                .value(&key)
                .is_some_and(|v| field(v, "renderer") == &Value::str("dxvk"))
        })
        .await;

        // The one after the renderer the last set-up applied, as the CLI picks it;
        // here the baked one is the last, so the action says there is none.
        app.invoke("runner.next_renderer", &[]);
        let said = app.error().await;
        assert!(said.contains("No other renderer"), "{said}");
        let launch = root().join("games").join(ID).join("gogo-launch.toml");
        let baked = std::fs::read_to_string(&launch).expect("the launch file");
        rewrite(&launch, &baked.replace("\"wined3d\"", "\"dxvk\""));
        let next = gogo::linuxapp::manage::next_renderer(ID, true)
            .expect("a pick")
            .expect("one left");
        app.invoke("runner.next_renderer", &[]);
        app.written().await;
        let line = format!("renderer = \"{next}\"");
        assert!(settings().contains(&line), "{line}: {}", settings());

        // A screen left up would swallow the calls below.
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
        app.invoke("runner.set_display", &[("mode", Value::str("wayland"))]);
        app.invoke("runner.set_display", &[("hdr", Value::Bool(true))]);
        app.invoke("runner.set_display", &[("monitor", Value::str("DP-1"))]);
        app.written().await;
        for line in [
            "display = \"wayland\"",
            "hdr = \"on\"",
            "monitor = \"DP-1\"",
        ] {
            assert!(settings().contains(line), "{line}: {}", settings());
        }

        for (setting, line) in [
            ("on", Some("galaxy = \"comet\"")),
            ("off", Some("galaxy = \"off\"")),
            ("default", None),
        ] {
            app.invoke("runner.set_galaxy", &[("setting", Value::str(setting))]);
            // Planned first, so the write is asked once the plan is back.
            app.until("the galaxy write", |_| match line {
                Some(line) => settings().contains(line),
                None => !settings().contains("galaxy"),
            })
            .await;
        }
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
    });
}

#[test]
fn a_download_asks_first_and_runs_as_a_job() {
    if !isolated("a_download_asks_first_and_runs_as_a_job", false) {
        return;
    }
    build_game();
    run(async {
        let mut app = Driven::new().await;
        let before = tree(&root());
        // Cancelled: nothing is written.
        app.invoke("runner.set_galaxy", &[("setting", Value::str("on"))]);
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let ticket = app.model.modal().expect("the card").ticket();
        app.model.cancel(ticket);
        app.model.pump();
        assert_eq!(tree(&root()), before);

        app.invoke("runner.set_galaxy", &[("setting", Value::str("on"))]);
        let card = app.confirm().await;
        assert!(card.contains("Comet 1.0"), "{card}");
        // Comet is installed first and turned on after, so wait for the setting.
        app.until("Comet turned on", |_| {
            settings().contains("galaxy = \"comet\"")
        })
        .await;
        assert!(marker("comet").is_file(), "Comet installed");
        assert_eq!(app.model.jobs().ids().count(), 1, "listed in the queue");

        // The game on a runtime of the user's own, and the catalogue's not here: the
        // card names the download, the job writes it and sets the game up.
        app.until("the job to end", |d| !d.model.backend().installs().live(10))
            .await;
        compat::set_user_keys_for(ID, &[("runtime", Some("path:/made-up"))], Os::Linux)
            .expect("a runtime");
        app.invoke(
            "runner.set_runtime",
            &[("runtime", Value::str("ge-proton"))],
        );
        let card = app.confirm().await;
        assert!(card.contains("Download"), "{card}");
        app.until("the set-up", |_| marker("set-up").is_file())
            .await;
        assert!(
            settings().contains("runtime = \"ge-proton\""),
            "{}",
            settings()
        );

        // One that is here is just written.
        app.until("the job to end", |d| !d.model.backend().installs().live(10))
            .await;
        compat::set_user_keys_for(ID, &[("runtime", Some("path:/made-up"))], Os::Linux)
            .expect("a runtime");
        std::fs::write(marker("here-ge-proton"), b"").expect("a marker");
        std::fs::remove_file(marker("set-up")).expect("a marker");
        app.invoke(
            "runner.set_runtime",
            &[("runtime", Value::str("ge-proton"))],
        );
        app.until("the new runtime", |_| {
            settings().contains("runtime = \"ge-proton\"")
        })
        .await;
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
        assert!(!marker("set-up").is_file(), "nothing set up");
    });
}

/// The state of the newest job, once it has ended.
async fn ended(app: &mut Driven) -> JobState {
    app.until("the job to end", |d| !d.model.backend().installs().live(10))
        .await;
    app.model.pump();
    let jobs = app.model.jobs();
    let id = jobs.ids().last().expect("a job").clone();
    jobs.status(&id).expect("its status").state
}

#[test]
fn a_download_that_fails_or_a_running_game_leaves_the_settings() {
    if !isolated(
        "a_download_that_fails_or_a_running_game_leaves_the_settings",
        false,
    ) {
        return;
    }
    build_game();
    compat::set_user_keys_for(ID, &[("runtime", Some("path:/made-up"))], Os::Linux)
        .expect("a runtime");
    let before = settings();
    std::fs::write(marker("fail"), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        for (n, (action, arg, value)) in [
            ("runner.set_runtime", "runtime", "ge-proton"),
            ("runner.set_galaxy", "setting", "on"),
        ]
        .into_iter()
        .enumerate()
        {
            app.invoke(action, &[(arg, Value::str(value))]);
            app.confirm().await;
            app.until("a job", |d| d.model.jobs().ids().count() > n)
                .await;
            assert_eq!(ended(&mut app).await, JobState::Failed, "{action}");
            app.error().await;
            assert_eq!(settings(), before, "{action}");
        }

        // A running game: its prefix is not set up again.
        std::fs::remove_file(marker("fail")).expect("the marker");
        let stat = std::fs::read_to_string("/proc/self/stat").expect("this process");
        let start = stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.split_whitespace().nth(19))
            .expect("its start time");
        let live = root().join("games").join(ID).join(".launchers");
        std::fs::create_dir_all(&live).expect("a folder");
        std::fs::write(live.join(std::process::id().to_string()), start).expect("a record");
        app.invoke(
            "runner.set_runtime",
            &[("runtime", Value::str("ge-proton"))],
        );
        app.confirm().await;
        app.until("a job", |d| d.model.jobs().ids().count() > 2)
            .await;
        assert_eq!(ended(&mut app).await, JobState::Failed);
        assert_eq!(settings(), before);
        assert!(!marker("set-up").is_file(), "nothing was set up");
    });
}

fn text_answer(text: &str) -> impl FnOnce(&PromptSpec) -> PromptAnswer + use<> {
    let text = text.to_string();
    move |_| PromptAnswer::Text(text)
}

fn field_of(spec: &PromptSpec) -> (&str, &str) {
    match spec {
        PromptSpec::Text { label, default, .. } => (label, default),
        other => panic!("not a text field: {other:?}"),
    }
}

#[test]
fn args_and_a_wrapper_are_typed_and_their_secrets_stay_hidden() {
    if !isolated(
        "args_and_a_wrapper_are_typed_and_their_secrets_stay_hidden",
        false,
    ) {
        return;
    }
    build_game();
    envargs::set_args(
        ID,
        Some(vec!["--password".to_string(), "CANARY-arg".to_string()]),
    )
    .expect("args");
    run(async {
        let mut app = Driven::new().await;
        let before = tree(&root());
        app.invoke("runner.edit_args", &[]);
        app.until("a question", |d| {
            matches!(d.model.modal(), Some(Modal::Prompt { .. }))
        })
        .await;
        let shown = format!("{:?}", app.model.modal());
        assert!(!shown.contains("CANARY"), "{shown}");
        let ticket = app.model.modal().expect("the question").ticket();
        app.model.cancel(ticket);
        app.model.pump();
        assert_eq!(tree(&root()), before, "a cancel writes nothing");

        app.invoke("runner.edit_args", &[]);
        let asked = app.answer(text_answer("'open")).await;
        let default = field_of(&asked).1.to_string();
        // Asked again, with what was typed and why.
        let again = app
            .answer(text_answer(&format!("{default} -windowed 'two words'")))
            .await;
        assert!(field_of(&again).0.contains("quote"), "{again:?}");
        app.until("the args", |_| settings().contains("two words"))
            .await;
        assert!(settings().contains("CANARY-arg"), "kept: {}", settings());
        assert!(settings().contains("-windowed"), "{}", settings());

        app.invoke("runner.edit_wrapper", &[]);
        app.answer(text_answer("--nope CANARY-wrapper")).await;
        let again = app.answer(text_answer("gamescope -f")).await;
        assert!(!field_of(&again).0.contains("CANARY"), "{again:?}");
        let card = app.confirm().await;
        assert!(card.contains("gamescope"), "{card}");
        app.until("the wrapper", |_| settings().contains("gamescope"))
            .await;

        // Empty clears it, with nothing to warn about.
        app.invoke("runner.edit_wrapper", &[]);
        app.answer(text_answer("")).await;
        app.until("no wrapper", |_| !settings().contains("wrapper"))
            .await;
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
    });
}

#[test]
fn a_variable_is_set_and_unset_and_a_secret_is_only_pasted() {
    if !isolated(
        "a_variable_is_set_and_unset_and_a_secret_is_only_pasted",
        false,
    ) {
        return;
    }
    build_game();
    run(async {
        let mut app = Driven::new().await;
        // A new one: its name, then its value on the secret screen.
        app.invoke("env.edit", &[]);
        app.answer(text_answer("WINEPREFIX")).await;
        let again = app.answer(text_answer("MADE_UP_TOKEN")).await;
        assert!(field_of(&again).0.contains("launcher"), "{again:?}");
        let value = app
            .answer(|_| PromptAnswer::Secret(Secret::new("CANARY-env")))
            .await;
        assert!(matches!(value, PromptSpec::Secret { .. }), "{value:?}");
        app.until("the variable", |_| settings().contains("CANARY-env"))
            .await;

        app.invoke("env.edit", &[("name", Value::str("MADE_UP_TOKEN"))]);
        let spec = app
            .answer(|_| PromptAnswer::Secret(Secret::new("CANARY-env2")))
            .await;
        assert!(!format!("{spec:?}").contains("CANARY"), "{spec:?}");
        app.until("the new value", |_| settings().contains("CANARY-env2"))
            .await;

        // A plain one starts from its value, and left alone it stays.
        envargs::set_env(ID, &[("MADE_UP".to_string(), "plain".to_string())]).expect("env");
        let before = settings();
        app.invoke("env.edit", &[("name", Value::str("MADE_UP"))]);
        let spec = app.answer(text_answer("plain")).await;
        assert_eq!(field_of(&spec).1, "plain");
        app.until("the plan", |d| d.model.modal().is_none()).await;
        app.written().await;
        assert_eq!(settings(), before);

        // Unsetting asks first, and never shows the value.
        app.invoke("env.unset", &[("name", Value::str("MADE_UP_TOKEN"))]);
        let card = app.confirm().await;
        assert!(card.contains("MADE_UP_TOKEN"), "{card}");
        assert!(!card.contains("CANARY"), "{card}");
        app.until("the variable gone", |_| !settings().contains("CANARY"))
            .await;
        app.written().await;

        for (name, why) in [("NOT_THERE", "no such variable"), ("bad name", "no such")] {
            app.invoke("env.unset", &[("name", Value::str(name))]);
            let said = app.error().await;
            assert!(said.contains(why), "{said}");
        }
        app.invoke("env.edit", &[("name", Value::str("NOT_THERE"))]);
        app.answer(text_answer("x")).await;
        let said = app.error().await;
        assert!(said.contains("no such variable"), "{said}");
    });
}

#[test]
fn a_stray_variable_is_removed_by_its_exact_stored_name_and_nothing_else() {
    if !isolated(
        "a_stray_variable_is_removed_by_its_exact_stored_name_and_nothing_else",
        false,
    ) {
        return;
    }
    build_game();
    // A Cyrillic capital A beside the Latin one, a name with a space and a tab, and one
    // with a valid name, all set by the user's own layer.
    let (cyrillic, spaced) = ("\u{410}PI_KEY", "A B\tC");
    std::fs::create_dir_all(overrides().parent().expect("a folder")).expect("the folder");
    rewrite(
        &overrides(),
        "[platforms.linux.env]\nAPI_KEY = \"CANARY-latin\"\n\"\u{410}PI_KEY\" = \"CANARY-odd\"\n\
         \"A B\\tC\" = \"x\"\n",
    );
    run(async {
        let mut app = Driven::new().await;
        let before = settings();
        let stored = |name: &str| Value::str(actions::stored_key(name));
        // Every one of these is refused, and the file is not touched: not hex, an odd
        // length, too long, no leading x, not text, a valid name, a name nobody set.
        let too_long = format!("x{}", "41".repeat(actions::MAX_STORED_KEY + 1));
        let refused_keys = [
            Value::str("x4g"),
            Value::str("x414"),
            Value::str(too_long),
            Value::str("4150"),
            Value::str("xc3"),
            Value::str(""),
            stored("API_KEY"),
            stored("\u{410}PI_KEY2"),
            stored("A  B"),
        ];
        for key in refused_keys {
            app.invoke("env.remove", &[("stored", key.clone())]);
            let said = app.error().await;
            assert!(!said.contains("CANARY"), "{said}");
            app.written().await;
            assert_eq!(settings(), before, "{key:?}");
        }

        // The look-alike goes, by its stored name, and the Latin one stays.
        app.invoke("env.remove", &[("stored", stored(cyrillic))]);
        let card = app.confirm().await;
        assert!(card.contains("\\\\u{410}PI_KEY"), "{card}");
        assert!(
            !card.contains("CANARY") && !card.contains(cyrillic),
            "{card}"
        );
        app.until("the look-alike gone", |_| !settings().contains('\u{410}'))
            .await;
        app.written().await;
        let after = settings();
        assert!(after.contains("API_KEY = \"CANARY-latin\""), "{after}");
        assert!(after.contains("\"A B"), "{after}");

        // So does a name with control characters.
        app.invoke("env.remove", &[("stored", stored(spaced))]);
        app.confirm().await;
        app.until("the spaced name gone", |_| !settings().contains("\"A B"))
            .await;
        app.written().await;
        assert!(settings().contains("API_KEY"), "{}", settings());
    });
}

/// The snapshots as the CLI would list them.
fn listed() -> Vec<(u32, String)> {
    let (backends, keep) = Stub.snapshots();
    snapshots::list(ID, &backends, keep, false)
        .expect("a listing")
        .snapshots
        .iter()
        .map(|s| (s.id, s.label.clone().unwrap_or_default()))
        .collect()
}

#[test]
fn snapshots_are_created_and_deleted_after_asking() {
    if !isolated("snapshots_are_created_and_deleted_after_asking", false) {
        return;
    }
    build_game();
    let game = root().join("games").join(ID);
    std::fs::write(game.join("game").join("data"), b"made up").expect("a file");
    run(async {
        let mut app = Driven::new().await;
        let before = tree(&root());
        app.invoke("snapshot.create", &[]);
        app.answer(text_answer("before mods")).await;
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let ticket = app.model.modal().expect("the card").ticket();
        app.model.cancel(ticket);
        app.model.pump();
        assert_eq!(tree(&root()), before, "a plan writes nothing");

        app.invoke("snapshot.create", &[]);
        app.answer(text_answer("before mods")).await;
        let card = app.confirm().await;
        assert!(card.contains("before mods"), "{card}");
        app.until("the snapshot", |_| listed().len() == 1).await;
        app.written().await;
        assert_eq!(listed(), [(1, "before mods".to_string())]);
        assert_eq!(app.model.jobs().ids().count(), 1, "listed in the queue");

        // Autosnapshot: on asks, off does not.
        let auto = |on: bool| {
            let (backends, keep) = Stub.snapshots();
            snapshots::auto(ID, &backends, keep).expect("auto").auto == on
        };
        if auto(true) {
            // A new game dir may start with it on.
            app.invoke("snapshot.set_auto", &[("on", Value::Bool(false))]);
            app.until("off", |d| auto(false) && d.model.modal().is_none())
                .await;
        }
        app.invoke("snapshot.set_auto", &[("on", Value::Bool(true))]);
        app.confirm().await;
        app.until("autosnapshot on", |_| auto(true)).await;
        app.written().await;
        app.invoke("snapshot.set_auto", &[("on", Value::Bool(false))]);
        app.until("autosnapshot off", |d| {
            auto(false) && d.model.modal().is_none()
        })
        .await;
        app.written().await;
        assert_eq!(app.model.jobs().ids().count(), 2, "off is a plain write");

        // No such snapshot: refused.
        app.invoke(
            "snapshot.delete",
            &[("n", Value::List(vec![Value::Num(7.0)]))],
        );
        let said = app.error().await;
        assert!(said.contains("no such snapshot"), "{said}");

        // A delete takes the card and then the game's title, typed.
        app.invoke(
            "snapshot.delete",
            &[("n", Value::List(vec![Value::Num(1.0)]))],
        );
        app.confirm().await;
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        assert_eq!(listed().len(), 1, "nothing yet");
        let Some(Modal::Strong {
            ticket, strength, ..
        }) = app.model.modal()
        else {
            unreachable!("just seen");
        };
        assert_eq!(strength, &Strength::Typed("Made Up".to_string()));
        let press = app.press(ticket);
        app.model.type_name(ticket, "Made Up", press);
        app.until("the snapshot gone", |_| listed().is_empty())
            .await;
        app.written().await;
    });
}

#[test]
fn a_line_changed_meanwhile_or_with_a_stand_in_is_not_edited() {
    if !isolated(
        "a_line_changed_meanwhile_or_with_a_stand_in_is_not_edited",
        false,
    ) {
        return;
    }
    build_game();
    let args = |words: &[&str]| {
        let words = words.iter().map(|w| w.to_string()).collect();
        envargs::set_args(ID, Some(words)).expect("args");
    };
    args(&["--password", "CANARY-a"]);
    run(async {
        let mut app = Driven::new().await;
        app.invoke("runner.edit_args", &[]);
        app.until("a question", |d| {
            matches!(d.model.modal(), Some(Modal::Prompt { .. }))
        })
        .await;
        // The CLI changes the line while the field is open.
        args(&["--token", "CANARY-b"]);
        let before = settings();
        app.answer(text_answer("--password @hidden-1@ -x")).await;
        let said = app.error().await;
        assert!(said.contains("Changed meanwhile"), "{said}");
        assert_eq!(settings(), before);

        // A stored word that looks like a stand-in.
        args(&["--password", "CANARY-a", "@hidden-1@"]);
        app.invoke("runner.edit_args", &[]);
        let said = app.error().await;
        assert!(said.contains("Can't be edited here"), "{said}");
    });
}

#[test]
fn an_empty_value_keeps_a_variable_that_is_there() {
    if !isolated("an_empty_value_keeps_a_variable_that_is_there", false) {
        return;
    }
    build_game();
    envargs::set_env(
        ID,
        &[("MADE_UP_TOKEN".to_string(), "CANARY-env".to_string())],
    )
    .expect("env");
    run(async {
        let mut app = Driven::new().await;
        let before = settings();
        // "New", with the name of the one that is there.
        app.invoke("env.edit", &[]);
        app.answer(text_answer("MADE_UP_TOKEN")).await;
        app.answer(|_| PromptAnswer::Secret(Secret::new(""))).await;
        app.until("the plan", |d| d.model.modal().is_none()).await;
        app.written().await;
        assert_eq!(settings(), before);
    });
}

/// The environment is set before a game is set up, and confirming a value as it is
/// changes nothing there too.
#[test]
fn an_unchanged_value_on_a_game_not_set_up_is_no_error() {
    if !isolated("an_unchanged_value_on_a_game_not_set_up_is_no_error", false) {
        return;
    }
    envargs::set_env(ID, &[("MADE_UP".to_string(), "plain".to_string())]).expect("env");
    run(async {
        let mut app = Driven::new().await;
        let before = settings();
        app.invoke("env.edit", &[("name", Value::str("MADE_UP"))]);
        app.answer(text_answer("plain")).await;
        app.until("no question left", |d| d.model.modal().is_none())
            .await;
        app.written().await;
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
        assert_eq!(settings(), before);
    });
}

/// The table's own controls reach the core: a row's menu and the header's Add.
#[test]
fn the_env_tables_controls_edit_unset_and_add() {
    if !isolated("the_env_tables_controls_edit_unset_and_add", false) {
        return;
    }
    build_game();
    envargs::set_env(ID, &[("MADE_UP".to_string(), "plain".to_string())]).expect("env");
    run(async {
        let server = gog().await;
        let this = ThisMachine {
            download_dir: root().join("downloads"),
        };
        let rig = rig_with(
            &server,
            Arc::new(SignedIn(true)),
            Arc::new(this),
            Arc::new(Stub),
        );
        let backend = CoreBackend::new(rig.engine, tokio::runtime::Handle::current(), None);
        let data = Data::core(backend, None, || {});
        let mut window = Window {
            app: App::new(None, data).expect("the app"),
            now: Duration::ZERO,
            seen: String::new(),
        };
        window.until("Made Up").await;
        window.press("Details of Made Up");
        let before = settings();

        window.until("Add a variable").await;
        window.press("Add a variable");
        window.until("Name of the new variable").await;
        window.press("Cancel");

        window.until("Actions for MADE_UP").await;
        window.press("Actions for MADE_UP");
        window.until("Unset MADE_UP").await;
        window.press("Edit MADE_UP");
        window.until("Value of MADE_UP").await;
        window.press("Cancel");

        window.until("Actions for MADE_UP").await;
        assert_eq!(settings(), before);
        window.press("Actions for MADE_UP");
        window.until("Unset MADE_UP").await;
        window.press("Unset MADE_UP");
        window.until("Unset MADE_UP for Made Up?").await;
        window.press("Unset");
        let started = Instant::now();
        while settings().contains("MADE_UP") {
            window.step();
            assert!(started.elapsed() < Duration::from_secs(20), "never unset");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
}

/// The glyph ids `value` is set with, whatever the width.
fn glyphs_of(value: &str) -> Vec<u32> {
    MonoAlphabet::new(&mut FontSet::bundled())
        .expect("the mono face")
        .set(value, 12.0, 17.0, 100_000.0, 8)
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|g| g.id))
        .collect()
}

/// The one value read for a reveal is the one its row shows: the line that applies,
/// not one it beats, from the source the row names.
#[test]
fn env_value_reads_the_line_each_row_shows() {
    if !isolated("env_value_reads_the_line_each_row_shows", false) {
        return;
    }
    build_game();
    let rows = || crate::core::reads::env(ID.parse().expect("an id")).expect("rows");
    // A key a lower layer sets already, set again by the user over it.
    let beaten = envargs::env_report(ID, true)
        .expect("a report")
        .lines
        .first()
        .map(|l| l.key.clone())
        .expect("gogo sets something");
    envargs::set_env(ID, &[(beaten.clone(), "mine-9d2".to_string())]).expect("env");
    let report = envargs::env_report(ID, true).expect("a report");
    let overridden = report
        .lines
        .iter()
        .filter(|l| matches!(l.state, envargs::EnvState::Overridden { .. }))
        .count();
    assert!(overridden > 0, "no line is beaten: {:?}", report.lines);
    for row in rows() {
        let (value, source) = envargs::env_value(ID, &row.name)
            .expect("read")
            .unwrap_or_else(|| panic!("{}", row.name));
        assert_eq!(
            crate::core::reads::env_source(&source),
            row.source,
            "{}",
            row.name
        );
        let applies = report
            .lines
            .iter()
            .find(|l| l.key == row.name && !matches!(l.state, envargs::EnvState::Overridden { .. }))
            .expect("a line");
        assert_eq!(*value, applies.value, "{}", row.name);
    }
    let (value, _) = envargs::env_value(ID, &beaten).expect("read").expect("set");
    assert_eq!(*value, "mine-9d2");
    assert!(
        envargs::env_value(ID, "NOT_SET_ANYWHERE")
            .expect("read")
            .is_none()
    );
}

/// Scans the whole display list for each canary's glyphs: only `shown`'s are there,
/// once, where the app drew the value, behind its game's title and its variable's name.
#[track_caller]
fn only_drawn(app: &App, canaries: &[Vec<u32>], shown: Option<usize>) {
    let stream = app.list_glyphs();
    assert!(!stream.is_empty(), "nothing drawn at all");
    for (n, canary) in canaries.iter().enumerate() {
        let found: Vec<usize> = stream
            .windows(canary.len())
            .enumerate()
            .filter(|(_, w)| w == canary)
            .map(|(at, _)| at)
            .collect();
        let expected: Vec<usize> = (shown == Some(n))
            .then(|| {
                let from = app.secret_start().expect("the value's place");
                let name = ["MADE_UP_TOKEN", "MADE_UP_KEY"][n];
                let lead = glyphs_of(&format!("Made Up › {name} = "));
                assert_eq!(stream[from..from + lead.len()], lead, "whose it is");
                from + lead.len()
            })
            .into_iter()
            .collect();
        assert_eq!(found, expected, "canary {n}");
    }
    assert_eq!(app.secret_start().is_some(), shown.is_some());
}

/// A revealed value is on its cell and nowhere else, S2's canaries with it.
#[test]
fn a_revealed_value_is_on_its_cell_and_nowhere_else() {
    if !isolated("a_revealed_value_is_on_its_cell_and_nowhere_else", false) {
        return;
    }
    // The whole log, every level and every target, through the app's own subscriber.
    let log = Log::default();
    tracing_subscriber::util::SubscriberInitExt::try_init(crate::subscriber(
        tracing_subscriber::EnvFilter::new("trace"),
        log.clone(),
        false,
    ))
    .expect("the only subscriber of this test process");
    build_game();
    let canaries = ["CANARY-reveal-7f3a", "CANARY-other-91bc"];
    envargs::set_env(
        ID,
        &[
            ("MADE_UP_TOKEN".to_string(), canaries[0].to_string()),
            ("MADE_UP_KEY".to_string(), canaries[1].to_string()),
        ],
    )
    .expect("env");
    run(async {
        let server = gog().await;
        let this = ThisMachine {
            download_dir: root().join("downloads"),
        };
        let rig = rig_with(
            &server,
            Arc::new(SignedIn(true)),
            Arc::new(this),
            Arc::new(Stub),
        );
        let backend = CoreBackend::new(rig.engine, tokio::runtime::Handle::current(), None);
        let data = Data::core(backend, None, || {});
        let mut window = Window {
            app: App::new(None, data).expect("the app"),
            now: Duration::ZERO,
            seen: String::new(),
        };
        window.until("Made Up").await;
        window.press("Details of Made Up");
        window.until("Reveal MADE_UP_TOKEN").await;
        // The table is low on the page: a row that grows must stay in the window.
        let wheel = gogo_ui_shell::Input::Wheel {
            x: f64::from(crate::s1::WINDOW.0) / 2.0,
            y: f64::from(crate::s1::WINDOW.1) / 2.0,
            dy: 200.0,
        };
        window.app.input(wheel, window.now);
        window.step();
        let glyphs = canaries.map(glyphs_of);
        let (token, key) = (0, 1);
        only_drawn(&window.app, &glyphs, None);
        let mut drawn = window.app.laid_debug();

        window.press("Reveal MADE_UP_TOKEN");
        window.until("Hide MADE_UP_TOKEN").await;
        window.until("value shown on screen").await;
        only_drawn(&window.app, &glyphs, Some(token));
        assert!(
            ShellApp::copied(&mut window.app).is_none(),
            "nothing for the clipboard"
        );
        drawn += &window.app.laid_debug();

        // Another Reveal while one shows: one at a time.
        window.press("Reveal MADE_UP_KEY");
        window.until("Hide MADE_UP_KEY").await;
        window.step();
        only_drawn(&window.app, &glyphs, Some(key));
        assert!(window.seen.contains("Reveal MADE_UP_TOKEN"));

        window.press("Hide MADE_UP_KEY");
        // Gone from the list at once, and from the next frame.
        only_drawn(&window.app, &glyphs, None);
        window.step();
        only_drawn(&window.app, &glyphs, None);
        drawn += &window.app.laid_debug();

        // Its time runs out.
        window.press("Reveal MADE_UP_TOKEN");
        window.until("Hide MADE_UP_TOKEN").await;
        window.step();
        only_drawn(&window.app, &glyphs, Some(token));
        window.now += Duration::from_secs(31);
        assert!(window.app.timer(window.now), "not masked on time");
        only_drawn(&window.app, &glyphs, None);
        window.step();
        only_drawn(&window.app, &glyphs, None);

        // A row that is unset is gone, and the value with it.
        window.press("Reveal MADE_UP_KEY");
        window.until("Hide MADE_UP_KEY").await;
        window.step();
        only_drawn(&window.app, &glyphs, Some(key));
        window.press("Actions for MADE_UP_KEY");
        window.step();
        only_drawn(&window.app, &glyphs, None);
        window.press("Unset MADE_UP_KEY");
        window.until("Unset MADE_UP_KEY for Made Up?").await;
        only_drawn(&window.app, &glyphs, None);
        window.press("Unset");
        let started = Instant::now();
        while settings().contains("MADE_UP_KEY") {
            window.step();
            assert!(started.elapsed() < Duration::from_secs(20), "never unset");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // A settings file that can't be read: fixed words, and no line of it.
        window.until("Reveal MADE_UP_TOKEN").await;
        only_drawn(&window.app, &glyphs, None);
        let broken = format!("{}\nMADE_UP_TOKEN = \"{}\n", settings(), canaries[0]);
        std::fs::write(overrides(), broken).expect("a broken file");
        window.press("Reveal MADE_UP_TOKEN");
        window.until("The value could not be read").await;
        window.step();
        only_drawn(&window.app, &glyphs, None);
        drawn += &window.app.laid_debug();

        let sources = format!(
            "{:?}",
            window
                .app
                .data_for_test()
                .scope()
                .call("game.env", &[&Value::str(ID)])
        );
        assert!(sources.contains("MADE_UP"), "{sources}");
        let log = String::from_utf8_lossy(&log.0.lock().expect("log")).into_owned();
        let said = SAID.lock().expect("said").join("\n");
        for (what, text) in [
            ("a source", &sources),
            ("the screen or the accessibility tree", &window.seen),
            ("the layout", &drawn),
            ("the log", &log),
            ("standard output", &said),
        ] {
            assert!(!text.contains("CANARY"), "in {what}: {text}");
        }
        let mut files = Vec::new();
        files_under(&root(), &mut files);
        for file in files.iter().filter(|f| **f != overrides()) {
            let bytes = std::fs::read(file).expect("a file");
            let found = String::from_utf8_lossy(&bytes).contains("CANARY");
            assert!(!found, "in {}", file.display());
        }
    });
}

/// The built-in skins' own buttons reach the core and open the app's fields.
#[test]
fn the_skins_buttons_open_the_args_and_wrapper_fields() {
    if !isolated("the_skins_buttons_open_the_args_and_wrapper_fields", false) {
        return;
    }
    build_game();
    envargs::set_args(
        ID,
        Some(vec!["--password".to_string(), "CANARY-skin".to_string()]),
    )
    .expect("args");
    run(async {
        let server = gog().await;
        let this = ThisMachine {
            download_dir: root().join("downloads"),
        };
        let rig = rig_with(
            &server,
            Arc::new(SignedIn(true)),
            Arc::new(this),
            Arc::new(Stub),
        );
        let backend = CoreBackend::new(rig.engine, tokio::runtime::Handle::current(), None);
        let data = Data::core(backend, None, || {});
        let mut window = Window {
            app: App::new(None, data).expect("the app"),
            now: Duration::ZERO,
            seen: String::new(),
        };
        window.until("Made Up").await;
        window.press("Details of Made Up");
        let before = settings();
        for (button, field) in [
            ("Edit arguments", "Extra arguments"),
            ("Edit wrapper", "launch the game through"),
        ] {
            window.until(button).await;
            window.press(button);
            window.until(field).await;
            assert!(!window.seen.contains("CANARY"), "{button}");
            window.press("Cancel");
            window.step();
        }
        assert_eq!(settings(), before);
    });
}

#[test]
fn a_snapshot_that_fails_says_so_and_the_game_is_read_again() {
    if !isolated(
        "a_snapshot_that_fails_says_so_and_the_game_is_read_again",
        false,
    ) {
        return;
    }
    build_game();
    std::fs::write(marker("fail-snapshot"), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        value(&mut app.model, "game.runner", &[ID]).await;
        app.invoke("snapshot.create", &[]);
        app.answer(text_answer("fails")).await;
        app.confirm().await;
        // Changed behind the app's back: the read after the job shows it.
        compat::set_user_keys_for(ID, &[("renderer", Some("d7vk"))], Os::Linux)
            .expect("a renderer");
        app.until("a job", |d| d.model.jobs().ids().next().is_some())
            .await;
        let said = app.error().await;
        assert!(said.contains("snapshot was not taken"), "{said}");
        let id = app.model.jobs().ids().next().expect("the job").clone();
        let status = app.model.jobs().status(&id).expect("its status");
        assert_eq!(status.state, JobState::Failed);
        assert!(status.error.is_some());
        app.until("the game read again", |d| {
            let key = gogo_gui_model::SourceKey::new("game.runner", &[ID]).unwrap();
            d.model
                .value(&key)
                .is_some_and(|v| field(v, "renderer") == &Value::str("d7vk"))
        })
        .await;
        assert!(listed().is_empty());
    });
}

#[test]
fn a_removal_is_never_taken_up_again_and_off_waits_for_no_download() {
    if !isolated(
        "a_removal_is_never_taken_up_again_and_off_waits_for_no_download",
        false,
    ) {
        return;
    }
    build_game();
    let (backends, keep) = Stub.snapshots();
    snapshots::create(ID, &backends, Some("kept")).expect("a snapshot");
    snapshots::set_auto(ID, &backends, true, keep).expect("auto");
    run(async {
        let mut app = Driven::new().await;
        // A download holds the game.
        let mut download = app.model.backend().downloads().lease(10);
        download.turn().await;
        app.invoke("snapshot.set_auto", &[("on", Value::Bool(false))]);
        app.until("autosnapshot off", |_| {
            !snapshots::auto(ID, &Stub.snapshots().0, 5)
                .expect("auto")
                .auto
        })
        .await;
        app.written().await;

        app.invoke(
            "snapshot.delete",
            &[("n", Value::List(vec![Value::Num(1.0)]))],
        );
        app.confirm().await;
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        let ticket = app.model.modal().expect("the screen").ticket();
        let press = app.press(ticket);
        app.model.type_name(ticket, "Made Up", press);
        app.until("a job", |d| d.model.jobs().ids().next().is_some())
            .await;
        let id = app.model.jobs().ids().next().expect("the job").clone();
        let job = |app: &mut Driven, action: &str| {
            let invocation = Invocation::new(actions::action(action).expect("an action"))
                .arg("job", Value::str(id.as_str()));
            let event = app.event();
            let outcome = app.model.invoke(&invocation, event);
            app.model.pump();
            outcome
        };
        job(&mut app, "job.pause");
        let status = app.model.jobs().status(&id).expect("its status");
        assert_eq!(status.state, JobState::Cancelled);
        let resumed = job(&mut app, "job.resume");
        assert!(matches!(resumed, Outcome::Refused(_)), "{resumed:?}");
        drop(download);
        app.written().await;
        assert_eq!(listed().len(), 1, "nothing was deleted");
    });
}

#[test]
fn a_rollback_asks_for_the_title_and_hides_secrets() {
    if !isolated("a_rollback_asks_for_the_title_and_hides_secrets", false) {
        return;
    }
    build_game();
    let game = root().join("games").join(ID);
    let data = game.join("game").join("data");
    std::fs::write(&data, b"old").expect("a file");
    envargs::set_env(
        ID,
        &[("MADE_UP_TOKEN".to_string(), "CANARY-old".to_string())],
    )
    .expect("env");
    let (backends, _) = Stub.snapshots();
    snapshots::create(ID, &backends, Some("before")).expect("a snapshot");
    std::fs::write(&data, b"new").expect("a change");
    envargs::set_env(
        ID,
        &[("MADE_UP_TOKEN".to_string(), "CANARY-new".to_string())],
    )
    .expect("env");
    run(async {
        let mut app = Driven::new().await;
        let args = [("n", Value::Num(1.0)), ("drop_saves", Value::Bool(false))];
        let before = tree(&root());
        app.invoke("snapshot.rollback", &args);
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let card = format!("{:?}", app.model.modal());
        assert!(card.contains("MADE_UP_TOKEN"), "{card}");
        assert!(!card.contains("CANARY"), "{card}");
        let ticket = app.model.modal().expect("the card").ticket();
        app.model.cancel(ticket);
        app.model.pump();
        assert_eq!(tree(&root()), before, "a plan writes nothing");

        app.invoke("snapshot.rollback", &args);
        app.confirm().await;
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        assert_eq!(std::fs::read(&data).expect("the file"), b"new");
        let ticket = app.model.modal().expect("the screen").ticket();
        let press = app.press(ticket);
        app.model.type_name(ticket, "Made Up", press);
        app.until("the rollback", |d| {
            d.model.jobs().ids().next().is_some() && !d.model.backend().actions().busy()
        })
        .await;
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
        assert_eq!(std::fs::read(&data).expect("the file"), b"old");
        assert!(settings().contains("CANARY-old"), "{}", settings());
        // The one asked for, and the one taken before it.
        assert_eq!(listed().len(), 2);

        app.invoke(
            "snapshot.rollback",
            &[("n", Value::Num(9.0)), ("drop_saves", Value::Bool(false))],
        );
        app.error().await;
    });
}

/// A game with a snapshot, then a newer save, as the rollback tests start.
fn rollback_game() {
    build_game();
    let data = root().join("games").join(ID).join("game").join("data");
    std::fs::write(&data, b"old").expect("a file");
    let (backends, _) = Stub.snapshots();
    snapshots::create(ID, &backends, Some("before")).expect("a snapshot");
    std::fs::write(&data, b"new").expect("a change");
}

/// Plan a rollback and press confirm: the typed screen, and the folder its card named.
async fn rollback_to_typed(app: &mut Driven) -> String {
    app.invoke(
        "snapshot.rollback",
        &[("n", Value::Num(1.0)), ("drop_saves", Value::Bool(false))],
    );
    let card = app.confirm().await;
    app.until("the typed confirmation", |d| {
        matches!(d.model.modal(), Some(Modal::Strong { .. }))
    })
    .await;
    let at = card.find("saves-aside/").expect("the folder on the card");
    let folder = &card[at..];
    folder[..folder.find('"').expect("its end")].to_string()
}

async fn type_made_up(app: &mut Driven) {
    let ticket = app.model.modal().expect("the screen").ticket();
    let press = app.press(ticket);
    app.model.type_name(ticket, "Made Up", press);
}

#[test]
fn a_rollback_goes_on_when_the_clock_ticked_since_its_card_and_copies_where_it_said() {
    if !isolated(
        "a_rollback_goes_on_when_the_clock_ticked_since_its_card_and_copies_where_it_said",
        false,
    ) {
        return;
    }
    rollback_game();
    run(async {
        let mut app = Driven::new().await;
        let folder = rollback_to_typed(&mut app).await;
        // The folder's name has the time to the second.
        tokio::time::sleep(Duration::from_millis(2100)).await;
        type_made_up(&mut app).await;
        app.until("the rollback", |d| {
            d.model.jobs().ids().next().is_some() && !d.model.backend().actions().busy()
        })
        .await;
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
        let aside = root().join(folder.replace("~/gogo/", ""));
        assert_eq!(
            std::fs::read(aside.join("game").join("data")).ok(),
            Some(b"new".to_vec())
        );
    });
}

#[test]
fn a_rollback_whose_saves_changed_since_its_card_shows_a_new_card() {
    if !isolated(
        "a_rollback_whose_saves_changed_since_its_card_shows_a_new_card",
        false,
    ) {
        return;
    }
    rollback_game();
    run(async {
        let mut app = Driven::new().await;
        let first = rollback_to_typed(&mut app).await;
        std::fs::write(
            root().join("games").join(ID).join("game").join("more"),
            b"x",
        )
        .expect("another save");
        type_made_up(&mut app).await;
        app.until("a new card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let card = format!("{:?}", app.model.modal());
        assert!(card.contains("can't attribute"), "{card}");
        // Nothing ran, and the card still names the folder the first one did.
        assert!(card.contains(&first), "{first}: {card}");
        assert_eq!(
            std::fs::read(root().join("games").join(ID).join("game").join("data")).ok(),
            Some(b"new".to_vec())
        );
    });
}

#[test]
fn a_rollback_never_copies_into_a_folder_that_exists() {
    if !isolated("a_rollback_never_copies_into_a_folder_that_exists", false) {
        return;
    }
    rollback_game();
    run(async {
        let mut app = Driven::new().await;
        let folder = rollback_to_typed(&mut app).await;
        let taken = root().join(folder.replace("~/gogo/", ""));
        std::fs::create_dir_all(&taken).expect("a clash");
        std::fs::write(taken.join("keep"), b"mine").expect("a file");
        type_made_up(&mut app).await;
        // The name moved on, so the card is asked again, and nothing ran.
        app.until("a new card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        assert!(!format!("{:?}", app.model.modal()).contains(&format!("{folder}\"")));
        assert_eq!(
            std::fs::read(taken.join("keep")).ok(),
            Some(b"mine".to_vec())
        );
        assert!(!taken.join("game").exists());
    });
}

#[test]
fn a_rollback_that_stopped_part_way_is_finished_first() {
    if !isolated("a_rollback_that_stopped_part_way_is_finished_first", false) {
        return;
    }
    build_game();
    let data = root().join("games").join(ID).join("game").join("data");
    std::fs::write(&data, b"old").expect("a file");
    let (backends, _) = Stub.snapshots();
    snapshots::create(ID, &backends, Some("before")).expect("a snapshot");
    std::fs::write(&data, b"new").expect("a change");
    let options = RollbackOptions {
        fail_at: Some(RbStep::Staged),
        ..RollbackOptions::default()
    };
    let Ok(rollback::Planned::Plan(plan)) = rollback::plan(ID, &backends, 1, &options) else {
        panic!("no plan");
    };
    rollback::rollback(ID, &backends, 1, &plan, &options).expect_err("stopped part way");
    assert!(rollback::pending(ID));
    run(async {
        let mut app = Driven::new().await;
        app.invoke(
            "snapshot.rollback",
            &[("n", Value::Num(1.0)), ("drop_saves", Value::Bool(false))],
        );
        let card = app.confirm().await;
        assert!(card.contains("Finish the interrupted rollback"), "{card}");
        // Finishing a rollback names no folder: no time is pinned for its card.
        assert!(app.model.backend().actions().pins.is_empty());
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        let ticket = app.model.modal().expect("the screen").ticket();
        let press = app.press(ticket);
        app.model.type_name(ticket, "Made Up", press);
        app.until("it is finished", |d| {
            !rollback::pending(ID) && !d.model.backend().actions().busy()
        })
        .await;
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
    });
}

#[test]
fn closing_cancels_a_snapshot_that_waits_and_takes_nothing() {
    if !isolated(
        "closing_cancels_a_snapshot_that_waits_and_takes_nothing",
        false,
    ) {
        return;
    }
    build_game();
    run(async {
        let mut app = Driven::new().await;
        // A download of the game holds it.
        let mut download = app.model.backend().downloads().lease(10);
        download.turn().await;
        app.invoke("snapshot.create", &[]);
        app.answer(text_answer("never")).await;
        app.confirm().await;
        app.until("a job", |d| d.model.jobs().ids().next().is_some())
            .await;
        // Its settings wait too.
        app.invoke("runner.set_renderer", &[("renderer", Value::str("dxvk"))]);
        let said = app.error().await;
        assert!(said.contains("busy"), "{said}");
        let actions = app.model.backend().actions();
        tokio::time::timeout(Duration::from_secs(20), actions.shutdown())
            .await
            .expect("closed");
        drop(download);
        assert!(listed().is_empty(), "{:?}", listed());
    });
}

#[test]
fn a_setter_that_cant_run_says_so_and_writes_nothing() {
    if !isolated("a_setter_that_cant_run_says_so_and_writes_nothing", false) {
        return;
    }
    run(async {
        let mut app = Driven::new().await;
        // Not built: the write is refused once the machine is read.
        std::fs::create_dir_all(root()).expect("a data root");
        let before = tree(&root());
        app.invoke("runner.set_renderer", &[("renderer", Value::str("dxvk"))]);
        let said = app.error().await;
        assert!(said.contains("Not set up"), "{said}");
        app.invoke("runner.set_galaxy", &[("setting", Value::str("off"))]);
        let said = app.error().await;
        assert!(said.contains("Not set up"), "{said}");
        assert_eq!(tree(&root()), before);

        build_game();
        let mut app = Driven::new().await;
        let before = tree(&root());
        // A skin can only name what the selects offer: no path, no free text (S3).
        for (action, arg, v) in [
            ("runner.set_renderer", "renderer", "path:/somewhere"),
            ("runner.set_renderer", "renderer", "custom path"),
            ("runner.set_runtime", "runtime", "path:/somewhere/proton"),
            ("runner.set_runtime", "runtime", "no-such-runtime"),
        ] {
            app.invoke(action, &[(arg, Value::str(v))]);
            let said = app.error().await;
            assert!(!said.contains("somewhere"), "{said}");
        }
        app.written().await;
        assert_eq!(tree(&root()), before);
    });
}

/// A built game whose launcher was made. Its menu entry is there only if `listed`.
fn removable(gogid: &str, listed: bool) {
    let dir = root().join("games").join(gogid);
    std::fs::create_dir_all(dir.join("game")).expect("the game dir");
    std::fs::create_dir_all(dir.join("prefix")).expect("the prefix");
    std::fs::write(
        dir.join("gogo-launch.toml"),
        format!(
            "schema = {}\ngogid = \"{gogid}\"\ntitle = \"Made Up {gogid}\"\n\
             runtime = \"ge-proton\"\nrenderer = \"wined3d\"\nexe = 'C:\\GOG\\Game\\game.exe'\n\
             workdir = 'C:\\GOG\\Game'\n[gogo]\npath = \"/usr/bin/gogo\"\nstate = \"/nowhere\"\n",
            gogo::macapp::launch::SCHEMA
        ),
    )
    .expect("gogo-launch.toml");
    std::fs::write(dir.join("launch.sh"), "#!/bin/sh\n").expect("a launcher");
    std::fs::write(dir.join("prefix/save"), "slot 1").expect("a save");
    let over = gogo::macapp::compat::user_path(gogid);
    std::fs::create_dir_all(over.parent().expect("a folder")).expect("the folder");
    std::fs::write(over, "schema = 1\n").expect("settings");
    if listed {
        let entry = gogo::linuxapp::game::desktop_path(gogid);
        std::fs::create_dir_all(entry.parent().expect("a folder")).expect("the folder");
        std::fs::write(entry, "[Desktop Entry]\n").expect("a menu entry");
    }
}

fn there(gogid: &str) -> bool {
    root().join("games").join(gogid).exists()
}

fn done(d: &Driven, jobs: usize) -> bool {
    let table = d.model.jobs();
    table.ids().count() == jobs
        && table.ids().all(|id| {
            table
                .status(id)
                .is_some_and(|s| s.state == JobState::Done && s.kind == JobKind::Remove)
        })
}

#[test]
fn removing_a_game_asks_for_its_title_and_takes_its_prefix() {
    if !isolated(
        "removing_a_game_asks_for_its_title_and_takes_its_prefix",
        false,
    ) {
        return;
    }
    removable(ID, true);
    run(async {
        let mut app = Driven::new().await;
        let before = tree(&root());
        let invoke = [("keep_override", Value::Bool(false))];
        // This test's own process stands in for a running launcher.
        let pid = std::process::id();
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("a stat");
        let (_, rest) = stat.rsplit_once(") ").expect("the fields");
        let start = rest.split_whitespace().nth(19).expect("a start time");
        let record = root().join("games").join(ID).join(".launchers");
        std::fs::create_dir_all(&record).expect("the records");
        std::fs::write(record.join(pid.to_string()), start).expect("a record");
        app.invoke("game.remove", &invoke);
        let said = app.error().await;
        assert_eq!(said, "The game is running: Quit it first.");
        std::fs::remove_dir_all(&record).expect("removed");
        assert_eq!(tree(&root()), before, "nothing changed");

        app.invoke("game.remove", &invoke);
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let card = format!("{:?}", app.model.modal());
        assert!(card.contains("prefix and saves"), "{card}");
        assert!(card.contains("your settings for it"), "{card}");
        assert_eq!(tree(&root()), before, "a plan writes nothing");
        app.confirm().await;
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        let Some(Modal::Strong {
            ticket, strength, ..
        }) = app.model.modal()
        else {
            unreachable!("just seen");
        };
        assert_eq!(strength, &Strength::Typed("Made Up 10".to_string()));
        app.model.cancel(ticket);
        app.model.pump();
        assert_eq!(tree(&root()), before, "a cancel changes nothing");

        app.invoke("game.remove", &invoke);
        app.confirm().await;
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        let ticket = app.model.modal().expect("the confirmation").ticket();
        let press = app.press(ticket);
        app.model.type_name(ticket, "Made Up 10", press);
        app.until("the job", |d| done(d, 1)).await;
        assert!(!there(ID));
        assert!(!gogo::macapp::compat::user_path(ID).exists());
        assert!(!gogo::linuxapp::game::desktop_path(ID).exists());
        // No resume and no retry of a removal.
        assert!(!app.model.jobs().ids().any(|id| {
            app.model
                .jobs()
                .status(id)
                .is_some_and(|s| s.state != JobState::Done)
        }));
    });
}

#[test]
fn pruning_takes_the_games_without_a_menu_entry_after_a_hold() {
    if !isolated(
        "pruning_takes_the_games_without_a_menu_entry_after_a_hold",
        false,
    ) {
        return;
    }
    removable("11", true);
    run(async {
        let mut app = Driven::new().await;
        let prune = |app: &mut Driven| {
            let action = actions::action("apps.prune_orphaned").expect("an action");
            let invocation = Invocation::new(action).arg("keep_override", Value::Bool(true));
            let event = app.event();
            app.model.invoke(&invocation, event);
            app.model.pump();
        };
        prune(&mut app);
        let said = app.error().await;
        assert!(said.starts_with("Nothing to prune"), "{said}");

        removable(ID, false);
        removable("12", false);
        let mut app = Driven::new().await;
        prune(&mut app);
        let card = app.confirm().await;
        assert!(
            card.contains("Made Up 10") && card.contains("Made Up 12"),
            "{card}"
        );
        assert!(!card.contains("Made Up 11"), "{card}");
        assert!(card.contains("settings for it are kept"), "{card}");
        app.until("the hold", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        let Some(Modal::Strong {
            ticket, strength, ..
        }) = app.model.modal()
        else {
            unreachable!("just seen");
        };
        assert_eq!(strength, &Strength::Hold);
        assert!(there(ID) && there("12"), "nothing yet");
        let press = app.press(ticket);
        app.model.hold_start(ticket, press);
        app.model.tick(press.at + HOLD);
        app.until("a job each", |d| done(d, 2)).await;
        assert!(!there(ID) && !there("12") && there("11"));
        assert!(gogo::macapp::compat::user_path(ID).exists(), "kept");
    });
}

#[test]
fn a_removal_waits_for_nothing_and_a_changed_card_is_shown_again() {
    if !isolated(
        "a_removal_waits_for_nothing_and_a_changed_card_is_shown_again",
        false,
    ) {
        return;
    }
    removable(ID, true);
    run(async {
        let mut app = Driven::new().await;
        let invoke = [("keep_override", Value::Bool(false))];
        // A job of the game in the queue: no removal.
        let mut held = app.model.backend().downloads().lease(10);
        held.turn().await;
        app.invoke("snapshot.create", &[]);
        app.answer(text_answer("mine")).await;
        app.confirm().await;
        app.until("the job", |d| d.model.jobs().ids().count() == 1)
            .await;
        app.invoke("game.remove", &invoke);
        let said = app.error().await;
        assert!(said.starts_with("The game is busy"), "{said}");
        let job = app.model.jobs().ids().next().expect("a job").clone();
        app.model.cancel_job(&job);
        drop(held);

        // Saves set aside after the card, before the title is typed: asked anew.
        app.invoke("game.remove", &invoke);
        app.confirm().await;
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        std::fs::create_dir_all(root().join("saves-aside/10/now")).expect("saves aside");
        let ticket = app.model.modal().expect("the confirmation").ticket();
        let press = app.press(ticket);
        app.model.type_name(ticket, "Made Up 10", press);
        app.until("the card again", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        assert!(there(ID), "nothing went");
    });
}

/// A game that can be moved, and a library beside gogo's own folder.
fn movable() -> PathBuf {
    removable(ID, true);
    std::fs::write(
        root().join("games").join(ID).join("launch.conf"),
        "PREFIX=games/10/prefix\n",
    )
    .expect("launch.conf");
    let library = root().parent().expect("the home").join("library");
    std::fs::create_dir_all(&library).expect("a library");
    library
}

fn lives_in() -> PathBuf {
    GameDirs::for_game(ID).expect("the game").root
}

fn moved(d: &Driven, jobs: usize) -> bool {
    let table = d.model.jobs();
    table.ids().count() == jobs
        && table.ids().all(|id| {
            table
                .status(id)
                .is_some_and(|s| s.state == JobState::Done && s.kind == JobKind::Move)
        })
}

#[test]
fn a_game_moves_to_the_chosen_folder_and_back() {
    if !isolated("a_game_moves_to_the_chosen_folder_and_back", false) {
        return;
    }
    let library = movable();
    let games = root().join("games").join(ID);
    run(async {
        let mut app = Driven::new().await;
        let before = tree(&root());
        let to = |target: &str| [("target", Value::str(target))];
        app.invoke("game.move", &to("default"));
        let said = app.error().await;
        assert!(said.ends_with("The game is already there."), "{said}");

        app.invoke("game.move", &to("chosen"));
        let asked = app
            .answer(|_| PromptAnswer::Text("not/whole".to_string()))
            .await;
        assert!(matches!(asked, PromptSpec::Folder { .. }), "{asked:?}");
        let said = app.error().await;
        assert!(said.ends_with("Give the folder's whole path."), "{said}");

        // What the desktop's chooser picked answers the same question, with no press.
        app.invoke("game.move", &to("chosen"));
        app.until("the question", |d| {
            matches!(d.model.modal(), Some(Modal::Prompt { .. }))
        })
        .await;
        let ticket = app.model.modal().expect("the question").ticket();
        let path = library.display().to_string();
        assert_eq!(app.model.folder_chosen(ticket, path), Outcome::Accepted);
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        assert_eq!(tree(&root()), before, "a plan writes nothing");
        assert!(!library.join(ID).exists());
        let card = app.confirm().await;
        assert!(card.contains("A rename"), "{card}");
        app.until("the move", |d| moved(d, 1)).await;
        assert_eq!(lives_in(), library.join(ID));
        assert!(library.join(ID).join("prefix/save").is_file());
        assert!(!games.exists());

        app.invoke("game.move", &to("default"));
        app.confirm().await;
        app.until("the move back", |d| moved(d, 2)).await;
        assert_eq!(lives_in(), games);
    });
}

#[test]
fn a_move_across_filesystems_asks_for_the_title() {
    if !isolated("a_move_across_filesystems_asks_for_the_title", false) {
        return;
    }
    let library = movable();
    std::fs::write(marker("across"), b"").expect("a marker");
    let games = root().join("games").join(ID);
    run(async {
        let mut app = Driven::new().await;
        let before = tree(&root());
        app.invoke("game.move", &[("target", Value::str("chosen"))]);
        let path = library.display().to_string();
        app.answer(move |_| PromptAnswer::Text(path)).await;
        let card = app.confirm().await;
        assert!(card.contains("A copy"), "{card}");
        app.until("the typed confirmation", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        let Some(Modal::Strong {
            ticket, strength, ..
        }) = app.model.modal()
        else {
            unreachable!("just seen");
        };
        assert_eq!(strength, &Strength::Typed("Made Up 10".to_string()));
        assert_eq!(tree(&root()), before, "nothing yet");
        let press = app.press(ticket);
        app.model.type_name(ticket, "Made Up 10", press);
        app.until("the move", |d| moved(d, 1)).await;
        assert_eq!(lives_in(), library.join(ID));
        assert!(library.join(ID).join("prefix/save").is_file());
        assert!(!games.exists(), "the old place goes");
    });
}

const TREE: &str = "Made Up";

fn game_file(rel: &str) -> PathBuf {
    root().join("games").join(ID).join(rel)
}

/// A built depot-lane game on build `B1`, with its depot cache.
fn updatable(dlc: bool) {
    build_game();
    on_b1(ID, dlc);
}

/// Put the built game `id` on build `B1` of the depot lane, with its cache.
fn on_b1(id: &str, dlc: bool) {
    use gogo::gog::{content, depot};
    let dir = root().join("games").join(id);
    std::fs::create_dir_all(dir.join("game")).expect("the game dir");
    std::fs::write(dir.join("game/data.pak"), b"data of B1").expect("a file");
    let dlcs = if dlc {
        vec![content::DlcRow {
            id: 777_001,
            title: "Extra Pack".to_string(),
            build_id: Some("B1".to_string()),
            version: Some("1.0".to_string()),
            added: None,
        }]
    } else {
        Vec::new()
    };
    let held: Vec<String> = dlcs.iter().map(|d| d.id.to_string()).collect();
    content::write(
        &dir,
        &content::Content {
            schema: 1,
            lane: content::Lane::Depot,
            build_id: Some("B1".to_string()),
            version: Some("1.0".to_string()),
            branch: None,
            language: Some("en-US".to_string()),
            dlc: dlcs,
        },
    )
    .expect("content.toml");
    let cache = depot::default_cache_dir()
        .expect("a cache dir")
        .join("depot")
        .join(id);
    std::fs::create_dir_all(cache.join(TREE)).expect("the cache");
    std::fs::write(cache.join(TREE).join("data.pak"), b"data of B1").expect("a file");
    depot::write_record(&cache, "B1", "en-US", &held).expect("the record");
}

fn installed_build() -> String {
    gogo::gog::content::load(&game_file(""))
        .expect("content.toml")
        .expect("there")
        .build_id
        .expect("a build")
}

fn first_job(d: &Driven) -> Option<gogo_gui_model::JobStatus> {
    let id = d.model.jobs().ids().next()?.clone();
    d.model.jobs().status(&id).cloned()
}

fn job_is(d: &Driven, state: JobState) -> bool {
    first_job(d).is_some_and(|j| j.state == state)
}

/// Wait for the typed confirmation and type the title.
async fn type_title(app: &mut Driven) {
    app.until("the typed confirmation", |d| {
        matches!(d.model.modal(), Some(Modal::Strong { .. }))
    })
    .await;
    let Some(Modal::Strong {
        ticket, strength, ..
    }) = app.model.modal()
    else {
        unreachable!("just seen");
    };
    assert_eq!(strength, &Strength::Typed("Made Up".to_string()));
    let press = app.press(ticket);
    app.model.type_name(ticket, "Made Up", press);
    app.model.pump();
}

/// Plan `action` and give the card, then cancel it.
async fn card(app: &mut Driven, args: &[(&str, Value)]) -> String {
    app.invoke("game.update", args);
    app.until("a plan card", |d| {
        matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
    })
    .await;
    let Some(Modal::PlanCard { ticket, plan, .. }) = app.model.modal() else {
        unreachable!("just seen");
    };
    let said = format!("{plan:?}");
    app.model.cancel(ticket);
    app.model.pump();
    said
}

#[test]
fn an_update_asks_on_its_card_and_lays_the_new_build() {
    if !isolated("an_update_asks_on_its_card_and_lays_the_new_build", false) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        let before = tree(&root().join("games"));
        let said = card(&mut app, &[]).await;
        assert!(said.contains("Update Made Up to 1.1?"), "{said}");
        assert!(said.contains("From 1.0 to 1.1"), "{said}");
        assert_eq!(
            tree(&root().join("games")),
            before,
            "a cancel changes nothing"
        );
        assert!(app.model.jobs().ids().next().is_none());

        app.invoke("game.update", &[]);
        app.confirm().await;
        app.until("the update done", |d| job_is(d, JobState::Done))
            .await;
        let job = first_job(&app).expect("the job");
        assert_eq!(job.kind, JobKind::Update);
        assert!(
            job.steps.iter().any(|s| s.name == "Updated to 1.1"),
            "{:?}",
            job.steps
        );
        assert_eq!(installed_build(), "B2");
        assert_eq!(
            std::fs::read(game_file("game/data.pak")).expect("the file"),
            b"data of B2"
        );
    });
}

#[test]
fn a_downgrade_and_a_removed_dlc_ask_for_the_title() {
    if !isolated("a_downgrade_and_a_removed_dlc_ask_for_the_title", false) {
        return;
    }
    updatable(true);
    run(async {
        let mut app = Driven::new().await;
        let said = card(&mut app, &[]).await;
        assert!(
            said.contains("DLC the new build lacks: Extra Pack"),
            "{said}"
        );
        assert!(said.contains("may not load without it"), "{said}");
        let down = card(&mut app, &[("build", Value::str("B0"))]).await;
        assert!(down.contains("may be, an older build"), "{down}");
        assert_eq!(installed_build(), "B1");

        app.invoke("game.update", &[]);
        app.confirm().await;
        type_title(&mut app).await;
        app.until("the update done", |d| job_is(d, JobState::Done))
            .await;
        let content = gogo::gog::content::load(&game_file(""))
            .expect("content.toml")
            .expect("there");
        assert!(content.dlc.is_empty(), "{:?}", content.dlc);
    });
}

#[test]
fn a_plan_that_changed_since_the_card_is_shown_again() {
    if !isolated("a_plan_that_changed_since_the_card_is_shown_again", false) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        app.invoke("game.update", &[]);
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let first = app.model.modal().expect("the card").ticket();
        // The installed version is renamed behind the card.
        let mut content = gogo::gog::content::load(&game_file(""))
            .expect("content.toml")
            .expect("there");
        content.branch = Some("beta".to_string());
        gogo::gog::content::write(&game_file(""), &content).expect("written");
        let press = app.press(first);
        app.model.confirm(first, press);
        app.until("the new card", |d| {
            d.model.modal().is_some_and(|m| m.ticket() != first)
        })
        .await;
        assert!(app.model.jobs().ids().next().is_none(), "nothing runs");
    });
}

#[test]
fn a_dlc_renamed_since_the_card_shows_the_card_again() {
    if !isolated("a_dlc_renamed_since_the_card_shows_the_card_again", false) {
        return;
    }
    updatable(true);
    run(async {
        let mut app = Driven::new().await;
        app.invoke("game.update", &[]);
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let first = app.model.modal().expect("the card").ticket();
        let mut content = gogo::gog::content::load(&game_file(""))
            .expect("content.toml")
            .expect("there");
        content.dlc[0].title = "Another Pack".to_string();
        gogo::gog::content::write(&game_file(""), &content).expect("written");
        let press = app.press(first);
        app.model.confirm(first, press);
        app.until("the new card", |d| {
            d.model.modal().is_some_and(|m| m.ticket() != first)
        })
        .await;
        assert!(app.model.jobs().ids().next().is_none(), "nothing runs");
    });
}

#[test]
fn a_download_can_be_stopped_and_is_not_taken_up_by_itself() {
    if !isolated(
        "a_download_can_be_stopped_and_is_not_taken_up_by_itself",
        false,
    ) {
        return;
    }
    updatable(false);
    std::fs::write(marker("slow"), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        app.invoke("game.update", &[]);
        app.confirm().await;
        app.until("the download", |_| marker("downloading").is_file())
            .await;
        assert!(first_job(&app).expect("the job").stoppable);
        // Its download says its bytes (#960); one look gives no rate yet.
        app.until("the bytes", |d| {
            first_job(d).is_some_and(|j| (j.bytes, j.total) == (Some(3), Some(12)))
        })
        .await;
        assert_eq!(first_job(&app).expect("the job").rate, None);
        // While it runs, nothing else changes the game.
        app.invoke("game.update", &[]);
        let said = app.error().await;
        assert!(said.contains("busy"), "{said}");

        let id = app.model.jobs().ids().next().expect("the job").clone();
        let invocation = Invocation::new(actions::action("job.cancel").expect("an action"))
            .arg("job", Value::str(id.as_str()));
        let event = app.event();
        app.model.invoke(&invocation, event);
        app.until("stopped", |d| job_is(d, JobState::Cancelled))
            .await;
        assert_eq!(installed_build(), "B1");
        // The card says the stopped download goes on.
        let said = card(&mut app, &[]).await;
        assert!(said.contains("Continues a download that stopped"), "{said}");
    });
}

#[test]
fn what_cannot_be_updated_is_refused_in_the_apps_words() {
    if !isolated("what_cannot_be_updated_is_refused_in_the_apps_words", false) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        std::fs::write(marker("offline"), b"").expect("a marker");
        app.invoke("game.update", &[]);
        let said = app.error().await;
        assert!(said.contains("GOG could not be reached"), "{said}");
        assert!(!said.contains("secret"), "{said}");
        std::fs::remove_file(marker("offline")).expect("back");

        app.invoke("game.update", &[("build", Value::str("9.9"))]);
        let said = app.error().await;
        assert!(said.contains("no such build"), "{said}");

        // A failed download says nothing of core's, and keeps the game.
        std::fs::write(marker("fail"), b"").expect("a marker");
        app.invoke("game.update", &[]);
        app.confirm().await;
        let said = app.error().await;
        assert!(said.contains("The game was not updated"), "{said}");
        assert!(!said.contains("secret"), "{said}");
        assert_eq!(installed_build(), "B1");

        // Up to date: said, and nothing runs.
        std::fs::write(marker("up-to-date"), b"").expect("a marker");
        std::fs::remove_file(marker("fail")).expect("gone");
        std::fs::remove_file(game_file("update-download.json")).expect("the record");
        let jobs = app.model.jobs().ids().count();
        app.invoke("game.update", &[]);
        let said = app.error().await;
        assert!(said.contains("Already up to date"), "{said}");
        assert_eq!(app.model.jobs().ids().count(), jobs);
    });
}

/// A Cancel that arrives once the download is whole lays the build anyway.
fn stopped_at_the_end(untold: bool) {
    updatable(false);
    std::fs::write(marker("stop-at-end"), b"").expect("a marker");
    if untold {
        std::fs::write(marker("untold"), b"").expect("a marker");
    }
    run(async {
        let mut app = Driven::new().await;
        app.invoke("game.update", &[]);
        app.confirm().await;
        app.until("the update done", |d| job_is(d, JobState::Done))
            .await;
        assert_eq!(installed_build(), "B2");
        assert!(!game_file("dlc-journal.json").exists());
    });
}

#[test]
fn a_stop_after_the_download_is_whole_is_ignored() {
    if !isolated("a_stop_after_the_download_is_whole_is_ignored", false) {
        return;
    }
    stopped_at_the_end(false);
}

#[test]
fn a_stop_is_ignored_when_only_the_record_says_the_download_is_whole() {
    if !isolated(
        "a_stop_is_ignored_when_only_the_record_says_the_download_is_whole",
        false,
    ) {
        return;
    }
    stopped_at_the_end(true);
}

/// Plan `action`, confirm its card, and wait for the next job to be done.
async fn settle(app: &mut Driven, action: &str) -> String {
    let jobs = app.model.jobs().ids().count();
    app.invoke(action, &[]);
    let said = app.confirm().await;
    app.until("the job", |d| {
        d.model.jobs().ids().count() > jobs
            && d.model
                .jobs()
                .ids()
                .filter_map(|id| d.model.jobs().status(id))
                .all(|j| j.state.is_terminal())
    })
    .await;
    said
}

/// Run an update whose lay breaks off, leaving it half laid.
async fn break_off(app: &mut Driven) {
    std::fs::write(marker("break-lay"), b"").expect("a marker");
    app.invoke("game.update", &[]);
    app.confirm().await;
    let said = app.error().await;
    assert!(said.contains("Finish or undo"), "{said}");
    std::fs::remove_file(marker("break-lay")).expect("gone");
    assert!(game_file("dlc-journal.json").is_file());
}

#[test]
fn a_half_laid_update_is_finished_from_the_app() {
    if !isolated("a_half_laid_update_is_finished_from_the_app", false) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        app.invoke("game.update_finish", &[]);
        let said = app.error().await;
        assert!(said.contains("No update to settle"), "{said}");
        break_off(&mut app).await;
        // Nothing but finish and undo takes it on.
        app.invoke("game.update", &[]);
        let said = app.error().await;
        assert!(said.contains("stopped part way"), "{said}");
        let before = tree(&root().join("games"));
        app.invoke("game.update_finish", &[]);
        app.until("a plan card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let ticket = app.model.modal().expect("the card").ticket();
        app.model.cancel(ticket);
        app.model.pump();
        assert_eq!(
            tree(&root().join("games")),
            before,
            "a cancel changes nothing"
        );

        let said = settle(&mut app, "game.update_finish").await;
        assert!(said.contains("Finish the update of Made Up?"), "{said}");
        assert_eq!(installed_build(), "B2");
        assert!(!game_file("dlc-journal.json").exists());
        assert_eq!(
            std::fs::read(game_file("game/data.pak")).expect("the file"),
            b"data of B2"
        );
    });
}

#[test]
fn a_dlc_change_that_stopped_is_not_called_an_update() {
    if !isolated("a_dlc_change_that_stopped_is_not_called_an_update", false) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        break_off(&mut app).await;
        // The same journal as a DLC add leaves it: of no `update` kind.
        let path = game_file("dlc-journal.json");
        let journal = std::fs::read_to_string(&path).expect("the journal");
        assert!(journal.contains("\"update\""), "{journal}");
        std::fs::write(&path, journal.replace("\"update\"", "null")).expect("written");
        for action in ["game.update", "game.update_finish"] {
            app.invoke(action, &[]);
            let said = app.error().await;
            assert!(said.contains("DLC change"), "{action}: {said}");
            assert!(said.contains("DLC tab"), "{action}: {said}");
        }
    });
}

#[test]
fn a_half_laid_update_is_undone_from_the_app() {
    if !isolated("a_half_laid_update_is_undone_from_the_app", false) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        break_off(&mut app).await;
        let said = settle(&mut app, "game.update_undo").await;
        assert!(said.contains("can't be updated in place"), "{said}");
        assert_eq!(installed_build(), "B1");
        assert_eq!(
            std::fs::read(game_file("game/data.pak")).expect("the file"),
            b"data of B1"
        );
        for gone in ["dlc-journal.json", "update-download.json"] {
            assert!(!game_file(gone).exists(), "{gone}");
        }
        // As the card said: in place no more.
        app.invoke("game.update", &[]);
        let said = app.error().await;
        assert!(said.contains("Set the game up again"), "{said}");
    });
}

#[test]
fn finishing_a_lay_that_takes_dlc_out_asks_for_the_title() {
    if !isolated(
        "finishing_a_lay_that_takes_dlc_out_asks_for_the_title",
        false,
    ) {
        return;
    }
    updatable(true);
    run(async {
        let mut app = Driven::new().await;
        std::fs::write(marker("break-lay"), b"").expect("a marker");
        app.invoke("game.update", &[]);
        app.confirm().await;
        type_title(&mut app).await;
        let said = app.error().await;
        assert!(said.contains("Finish or undo"), "{said}");
        std::fs::remove_file(marker("break-lay")).expect("gone");

        app.invoke("game.update_finish", &[]);
        let said = app.confirm().await;
        assert!(said.contains("DLC: Extra Pack"), "{said}");
        type_title(&mut app).await;
        app.until("the update finished", |d| {
            d.model
                .jobs()
                .ids()
                .filter_map(|id| d.model.jobs().status(id))
                .any(|j| j.state == JobState::Done)
        })
        .await;
        assert_eq!(installed_build(), "B2");
    });
}

#[test]
fn a_busy_game_is_neither_finished_nor_undone() {
    if !isolated("a_busy_game_is_neither_finished_nor_undone", false) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        // A snapshot job of the game waits behind a download of it.
        let mut download = app.model.backend().downloads().lease(10);
        download.turn().await;
        app.invoke("snapshot.create", &[]);
        app.answer(|_| PromptAnswer::Text(String::new())).await;
        app.confirm().await;
        app.until("the waiting job", |d| d.model.jobs().ids().count() == 1)
            .await;
        for action in ["game.update", "game.update_finish", "game.update_undo"] {
            app.invoke(action, &[]);
            let said = app.error().await;
            assert!(said.contains("busy"), "{action}: {said}");
        }
    });
}

fn rows(app: &Driven) -> Vec<Value> {
    let key = gogo_gui_model::SourceKey::new("updates", &[]).expect("a key");
    match app.model.value(&key) {
        Some(Value::List(rows)) => rows.to_vec(),
        _ => Vec::new(),
    }
}

#[test]
fn a_check_finds_the_newer_build_and_what_it_costs() {
    if !isolated("a_check_finds_the_newer_build_and_what_it_costs", false) {
        return;
    }
    updatable(true);
    run(async {
        let mut app = Driven::new().await;
        let key = gogo_gui_model::SourceKey::new("updates", &[]).expect("a key");
        app.model.watch(&key);
        app.until("the row", |d| rows(d).len() == 1).await;
        assert_eq!(field(&rows(&app)[0], "state"), &Value::str("not_checked"));

        std::fs::write(marker("offline"), b"").expect("a marker");
        let check = Invocation::new(actions::action("updates.check").expect("an action"));
        let event = app.event();
        app.model.invoke(&check, event);
        let said = app.error().await;
        assert!(said.contains("1 game could not be checked"), "{said}");
        assert!(!said.contains("secret"), "{said}");
        std::fs::remove_file(marker("offline")).expect("back");

        let event = app.event();
        app.model.invoke(&check, event);
        app.until("the update found", |d| {
            rows(d)
                .first()
                .is_some_and(|r| field(r, "removes_dlc") == &Value::Bool(true))
        })
        .await;
        let row = &rows(&app)[0];
        assert_eq!(field(row, "state"), &Value::str("available"));
        assert_eq!(field(row, "to"), &Value::str("1.1"));
        assert!(matches!(field(row, "size"), Value::Num(_)), "{row:?}");
        assert_eq!(installed_build(), "B1", "a check changes no game");
    });
}

/// Run `updates.check` and wait until the one row is `done`.
async fn checked(app: &mut Driven, done: impl Fn(&Value) -> bool) {
    let check = Invocation::new(actions::action("updates.check").expect("an action"));
    let key = gogo_gui_model::SourceKey::new("updates", &[]).expect("a key");
    app.model.watch(&key);
    let event = app.event();
    app.model.invoke(&check, event);
    app.until("the row", |d| rows(d).first().is_some_and(&done))
        .await;
}

#[test]
fn what_a_check_found_holds_only_for_the_build_it_was_found_from() {
    if !isolated(
        "what_a_check_found_holds_only_for_the_build_it_was_found_from",
        false,
    ) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        checked(&mut app, |r| matches!(field(r, "size"), Value::Num(_))).await;
        // Another build is installed behind the app's back.
        let mut content = gogo::gog::content::load(&game_file(""))
            .expect("content.toml")
            .expect("there");
        content.build_id = Some("B0".to_string());
        gogo::gog::content::write(&game_file(""), &content).expect("written");
        gogo_gui_model::Backend::opened(app.model.backend_mut(), "updates");
        app.until("the size gone", |d| {
            rows(d)
                .first()
                .is_some_and(|r| field(r, "size") == &Value::Null)
        })
        .await;
    });
}

#[test]
fn what_a_check_found_matches_a_build_with_no_version_name() {
    if !isolated(
        "what_a_check_found_matches_a_build_with_no_version_name",
        false,
    ) {
        return;
    }
    updatable(false);
    run(async {
        let mut app = Driven::new().await;
        checked(&mut app, |r| matches!(field(r, "size"), Value::Num(_))).await;
        let list = gogo::state::cache::cache_dir()
            .join("builds/windows")
            .join(format!("{ID}.json"));
        let text = std::fs::read_to_string(&list).expect("the list");
        assert!(text.contains("\"1.1\""), "{text}");
        std::fs::write(&list, text.replace("\"1.1\"", "\"\"")).expect("written");
        gogo_gui_model::Backend::opened(app.model.backend_mut(), "updates");
        app.until("the build by its id", |d| {
            rows(d).first().is_some_and(|r| {
                field(r, "to") == &Value::str("B2") && matches!(field(r, "size"), Value::Num(_))
            })
        })
        .await;
    });
}

#[test]
fn a_check_of_an_offline_installer_game_keeps_its_catalog_entry() {
    if !isolated(
        "a_check_of_an_offline_installer_game_keeps_its_catalog_entry",
        false,
    ) {
        return;
    }
    updatable(false);
    let mut content = gogo::gog::content::load(&game_file(""))
        .expect("content.toml")
        .expect("there");
    content.lane = gogo::gog::content::Lane::Installer;
    content.build_id = None;
    gogo::gog::content::write(&game_file(""), &content).expect("written");
    run(async {
        let mut app = Driven::new().await;
        let kept = gogo::state::cache::product_path(ID.parse().expect("a number"));
        assert!(!kept.exists());
        let check = Invocation::new(actions::action("updates.check").expect("an action"));
        let event = app.event();
        app.model.invoke(&check, event);
        app.until("the entry kept", |_| kept.exists()).await;
        app.model.pump();
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
    });
}

fn apply_all(app: &mut Driven) {
    let invocation = Invocation::new(actions::action("updates.apply_all").expect("an action"));
    let event = app.event();
    app.model.invoke(&invocation, event);
    app.model.pump();
}

#[test]
fn update_all_takes_the_known_updates_on_one_card() {
    if !isolated("update_all_takes_the_known_updates_on_one_card", false) {
        return;
    }
    updatable(true);
    run(async {
        let mut app = Driven::new().await;
        // Nothing known yet: nothing to do, and nothing said.
        assert_eq!(app.update_all_outcome().await, UpdateAll::NothingToDo);
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());

        let check = Invocation::new(actions::action("updates.check").expect("an action"));
        let event = app.event();
        app.model.invoke(&check, event);
        let key = gogo_gui_model::SourceKey::new("updates", &[]).expect("a key");
        app.model.watch(&key);
        app.until("the update found", |d| {
            rows(d)
                .first()
                .is_some_and(|r| field(r, "state") == &Value::str("available"))
        })
        .await;

        apply_all(&mut app);
        let said = app.confirm().await;
        assert!(said.contains("Update 1 game?"), "{said}");
        assert!(
            said.contains("Made Up: Saves made with Extra Pack"),
            "{said}"
        );
        // A DLC goes: the whole batch asks for a hold, not a title.
        app.until("the hold", |d| {
            matches!(d.model.modal(), Some(Modal::Strong { .. }))
        })
        .await;
        let Some(Modal::Strong {
            ticket, strength, ..
        }) = app.model.modal()
        else {
            unreachable!("just seen");
        };
        assert_eq!(strength, &Strength::Hold);
        assert_eq!(installed_build(), "B1");
        let press = app.press(ticket);
        app.model.hold_start(ticket, press);
        app.model.tick(press.at + HOLD);
        app.until("the update done", |d| job_is(d, JobState::Done))
            .await;
        assert_eq!(installed_build(), "B2");
    });
}

#[test]
fn another_games_waiting_job_holds_no_update_back() {
    if !isolated("another_games_waiting_job_holds_no_update_back", false) {
        return;
    }
    updatable(false);
    removable("11", true);
    run(async {
        let mut app = Driven::new().await;
        // A download holds the other game, so its snapshot waits.
        let mut download = app.model.backend().downloads().lease(11);
        download.turn().await;
        let other = Invocation::new(actions::action("snapshot.create").expect("an action"))
            .arg("id", Value::str("11"));
        let event = app.event();
        app.model.invoke(&other, event);
        app.answer(|_| PromptAnswer::Text(String::new())).await;
        app.confirm().await;
        app.until("the waiting job", |d| d.model.jobs().ids().count() == 1)
            .await;

        app.invoke("game.update", &[]);
        app.confirm().await;
        app.until("the update done", |d| {
            d.model
                .jobs()
                .ids()
                .filter_map(|id| d.model.jobs().status(id))
                .any(|j| j.kind == JobKind::Update && j.state == JobState::Done)
        })
        .await;
        assert_eq!(installed_build(), "B2");
    });
}

#[test]
fn update_all_leaves_out_what_it_cannot_update_and_says_why() {
    if !isolated(
        "update_all_leaves_out_what_it_cannot_update_and_says_why",
        false,
    ) {
        return;
    }
    updatable(false);
    removable("11", true);
    let other = root().join("games").join("11");
    gogo::gog::content::write(
        &other,
        &gogo::gog::content::Content {
            schema: 1,
            lane: gogo::gog::content::Lane::Installer,
            build_id: None,
            version: Some("1.0".to_string()),
            branch: None,
            language: None,
            dlc: Vec::new(),
        },
    )
    .expect("content.toml");
    run(async {
        let mut app = Driven::new().await;
        let ids = Value::List(vec![Value::str(ID), Value::str("11"), Value::str(ID)]);
        let invocation = Invocation::new(actions::action("updates.apply_all").expect("an action"))
            .arg("ids", ids);
        let event = app.event();
        app.model.invoke(&invocation, event);
        let said = app.confirm().await;
        assert!(said.contains("Update 1 game?"), "{said}");
        assert!(said.contains("Not included: Made Up 11."), "{said}");
        assert!(said.contains("offline installer"), "{said}");
        app.until("the update done", |d| job_is(d, JobState::Done))
            .await;
        assert_eq!(app.model.jobs().ids().count(), 1);
        assert_eq!(installed_build(), "B2");

        // Only what can't be updated: said, and nothing runs.
        let invocation = Invocation::new(actions::action("updates.apply_all").expect("an action"))
            .arg("ids", Value::List(vec![Value::str("11")]));
        let event = app.event();
        app.model.invoke(&invocation, event);
        let said = app.error().await;
        assert!(said.contains("Nothing can be updated"), "{said}");
    });
}

#[test]
fn a_game_that_cannot_be_queued_does_not_drop_the_others() {
    if !isolated(
        "a_game_that_cannot_be_queued_does_not_drop_the_others",
        false,
    ) {
        return;
    }
    updatable(false);
    removable("11", true);
    on_b1("11", false);
    run(async {
        let mut app = Driven::new().await;
        let actions = app.model.backend().actions();
        let engine = Arc::clone(&actions.engine);
        let plan = async |id: u64| {
            let planned = update::plan(&engine, id, format!("Game {id}"), None).await;
            match planned {
                Ok(update::Computed::Card { agreed, .. }) => (id, agreed),
                _ => panic!("no card for {id}"),
            }
        };
        let both = vec![plan(10).await, plan(11).await];
        let none = vec![plan(11).await];
        // The second game starts between its card and the run.
        assert!(engine.begin_start(11));
        let mut table = JobTable::new(Signal::new(|| {}));
        let queued = actions.queue_updates(both, &mut table.jobs(true));
        assert!(queued.is_ok(), "{queued:?}");
        assert_eq!(table.ids().count(), 1);
        let said = app.error().await;
        assert!(said.contains("starting"), "{said}");
        // With nothing queued, it is the run's own failure.
        let queued = actions.queue_updates(none, &mut table.jobs(true));
        assert!(queued.is_err());
        assert_eq!(table.ids().count(), 1);
    });
}

#[test]
fn update_all_does_not_take_an_offline_installer_game() {
    if !isolated("update_all_does_not_take_an_offline_installer_game", false) {
        return;
    }
    updatable(false);
    let mut content = gogo::gog::content::load(&game_file(""))
        .expect("content.toml")
        .expect("there");
    content.lane = gogo::gog::content::Lane::Installer;
    content.build_id = None;
    content.version = Some("0.0.1".to_string());
    gogo::gog::content::write(&game_file(""), &content).expect("written");
    // The cached catalog entry has another version: an update is known.
    let kept = gogo::state::cache::product_path(ID.parse().expect("a number"));
    std::fs::create_dir_all(kept.parent().expect("a folder")).expect("the cache");
    std::fs::write(
        &kept,
        r#"{"id":10,"title":"Made Up","downloads":{"installers":[{"id":"en1","os":"windows",
            "language":"en","version":"9.9","total_size":1,"files":[]}]}}"#,
    )
    .expect("the entry");
    // An entry others can write is not read, whatever the umask made of this one.
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o600)).expect("a mode");
    }
    run(async {
        let mut app = Driven::new().await;
        let key = gogo_gui_model::SourceKey::new("updates", &[]).expect("a key");
        app.model.watch(&key);
        app.until("the update", |d| {
            rows(d)
                .first()
                .is_some_and(|r| field(r, "state") == &Value::str("available"))
        })
        .await;
        assert_eq!(app.update_all_outcome().await, UpdateAll::NothingToDo);
        assert!(app.model.modal().is_none(), "{:?}", app.model.modal());
        assert!(app.model.jobs().ids().next().is_none());
    });
}

/// `runtimes.install` and its like name no game.
fn press_install(app: &mut Driven, action: &str, id: &str) {
    let invocation =
        Invocation::new(actions::action(action).expect("an action")).arg("id", Value::str(id));
    let event = app.event();
    app.model.invoke(&invocation, event);
    app.model.pump();
}

#[test]
fn a_runtime_install_asks_where_it_goes_and_runs_as_a_job() {
    if !isolated(
        "a_runtime_install_asks_where_it_goes_and_runs_as_a_job",
        false,
    ) {
        return;
    }
    std::fs::create_dir_all(root()).expect("a home");
    std::fs::write(marker("steam"), b"").expect("a Steam");
    run(async {
        let mut app = Driven::new().await;
        press_install(&mut app, "runtimes.install", "ge-proton");
        app.answer(|_| PromptAnswer::Choice(1)).await;
        let said = app.confirm().await;
        assert!(said.contains("ge-proton V9 into gogo's store"), "{said}");
        assert!(said.contains("GE-Proton goes to steam"), "{said}");
        app.until("the install", |d| job_is(d, JobState::Done))
            .await;
        let installed = std::fs::read_to_string(marker("installed-ge-proton")).expect("run");
        assert_eq!(installed, "V9 Some(Steam)");
        let job = first_job(&app).expect("a job");
        assert_eq!((job.kind, job.game), (JobKind::RuntimeInstall, None));
    });
}

#[test]
fn only_a_listed_entry_is_installed_and_errors_hide_cores_text() {
    if !isolated(
        "only_a_listed_entry_is_installed_and_errors_hide_cores_text",
        false,
    ) {
        return;
    }
    std::fs::create_dir_all(root()).expect("a home");
    run(async {
        let mut app = Driven::new().await;
        // A tool, another shelf's id and a path are in no runtimes list.
        for id in ["umu", "cnc-ddraw", "../x"] {
            press_install(&mut app, "runtimes.install", id);
            let said = app.error().await;
            assert!(said.contains("not in the list"), "{id}: {said}");
        }
        std::fs::write(marker("offline"), b"").expect("offline");
        press_install(&mut app, "renderers.install", "cnc-ddraw");
        let said = app.error().await;
        assert!(said.contains("could not be read from GitHub"), "{said}");
        assert!(!said.contains("secret"), "{said}");
        assert!(first_job(&app).is_none());
    });
}

#[test]
fn a_runtime_install_stops_only_while_it_downloads() {
    if !isolated("a_runtime_install_stops_only_while_it_downloads", false) {
        return;
    }
    std::fs::create_dir_all(root()).expect("a home");
    std::fs::write(marker("slow"), b"").expect("slow");
    run(async {
        let mut app = Driven::new().await;
        press_install(&mut app, "renderers.install", "cnc-ddraw");
        app.confirm().await;
        app.until("the download", |_| marker("downloading").is_file())
            .await;
        let id = app.model.jobs().ids().next().expect("the job").clone();
        // A second one of the same is refused while the first runs.
        press_install(&mut app, "renderers.install", "cnc-ddraw");
        assert!(app.error().await.contains("Already in the queue"));
        let invocation = Invocation::new(actions::action("job.cancel").expect("an action"))
            .arg("job", Value::str(id.as_str()));
        let event = app.event();
        app.model.invoke(&invocation, event);
        app.until("the stop", |d| job_is(d, JobState::Cancelled))
            .await;
        assert!(!marker("installed-cnc-ddraw").is_file());

        std::fs::remove_file(marker("slow")).expect("fast");
        std::fs::write(marker("unpacking"), b"").expect("held");
        press_install(&mut app, "runtimes.install", "ge-proton");
        app.confirm().await;
        app.until("the unpacking", |d| {
            let jobs = d.model.jobs();
            jobs.ids()
                .filter_map(|id| jobs.status(id))
                .any(|s| s.state == JobState::Running && !s.stoppable)
        })
        .await;
        std::fs::remove_file(marker("unpacking")).expect("go on");
        app.until("the install", |_| marker("installed-ge-proton").is_file())
            .await;
    });
}

/// A made-up store: GE-Proton builds as files and the manifest, nothing downloaded.
fn cached(versions: &[&str]) {
    let store = gogo::macapp::store::runtimes_dir();
    let rows: Vec<ManifestEntry> = versions
        .iter()
        .enumerate()
        .map(|(n, v)| {
            let dir = store.join("ge-proton").join(v);
            std::fs::create_dir_all(&dir).expect("a version");
            std::fs::write(dir.join("proton"), b"not a build").expect("a file");
            ManifestEntry {
                id: "ge-proton".to_string(),
                version: v.to_string(),
                sha256: "0".to_string(),
                fetched_at: format!("2026-0{}-01T00:00:00+00:00", n + 1),
                upstream_url: String::new(),
                entry_rel: "proton".to_string(),
                bytes: 11,
                path: None,
            }
        })
        .collect();
    gogo::macapp::store::save_manifest(&rows).expect("a manifest");
    let listed = gogo::macapp::store::load_manifest();
    assert_eq!(listed.len(), versions.len(), "the manifest is read");
}

fn version_there(v: &str) -> bool {
    gogo::macapp::store::runtimes_dir()
        .join("ge-proton")
        .join(v)
        .is_dir()
}

/// A game that runs on `version`.
fn runs_on(version: &str) {
    std::fs::write(
        root().join("games").join(ID).join("state.toml"),
        format!(
            "schema = 1\ngogid = \"{ID}\"\nruntime = \"ge-proton/{version}\"\nrenderer = \"wined3d\"\n\
             umu_id = \"umu-0\"\nprotonfix = \"none\"\nstamp = \"x\"\ngogo_version = \"0\"\n"
        ),
    )
    .expect("state.toml");
}

#[test]
fn a_prune_shows_what_goes_and_keeps_what_games_use() {
    if !isolated("a_prune_shows_what_goes_and_keeps_what_games_use", false) {
        return;
    }
    build_game();
    cached(&["V1", "V2", "V3"]);
    runs_on("V2");
    run(async {
        let mut app = Driven::new().await;
        // As `gogo runtimes prune <id>`: one used version keeps the whole id.
        press_prune(&mut app, "ge-proton");
        let said = app.error().await;
        assert!(said.contains("Nothing to prune"), "{said}");
        assert!(said.contains("ge-proton is used by"), "{said}");
        press_prune(&mut app, "../..");
        assert!(app.error().await.contains("not in the list"));

        // `unused` keeps the newest two of an id a game uses: V1 alone goes, and
        // it is no version a set-up would miss.
        press_prune(&mut app, "unused");
        let said = app.confirm().await;
        assert!(said.contains(r#"text: "ge-proton/V1"#), "{said}");
        assert!(said.contains("Keeps ge-proton/V3: "), "{said}");
        assert!(!said.contains("downloads it again"), "{said}");
        app.until("the prune", |d| job_is(d, JobState::Done)).await;
        assert!(!version_there("V1") && version_there("V2") && version_there("V3"));
        assert_eq!(first_job(&app).expect("a job").kind, JobKind::Remove);
    });
}

#[test]
fn a_prune_by_id_says_when_the_default_runtime_goes() {
    if !isolated("a_prune_by_id_says_when_the_default_runtime_goes", false) {
        return;
    }
    std::fs::create_dir_all(root()).expect("a home");
    cached(&["V1", "V2"]);
    run(async {
        let mut app = Driven::new().await;
        press_prune(&mut app, "ge-proton");
        let said = app.confirm().await;
        assert!(said.contains(r#"text: "ge-proton (V1, V2)""#), "{said}");
        assert!(
            said.contains("ge-proton V2, the newest of the default runtime"),
            "{said}"
        );
        // The versions go one at a time: wait for the prune's job to be done.
        app.until("the prune", |d| job_is(d, JobState::Done)).await;
        assert!(!version_there("V1") && !version_there("V2"));
    });
}

#[test]
fn a_prune_is_refused_while_the_store_is_used_and_shown_again_when_it_changed() {
    if !isolated(
        "a_prune_is_refused_while_the_store_is_used_and_shown_again_when_it_changed",
        false,
    ) {
        return;
    }
    std::fs::create_dir_all(root()).expect("a home");
    cached(&["V1", "V2"]);
    run(async {
        let mut app = Driven::new().await;
        std::fs::write(marker("slow"), b"").expect("slow");
        press_install(&mut app, "renderers.install", "cnc-ddraw");
        app.confirm().await;
        app.until("the download", |_| marker("downloading").is_file())
            .await;
        press_prune(&mut app, "unused");
        assert!(app.error().await.contains("in use"));
        std::fs::remove_file(marker("slow")).expect("fast");
        app.until("the install", |d| job_is(d, JobState::Done))
            .await;

        press_prune(&mut app, "ge-proton");
        app.until("a card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let Some(Modal::PlanCard { ticket, .. }) = app.model.modal() else {
            unreachable!("just seen");
        };
        // Another version turns up before the card is confirmed.
        cached(&["V1", "V2", "V3"]);
        let press = app.press(ticket);
        app.model.confirm(ticket, press);
        let said = app.confirm().await;
        assert!(said.contains(r#"text: "ge-proton (V1, V2, V3)""#), "{said}");
        // The install's job and the prune's: the versions go one at a time.
        app.until("the prune", |d| {
            let jobs = d.model.jobs();
            let done = |id| jobs.status(id).is_some_and(|s| s.state == JobState::Done);
            jobs.ids().count() == 2 && jobs.ids().all(done)
        })
        .await;
        assert!(["V1", "V2", "V3"].iter().all(|v| !version_there(v)));
    });
}

fn press_prune(app: &mut Driven, which: &str) {
    let invocation = Invocation::new(actions::action("runtimes.prune").expect("an action"))
        .arg("which", Value::str(which));
    let event = app.event();
    app.model.invoke(&invocation, event);
    app.model.pump();
}

fn cancel_job(app: &mut Driven, id: &gogo_gui_model::JobId, action: &str) {
    let invocation = Invocation::new(actions::action(action).expect("an action"))
        .arg("job", Value::str(id.as_str()));
    let event = app.event();
    app.model.invoke(&invocation, event);
    app.model.pump();
}

fn state_of(app: &Driven, id: &gogo_gui_model::JobId) -> Option<JobState> {
    app.model.jobs().status(id).map(|s| s.state)
}

#[test]
fn a_stop_as_the_download_ends_is_not_lost_and_pause_cancels_nothing() {
    if !isolated(
        "a_stop_as_the_download_ends_is_not_lost_and_pause_cancels_nothing",
        false,
    ) {
        return;
    }
    std::fs::create_dir_all(root()).expect("a home");
    std::fs::write(marker("late-stop"), b"").expect("late");
    run(async {
        let mut app = Driven::new().await;
        press_install(&mut app, "runtimes.install", "ge-proton");
        app.confirm().await;
        app.until("the download", |_| marker("downloading").is_file())
            .await;
        let id = app.model.jobs().ids().next().expect("the job").clone();
        cancel_job(&mut app, &id, "job.pause");
        assert_eq!(state_of(&app, &id), Some(JobState::Running));
        cancel_job(&mut app, &id, "job.cancel");
        app.until("the stop", |d| {
            state_of(d, &id) == Some(JobState::Cancelled)
        })
        .await;
        assert!(!marker("installed-ge-proton").is_file());
    });
}

#[test]
fn an_install_waits_while_an_update_holds_the_runtime_store() {
    if !isolated(
        "an_install_waits_while_an_update_holds_the_runtime_store",
        false,
    ) {
        return;
    }
    updatable(false);
    std::fs::write(marker("slow"), b"").expect("slow");
    run(async {
        let mut app = Driven::new().await;
        app.invoke("game.update", &[]);
        app.confirm().await;
        app.until("the update's download", |_| marker("downloading").is_file())
            .await;
        let update = app.model.jobs().ids().next().expect("the update").clone();

        press_install(&mut app, "runtimes.install", "ge-proton");
        app.confirm().await;
        app.until("the install job", |d| d.model.jobs().ids().count() == 2)
            .await;
        let install = app
            .model
            .jobs()
            .ids()
            .find(|id| **id != update)
            .expect("the install")
            .clone();
        tokio::time::sleep(Duration::from_millis(100)).await;
        app.model.pump();
        assert_eq!(state_of(&app, &install), Some(JobState::Queued));
        assert!(!marker("installed-ge-proton").is_file());

        cancel_job(&mut app, &update, "job.cancel");
        // The install's own download is not held back by the marker.
        std::fs::remove_file(marker("slow")).expect("fast");
        app.until("the install", |d| {
            state_of(d, &install) == Some(JobState::Done)
        })
        .await;
    });
}

#[test]
fn leftover_processes_are_named_and_only_those_stopped() {
    if !isolated("leftover_processes_are_named_and_only_those_stopped", false) {
        return;
    }
    build_game();
    run(async {
        let mut app = Driven::new().await;
        app.invoke("doctor.stop_leftovers", &[]);
        assert!(app.error().await.contains("Nothing to stop"));

        std::fs::write(marker("procs"), "700001 1\n700002 1\n").expect("two");
        app.invoke("doctor.stop_leftovers", &[]);
        let said = app.confirm().await;
        assert!(said.contains("made-up.exe (pid 700001)"), "{said}");
        app.until("the stop", |_| {
            std::fs::read_to_string(marker("procs")).is_ok_and(|p| p.is_empty())
        })
        .await;
        app.written().await;
        let signalled = std::fs::read_to_string(marker("signalled")).expect("asked");
        assert_eq!(signalled, "700001 false\n700002 false\n");

        // One that won't end is asked, then killed, then reported.
        std::fs::write(marker("stubborn"), b"").expect("stubborn");
        std::fs::write(marker("procs"), "700003 1\n").expect("one");
        std::fs::remove_file(marker("signalled")).expect("cleared");
        app.invoke("doctor.stop_leftovers", &[]);
        app.confirm().await;
        let said = app.error().await;
        assert!(
            said.contains("still running") && said.contains("700003"),
            "{said}"
        );
        let signalled = std::fs::read_to_string(marker("signalled")).expect("asked");
        assert_eq!(signalled, "700003 false\n700003 true\n");
    });
}

/// A rebuild on another runtime, killed after its switch, then that runtime chosen again:
/// the rebuild is undone before the override file is read, so the set-up runs on the one
/// that was chosen.
#[test]
fn a_set_up_on_a_killed_rebuilds_runtime_runs_on_it() {
    if !isolated("a_set_up_on_a_killed_rebuilds_runtime_runs_on_it", false) {
        return;
    }
    build_game();
    let dirs = GameDirs::for_game(ID).expect("the game's dirs");
    let user = compat::user_path(ID);
    let set = |runtime| {
        compat::set_user_keys_for(ID, &[("runtime", Some(runtime))], Os::Linux).expect("set");
    };
    let runtime = || {
        let loaded = compat::load_user_for(ID, Os::Linux).expect("the override");
        loaded.entry.runtime
    };
    // What the killed build left: the old game and the override file from before beside,
    // its own in place, its mark in the new files, and the journal.
    set("ge-proton-9-1");
    let mut copy = user.clone().into_os_string();
    copy.push(".before-rebuild");
    std::fs::copy(&user, copy).expect("the copy");
    set("ge-proton-10-1");
    std::fs::create_dir_all(dirs.root.join("game.old-20260102T030405")).expect("the old game");
    std::fs::write(dirs.game.join(".gogo-new"), b"").expect("the mark");
    // Rust's escapes are JSON's for this plain text.
    let journal = format!(
        r#"{{"schema":1,"stage":"switching","prefix":false,"unfinished":false,
            "old":"game.old-20260102T030405","folder":null,"game":null,
            "records":[true,false,false,false,false,true],"wrote":{:?}}}"#,
        std::fs::read_to_string(&user).expect("the override"),
    );
    let path = rebuild::journal_path(ID);
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("the journals");
    std::fs::write(path, journal).expect("the journal");

    let mut said = Vec::new();
    let ran_on = on_runtime(
        ID,
        "ge-proton-10-1",
        &mut |e| said.push(format!("{e:?}")),
        // As set-up does: it undoes a killed rebuild, then reads the override file.
        |_| {
            rebuild::settle(ID, false)?;
            Ok(runtime())
        },
    )
    .expect("a set-up");
    assert_eq!(ran_on.as_deref(), Some("ge-proton-10-1"));
    assert_eq!(runtime().as_deref(), Some("ge-proton-10-1"));
    assert!(!rebuild::pending(ID));
    assert!(said.concat().contains("so it was undone"), "{said:?}");
}
