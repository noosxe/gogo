//! `game.play` on a Mac, over a made-up home. No bundle is ever started.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gogo_contract::{Value, actions};
use gogo_gui_model::{InputEvent, Invocation, Modal, Model};

use crate::core::local::ThisMachine;
use crate::core::play::{Ended, mac_mark, mac_ready};
use crate::core::tests::{
    EXITS, LAUNCHED, STARTED, SignedIn, field, gog, isolated_in, rig_on, root, value,
};
use crate::core::{CoreBackend, Engine};

const LAUNCHER: &str = "Contents/MacOS/Made Up";

fn isolated(test: &str) -> bool {
    isolated_in("core::play::mac_tests", test, false)
}

pub(in crate::core) fn game(path: &str) -> PathBuf {
    root().join("games/10").join(path)
}

fn app(path: &str) -> PathBuf {
    root().with_file_name("Made Up.app").join(path)
}

pub(in crate::core) fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("a folder");
    std::fs::write(path, text).expect("a file");
}

/// A game built as a Mac app whose launcher, never run, is of `version`.
pub(in crate::core) fn set_up(version: &str) {
    write(app(LAUNCHER), &format!("#!/bin/bash\n{version}\nexit 99\n"));
    plist("Made Up");
    let toml = format!(
        "schema = {}\ngogid = \"10\"\ntitle = \"Made Up\"\nruntime = \"wine/1\"\n\
         renderer = \"wined3d\"\nexe = 'C:\\GOG\\Game\\game.exe'\nworkdir = 'C:\\GOG\\Game'\n\
         [gogo]\npath = \"/usr/bin/gogo\"\nstate = \"/nowhere\"\n",
        gogo::macapp::launch::SCHEMA
    );
    write(app("Contents/Resources/gogo-launch.toml"), &toml);
    write(app("Contents/Resources/launch.conf"), "");
    write(
        game("state.toml"),
        &format!(
            "schema = 1\ngogid = \"10\"\nbundle = '{}'\nruntime = \"wine/1\"\n\
             renderer = \"wined3d\"\nstamp = \"x\"\ngogo_version = \"0\"\n",
            app("").display()
        ),
    );
    std::fs::create_dir_all(game("prefix")).expect("a prefix");
}

fn plist(executable: &str) {
    let text = format!("<key>CFBundleExecutable</key>\n  <string>{executable}</string>\n");
    write(app("Contents/Info.plist"), &text);
}

/// The record of a live launcher, which here has this process's id.
fn register() {
    let out = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &std::process::id().to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("ps");
    let start = String::from_utf8_lossy(&out.stdout);
    let record = format!(".launchers/{}", std::process::id());
    write(game(&record), start.trim());
}

fn exits(ended: Option<Ended>) {
    *EXITS.lock().expect("exits") = ended;
}

struct App {
    model: Model<CoreBackend>,
    engine: Arc<Engine>,
    _server: wiremock::MockServer,
    _dir: tempfile::TempDir,
    input: u64,
    launches: usize,
}

impl App {
    async fn new() -> App {
        let server = gog().await;
        let this = ThisMachine {
            download_dir: root().join("downloads"),
        };
        let rig = rig_on(&server, Arc::new(SignedIn(true)), Arc::new(this));
        App {
            model: rig.model,
            engine: rig.engine,
            _server: server,
            _dir: rig.dir,
            input: 0,
            launches: 0,
        }
    }

