//! The actions over the real core, on a made-up home: as `core::local_tests`, each
//! test runs its body in a child process of its own.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use std::sync::Arc;

use gogo::auth::TokenProvider;
use gogo::config::UmuMode;
use gogo::engine::events::ProgressEvent;
use gogo::gog::depot::{DepotError, DepotEvent};
use gogo::linuxapp::preview::{
    Answers, BuildPreview, BuildRequest, Download, Item, Preview, SetupPreview, Tools,
};
use gogo::linuxapp::source::{self, Source};
use gogo::macapp::MacAppError;
use gogo::macapp::compat::{self, Os};
use gogo::macapp::launch::GameDirs;
use gogo_contract::{Value, actions};
use gogo_gui_model::{
    DWELL, InputEvent, Invocation, JobState, Modal, Model, Outcome, Press, Ticket,
};
use tokio_util::sync::CancellationToken;
use wiremock::MockServer;

use super::super::CoreBackend;
use super::super::install::{Build, Failed, Pipelines, enable_comet, on_runtime};
use super::super::local::ThisMachine;
use super::super::local_tests::{ID, build_game, isolated_in, root, tree};
use super::super::tests::{SignedIn, field, gog, rig_with, value};

fn isolated(test: &str, comet: bool) -> bool {
    isolated_in("core::actions::tests", test, comet)
}

/// Runtimes and Comet as files say, with no download. A set-up writes what core
/// would and a marker.
struct Stub;

fn marker(name: &str) -> PathBuf {
    root().join(name)
}

impl Pipelines for Stub {
    fn supported(&self) -> bool {
        true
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
        _: &mut dyn FnMut(&ProgressEvent),
    ) -> Result<(), Failed> {
        // As core does: through the same guard around the set-up itself.
        let work = || {
            if marker("fail").is_file() {
                return Err(MacAppError::Proton("made up".to_string()));
            }
            Ok(std::fs::write(marker("set-up"), b"")?)
        };
        match runtime {
            Some(runtime) => on_runtime(gogid, runtime, work),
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
}

/// The app over the made-up home, as a user presses it.
pub(super) struct Driven {
    pub model: Model<CoreBackend>,
    _server: MockServer,
    _rig: tempfile::TempDir,
    input: u64,
    now: Duration,
}

impl Driven {
    pub(super) async fn new() -> Self {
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
        Driven {
            model: rig.model,
            _server: server,
            _rig: rig.dir,
            input: 0,
            now: Duration::ZERO,
        }
    }

    /// Wait for the plan card and press its confirm control. Its title and lines.
    pub(super) async fn confirm(&mut self) -> String {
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

    /// A fresh press on the screen `ticket`, after it was shown long enough.
    pub(super) fn press(&mut self, ticket: Ticket) -> Press {
        let latest = InputEvent(self.input);
        self.model.presented(ticket, latest, self.now);
        self.now += DWELL;
        Press {
            event: self.event(),
            at: self.now,
            repeat: false,
        }
    }

    pub(super) fn event(&mut self) -> InputEvent {
        self.input += 1;
        InputEvent(self.input)
    }

    /// Invoke `action` on the game with these arguments.
    pub(super) fn invoke(&mut self, action: &str, args: &[(&str, Value)]) {
        let mut invocation =
            Invocation::new(actions::action(action).expect("an action")).arg("id", Value::str(ID));
        for (name, v) in args {
            invocation = invocation.arg(name, v.clone());
        }
        let event = self.event();
        self.model.invoke(&invocation, event);
        self.model.pump();
    }

    pub(super) async fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let started = Instant::now();
        loop {
            self.model.pump();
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

    /// The error screen's title and message, once there is one; then closed.
    pub(super) async fn error(&mut self) -> String {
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
    pub(super) async fn written(&mut self) {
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
        std::fs::write(&launch, baked.replace("\"wined3d\"", "\"d7vk\""))
            .expect("another baked renderer");
        app.invoke("runner.set_renderer", &[("renderer", Value::str("d7vk"))]);
        app.written().await;
        assert!(settings().contains("renderer = \"d7vk\""), "{}", settings());
        std::fs::write(&launch, baked).expect("the launch file back");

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
        std::fs::write(&launch, baked.replace("\"wined3d\"", "\"dxvk\""))
            .expect("another baked renderer");
        let next = gogo::linuxapp::manage::next_renderer(ID, true)
            .expect("a pick")
            .expect("one left");
        app.invoke("runner.next_renderer", &[]);
        app.written().await;
        let line = format!("renderer = \"{next}\"");
        assert!(settings().contains(&line), "{line}: {}", settings());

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
        app.until("Comet", |_| marker("comet").is_file()).await;
        assert!(settings().contains("galaxy = \"comet\""), "{}", settings());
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
