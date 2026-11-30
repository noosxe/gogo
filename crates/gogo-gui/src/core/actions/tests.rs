//! The actions over the real core, on a made-up home: as `core::local_tests`, each
//! test runs its body in a child process of its own.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gogo_contract::{Value, actions};
use gogo_gui_model::{InputEvent, Invocation, Modal, Model};
use wiremock::MockServer;

use super::super::CoreBackend;
use super::super::local_tests::{ID, build_game, isolated_in, model, root, tree};
use super::super::tests::{field, gog, value};

fn isolated(test: &str, comet: bool) -> bool {
    isolated_in("core::actions::tests", test, comet)
}

/// The app over the made-up home, as a user presses it.
pub(super) struct Driven {
    pub model: Model<CoreBackend>,
    _server: MockServer,
    input: u64,
}

impl Driven {
    pub(super) async fn new() -> Self {
        let server = gog().await;
        Driven {
            model: model(&server),
            _server: server,
            input: 0,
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