    fn invoke(&mut self, action: &str, args: &[(&'static str, f64)]) {
        self.input += 1;
        let mut call = Invocation::new(actions::action(action).expect("an action"))
            .arg("id", Value::str("10"));
        for &(name, n) in args {
            call = call.arg(name, Value::Num(n));
        }
        self.model.invoke(&call, InputEvent(self.input));
    }

    async fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let started = Instant::now();
        while !done(self) {
            assert!(started.elapsed() < Duration::from_secs(20), "no {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
            self.model.pump();
        }
    }

    /// Press Play and wait for the launcher to be started. The mark it was asked for.
    async fn play(&mut self) -> Option<PathBuf> {
        exits(None);
        self.invoke("game.play", &[]);
        self.launches += 1;
        let n = self.launches;
        self.until("launch", |_| LAUNCHED.lock().expect("launched").len() == n)
            .await;
        STARTED.lock().expect("started").clone()
    }

    async fn error(&mut self) -> String {
        self.until("error", |a| {
            matches!(a.model.modal(), Some(Modal::Error { .. }))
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

    /// The launcher ends with an error, and the player is done with it: each launch it
    /// follows holds the player, and lets go once it has said what it has to say.
    async fn fail(&mut self) {
        exits(Some(Ended::Failed));
        self.until("end", |a| Arc::strong_count(&a.model.backend().player) == 1)
            .await;
        self.model.pump();
    }

    async fn failure_is_said(&mut self, why: &str) {
        self.fail().await;
        assert!(self.model.modal().is_some(), "not said: {why}");
        let said = self.error().await;
        assert!(said.starts_with("The game did not start"), "{said}");
    }

    async fn failure_is_not_said(&mut self, why: &str) {
        self.fail().await;
        assert!(self.model.modal().is_none(), "said: {why}");
    }
}

fn run(body: impl Future<Output = ()>) {
    tokio::runtime::Runtime::new()
        .expect("a runtime")
        .block_on(body);
}

/// One message per failure (#986): the launcher's own alert, or else the app's.
#[test]
fn a_failure_is_said_once() {
    if !isolated("a_failure_is_said_once") {
        return;
    }
    set_up("LAUNCHER_VERSION=1");
    run(async {
        let mut a = App::new().await;
        let mark = a.play().await.expect("a mark is asked for");
        assert_eq!(
            LAUNCHED.lock().expect("launched")[0],
            (app(LAUNCHER), vec![])
        );
        let dir = root().with_file_name("run/gogo-gui");
        assert!(mark.starts_with(&dir), "{mark:?}");
        a.failure_is_said("neither ran nor told").await;

        let mark = a.play().await.expect("a mark");
        std::fs::write(&mark, "").expect("the game ran");
        a.failure_is_not_said("the game's own exit code").await;

        let mark = a.play().await.expect("a mark");
        let told = format!("{}.told", mark.display());
        std::fs::write(told, "").expect("the alert was shown");
        a.failure_is_not_said("the launcher said it").await;
        assert_eq!(std::fs::read_dir(dir).expect("the dir").count(), 0);
    });
}

/// A launcher from before versions is asked for nothing: its record says that the game
/// was on its way, its log that it came to an alert.
#[test]
fn an_older_launcher_is_judged_by_its_record_and_log() {
    if !isolated("an_older_launcher_is_judged_by_its_record_and_log") {
        return;
    }
    set_up("");
    let log = root().with_file_name("Library/Logs/gogo/10/launch.log");
    let me = std::process::id();
    let line = |pid: u32| format!("2026-01-01 00:00:00 [{pid}] dialog: no prefix\n");
    write(log.clone(), &line(me));
    run(async {
        let mut a = App::new().await;
        assert_eq!(a.play().await, None);
        a.failure_is_said("that alert is an earlier run's").await;

        a.play().await;
        let old = std::fs::read_to_string(&log).expect("the log");
        write(log.clone(), &format!("{old}{}", line(me + 1)));
        a.failure_is_said("another launcher's alert").await;

        a.play().await;
        let old = std::fs::read_to_string(&log).expect("the log");
        let failed = format!("2026-01-01 00:00:00 [{me}] the dialog could not be shown\n");
        write(log.clone(), &format!("{old}{}{failed}", line(me)));
        a.failure_is_said("its alert could not be shown").await;

        a.play().await;
        let old = std::fs::read_to_string(&log).expect("the log");
        write(log.clone(), &format!("{old}{}", line(me)));
        a.failure_is_not_said("it told the user").await;

        a.play().await;
        register();
        a.until("registration", |a| !a.engine.any_starting()).await;
        std::fs::remove_dir_all(game(".launchers")).expect("removed");
        a.failure_is_not_said("the game was started").await;
    });
}

#[test]
fn play_is_refused_while_running_and_without_its_app() {
    use std::os::unix::fs::PermissionsExt as _;
    if !isolated("play_is_refused_while_running_and_without_its_app") {
        return;
    }
    set_up("LAUNCHER_VERSION=1");
    run(async {
        let mut a = App::new().await;
        for (action, args) in [("exe.run", ("n", 1.0)), ("game.play", ("exe", 1.0))] {
            a.invoke(action, &[args]);
            a.error().await;
        }
        register();
        let shown = value(&mut a.model, "game", &["10"]).await;
        assert_eq!(field(&shown, "status"), &Value::str("running"));
        a.invoke("game.play", &[]);
        let said = a.error().await;
        assert!(said.starts_with("The game is running"), "{said}");
        std::fs::remove_dir_all(game(".launchers")).expect("removed");
        assert_eq!(LAUNCHED.lock().expect("launched").len(), 0);
    });

    let title = || mac_ready(10).expect_err("refused").title;
    assert!(mac_ready(10).is_ok());
    plist("../Resources/gogo-launch.toml");
    assert_eq!(title(), "The game's app was not found");
    plist("Made Up");
    // Another game's app is at that path now.
    let toml = app("Contents/Resources/gogo-launch.toml");
    let ours = std::fs::read_to_string(&toml).expect("the config");
    write(toml, &ours.replace("\"10\"", "\"11\""));
    assert_eq!(title(), "The game's app was not found");
    // Anyone can put another launcher in it.
    write(app("Contents/Resources/gogo-launch.toml"), &ours);
    assert!(mac_ready(10).is_ok());
    let open = std::fs::Permissions::from_mode(0o777);
    std::fs::set_permissions(app(""), open).expect("a mode");
    assert_eq!(title(), "The game's app was not found");
    std::fs::remove_dir_all(app("")).expect("removed");
    assert_eq!(title(), "The game's app was not found");
    std::fs::remove_file(game("state.toml")).expect("removed");
    assert_eq!(title(), "The game is not set up");
    // A rebuild that stopped may have left it so, but not one that only copied.
    let journal = root().join("game-moves/10.rebuild.json");
    write(journal.clone(), "{}");
    let e = mac_ready(10).expect_err("refused");
    assert_eq!(e.title, "A rebuild of this game isn't done");
    assert!(
        e.message.contains("`gogo mac-app setup 10`"),
        "{}",
        e.message
    );
    set_up("LAUNCHER_VERSION=3");
    assert!(mac_ready(10).is_ok(), "the launcher looks itself");
    std::fs::remove_dir_all(app("")).expect("removed");
    assert_eq!(title(), "A rebuild of this game isn't done");
    let copying = "{\n  \"schema\": 1,\n  \"stage\": \"copying\",\n  \"prefix\": false,\n  \
                   \"old\": null,\n  \"folder\": null,\n  \"app\": \"/a.app\",\n  \"wrote\": null\n}";
    write(journal, copying);
    assert_eq!(title(), "The game's app was not found");
}

/// A start the launcher refuses is still on its way until then, and never a running game.
#[test]
fn a_refused_start_never_shows_as_started() {
    if !isolated("a_refused_start_never_shows_as_started") {
        return;
    }
    set_up("LAUNCHER_VERSION=3");
    run(async {
        let mut a = App::new().await;
        let mark = a.play().await.expect("a mark");
        // Its record while it looks.
        register();
        std::fs::rename(game(".launchers"), game(".starting")).expect("renamed");
        tokio::time::sleep(3 * super::STARTING).await;
        let shown = value(&mut a.model, "game", &["10"]).await;
        assert_ne!(field(&shown, "status"), &Value::str("running"));
        assert!(a.engine.any_starting());
        std::fs::remove_dir_all(game(".starting")).expect("removed");
        let mut told = mark.into_os_string();
        told.push(gogo::macapp::launch::TOLD_SUFFIX);
        write(told.into(), "");
        a.failure_is_not_said("the launcher did").await;
        assert!(!a.engine.any_starting());
        let shown = value(&mut a.model, "game", &["10"]).await;
        assert_ne!(field(&shown, "status"), &Value::str("running"));
    });
}

/// The mark goes in the user's own temp dir, reached through a link as macOS's is, and
/// nowhere others can write.
#[test]
fn a_temp_dir_others_can_enter_gets_no_mark() {
    use std::os::unix::fs::PermissionsExt as _;
    if !isolated("a_temp_dir_others_can_enter_gets_no_mark") {
        return;
    }
    set_up("LAUNCHER_VERSION=1");
    let home = root().parent().expect("the home").to_path_buf();
    let run = home.join("run");
    let link = home.join("link");
    let mark = || mac_mark(&app(LAUNCHER), &link, 10, Some(&home));
    std::os::unix::fs::symlink(&run, &link).expect("a link");
    assert!(mark().expect("a mark").starts_with(run.join("gogo-gui")));
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o777)).expect("a mode");
    assert_eq!(mark(), None);
}

/// The app was moved to an Applications folder (#1183): Play starts it there and records
/// where it is, and guesses nothing.
#[test]
fn a_moved_app_is_played_and_recorded() {
    if !isolated("a_moved_app_is_played_and_recorded") {
        return;
    }
    set_up("LAUNCHER_VERSION=1");
    let state = || std::fs::read_to_string(game("state.toml")).expect("the state");
    let before = state();
    let (one, two) = (
        root().with_file_name("apps/Made Up.app"),
        root().with_file_name("own-apps/Made Up.app"),
    );
    for app in [&one, &two] {
        std::fs::create_dir_all(app.parent().expect("a folder")).expect("a folder");
    }
    std::fs::rename(app(""), &one).expect("moved");
    let copied = std::process::Command::new("cp")
        .arg("-R")
        .args([&one, &two])
        .status();
    assert!(copied.expect("cp").success());
    let said = mac_ready(10).expect_err("two of them");
    assert_eq!(said.title, "The game's app is in two places");
    for part in [
        "apps/Made Up.app",
        "own-apps/Made Up.app",
        "setup 10 --bundle",
    ] {
        assert!(said.message.contains(part), "{}", said.message);
    }
    assert_eq!(state(), before);

    std::fs::remove_dir_all(&two).expect("removed");
    // Someone else has the game's lock: it starts, and is recorded next time.
    let busy = gogo::macapp::relocate::lock_game("10").expect("the lock");
    assert_eq!(mac_ready(10).expect("ready").0, one.join(LAUNCHER));
    assert_eq!(state(), before);
    drop(busy);
    assert_eq!(mac_ready(10).expect("ready").0, one.join(LAUNCHER));
    assert!(
        state().contains(&format!("\"{}\"", one.display())),
        "{}",
        state()
    );
}
