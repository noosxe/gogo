//! The machine and settings actions (design 26 §4.9) over a made-up home. Nothing is
//! opened: [`NoBrowser`] records what it was asked.

use std::sync::Arc;

use gogo_contract::{Value, actions};
use gogo_gui_model::{InputEvent, Invocation};
use wiremock::MockServer;

use super::tests::{OPENED, Rig, SignedIn, VISITED, field, gog, rig, value};

fn call(rig: &mut Rig, name: &str, args: &[(&'static str, &str)], event: u64) {
    let mut invocation = Invocation::new(actions::action(name).expect("an action"));
    for &(name, value) in args {
        invocation = invocation.arg(name, Value::str(value));
    }
    rig.model.invoke(&invocation, InputEvent(event));
    rig.model.pump();
}

fn screen(rig: &Rig) -> String {
    format!("{:?}", rig.model.modal())
}

async fn rate(rig: &mut Rig) -> Value {
    rig.model.pump();
    field(
        &value(&mut rig.model, "queue.summary", &[]).await,
        "rate_limit",
    )
    .clone()
}

async fn limit(rig: &mut Rig) -> (Value, Value) {
    let Value::List(rows) = value(&mut rig.model, "settings", &[]).await else {
        panic!("not a list");
    };
    let row = rows
        .iter()
        .find(|r| field(r, "key") == &Value::str("download.limit"))
        .expect("the limit");
    (field(row, "value").clone(), field(row, "source").clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_download_limit_is_written_and_applied() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    std::fs::write(&file, "# mine\n").expect("a settings file");
    let set = |v: &'static str| [("key", "download.limit"), ("value", v)];

    call(&mut rig, "settings.set", &set("1000000"), 1);
    assert_eq!(rig.model.modal().map(|m| format!("{m:?}")), None);
    let text = std::fs::read_to_string(&file).expect("kept");
    assert!(
        text.contains("# mine") && text.contains("limit = 1000000"),
        "{text}"
    );
    assert_eq!(rate(&mut rig).await, Value::Num(1_000_000.0));
    assert_eq!(
        limit(&mut rig).await,
        (Value::Num(1_000_000.0), Value::str("file"))
    );

    call(&mut rig, "settings.set", &set("0"), 2);
    assert_eq!(rate(&mut rig).await, Value::Null);

    // Below the floor: nothing is written, and the file's text is not shown.
    call(&mut rig, "settings.set", &set("5"), 3);
    assert!(screen(&rig).contains("The setting was not saved"));
    assert!(
        std::fs::read_to_string(&file)
            .expect("kept")
            .contains("limit = 0")
    );
}

fn set_queue_limit(rig: &mut Rig, rate: Option<f64>, event: u64) {
    let mut invocation =
        Invocation::new(actions::action("queue.set_rate_limit").expect("an action"));
    if let Some(rate) = rate {
        invocation = invocation.arg("rate", Value::Num(rate));
    }
    rig.model.invoke(&invocation, InputEvent(event));
    rig.model.pump();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_queues_limit_is_saved_and_shown_in_settings() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    std::fs::write(&file, "# mine\n").expect("a settings file");

    set_queue_limit(&mut rig, Some(10_000_000.0), 1);
    assert_eq!(rig.model.modal().map(|m| format!("{m:?}")), None);
    let text = std::fs::read_to_string(&file).expect("kept");
    assert!(
        text.contains("# mine") && text.contains("limit = 10000000"),
        "{text}"
    );
    assert_eq!(rate(&mut rig).await, Value::Num(10_000_000.0));
    assert_eq!(
        limit(&mut rig).await,
        (Value::Num(10_000_000.0), Value::str("file"))
    );

    set_queue_limit(&mut rig, None, 2);
    assert_eq!(rate(&mut rig).await, Value::Null);
    // The settings row is fed again on the runtime.
    let started = std::time::Instant::now();
    while limit(&mut rig).await.0 != Value::Num(0.0) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the settings never showed 0"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    // Below the floor, as from Settings: refused, and the live limit stays.
    set_queue_limit(&mut rig, Some(5.0), 3);
    assert!(screen(&rig).contains("The setting was not saved"));
    assert_eq!(rate(&mut rig).await, Value::Null);
    assert!(
        std::fs::read_to_string(&file)
            .expect("kept")
            .contains("limit = 0")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_settings_file_is_left_as_it_is() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    std::fs::write(&file, "[auth]\nclient_secret = CANARY\n").expect("a broken file");
    call(
        &mut rig,
        "settings.set",
        &[("key", "download.limit"), ("value", "0")],
        1,
    );
    let screen = screen(&rig);
    assert!(
        screen.contains("The settings file has a mistake"),
        "{screen}"
    );
    assert!(!screen.contains("CANARY"));
    assert!(
        std::fs::read_to_string(&file)
            .expect("kept")
            .contains("CANARY")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_keys_mistake_is_not_blamed_on_the_limit() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    std::fs::write(&file, "[download]\nworkers = 99\n").expect("out of range");
    call(
        &mut rig,
        "settings.set",
        &[("key", "download.limit"), ("value", "0")],
        1,
    );
    let said = screen(&rig);
    assert!(said.contains("The settings file has a mistake"), "{said}");
    assert!(!said.contains("That value is not allowed"), "{said}");
    assert!(
        std::fs::read_to_string(&file)
            .expect("kept")
            .contains("workers = 99")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_file_is_made_and_opened() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    call(&mut rig, "settings.open_file", &[], 1);
    assert!(
        std::fs::read_to_string(&file)
            .expect("made")
            .starts_with('#')
    );
    assert!(OPENED.lock().expect("opened").contains(&file));
}

/// Waits for a page to be asked for or an error to be shown.
async fn visited(rig: &mut Rig, want: usize) -> Vec<String> {
    let started = std::time::Instant::now();
    loop {
        rig.model.pump();
        let visited = VISITED.lock().expect("visited").clone();
        if visited.len() >= want || rig.model.modal().is_some() {
            return visited;
        }
        assert!(started.elapsed().as_secs() < 20, "nothing opened");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_apps_own_pages_are_opened() {
    let server = gog().await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    for (event, kind) in [(1, "login"), (2, "docs"), (3, "support")] {
        call(&mut rig, "app.open_url", &[("kind", kind)], event);
    }
    assert_eq!(
        visited(&mut rig, 3).await,
        [
            gogo::auth::browser::authorize_url(),
            super::browser::DOCS.to_string(),
            super::browser::SUPPORT.to_string(),
        ]
    );
    // A kind that is none of them reaches nothing.
    call(
        &mut rig,
        "app.open_url",
        &[("kind", "https://evil.example")],
        4,
    );
    let said = screen(&rig);
    // The kind is not one of the app's pages: refused before anything is opened.
    assert!(
        said.contains("`kind` of `app.open_url` has the wrong type"),
        "{said}"
    );
    assert_eq!(VISITED.lock().expect("visited").len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_page_needs_a_game_with_a_known_slug() {
    let server = gog().await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    call(
        &mut rig,
        "app.open_url",
        &[("kind", "store_page"), ("id", "10")],
        1,
    );
    assert_eq!(
        visited(&mut rig, 1).await,
        ["https://www.gog.com/en/game/made_up"]
    );
    VISITED.lock().expect("visited").clear();
    call(
        &mut rig,
        "app.open_url",
        &[("kind", "store_page"), ("id", "424242")],
        2,
    );
    assert!(visited(&mut rig, 1).await.is_empty());
    assert!(screen(&rig).contains("No store page"), "{}", screen(&rig));
}

/// Where there are no pipelines, as on macOS, it is refused before anything is asked
/// of them.
#[tokio::test(flavor = "multi_thread")]
async fn leftovers_are_not_stopped_where_there_are_no_pipelines() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    call(&mut rig, "doctor.stop_leftovers", &[("id", "10")], 1);
    let said = screen(&rig);
    assert!(said.contains("Not available yet"), "{said}");
}

/// The `settings` row of `key` once `wanted` holds of it.
async fn row_once(rig: &mut Rig, key: &str, wanted: impl Fn(&Value) -> bool) -> Value {
    let source = gogo_gui_model::SourceKey::new("settings", &[]).expect("a source");
    rig.model.watch(&source);
    let started = std::time::Instant::now();
    loop {
        rig.model.pump();
        let row = match rig.model.value(&source) {
            Some(Value::List(rows)) => rows
                .iter()
                .find(|r| field(r, "key") == &Value::str(key))
                .cloned(),
            _ => None,
        };
        if let Some(row) = row.as_ref().filter(|r| wanted(r)) {
            return row.clone();
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{key} never became as wanted: {row:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// A rig whose settings folder is made only after it started, so nothing watches the
/// file until a refresh.
fn unwatched(server: &MockServer) -> (Rig, std::path::PathBuf) {
    let rig = super::tests::rig_at(
        server,
        Arc::new(SignedIn(false)),
        Arc::new(super::tests::Canned),
        Arc::new(super::install::NoPipelines),
        Arc::new(super::tests::NoCloud),
        "later/config.toml",
    );
    let file = rig.dir.path().join("later/config.toml");
    std::fs::create_dir(file.parent().expect("a folder")).expect("made");
    (rig, file)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edited_settings_file_is_read_again_on_refresh() {
    let server = MockServer::start().await;
    let (mut rig, file) = unwatched(&server);
    std::fs::write(&file, "[download]\nworkers = 7\nlimit = 2000000\n").expect("an edit");
    call(&mut rig, "library.refresh", &[], 1);
    let workers = row_once(&mut rig, "download.workers", |r| {
        field(r, "value") == &Value::Num(7.0)
    })
    .await;
    // The engine was made with the default.
    assert_eq!(field(&workers, "restart"), &Value::Bool(true));
    assert_eq!(field(&workers, "source"), &Value::str("file"));
    let limit = row_once(&mut rig, "download.limit", |_| true).await;
    assert_eq!(field(&limit, "value"), &Value::Num(2_000_000.0));
    assert_eq!(field(&limit, "restart"), &Value::Bool(false));
    // The queue took the file's limit.
    assert_eq!(rate(&mut rig).await, Value::Num(2_000_000.0));

    // The refresh watches the folder made after the start.
    std::fs::write(&file, "[download]\nlimit = 3000000\n").expect("an edit");
    row_once(&mut rig, "download.limit", |r| {
        field(r, "value") == &Value::Num(3_000_000.0)
    })
    .await;
}

/// The rows of the `settings` source as the engine holds them.
fn rows(rig: &Rig) -> Value {
    rig.engine.settings.lock().expect("not poisoned").clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_watched_reload_passes_over_an_empty_file_and_a_mistake() {
    let server = MockServer::start().await;
    let (rig, file) = unwatched(&server);
    let reload = |watched| rig.engine.reload_settings(watched, |_| {});
    std::fs::write(&file, "[download]\nlimit = 2000000\n").expect("an edit");
    assert_eq!(reload(true), Some(2_000_000));
    let read = rows(&rig);
    // An editor's save half done: empty, then gone.
    std::fs::write(&file, "").expect("emptied");
    assert_eq!(reload(true), None);
    std::fs::remove_file(&file).expect("removed");
    assert_eq!(reload(true), None);
    // A mistake is passed over however the reload came.
    std::fs::write(&file, "[download]\nworkers = 99\n").expect("out of range");
    assert_eq!(reload(true), None);
    assert_eq!(reload(false), None);
    assert_eq!(rows(&rig), read);
    std::fs::write(&file, "[download]\nlimit = 0\n").expect("fixed");
    assert_eq!(reload(true), Some(0));
    assert_ne!(rows(&rig), read);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_emptied_settings_file_is_taken_on_refresh() {
    let server = MockServer::start().await;
    let (mut rig, file) = unwatched(&server);
    std::fs::write(&file, "[download]\nlimit = 2000000\n").expect("an edit");
    call(&mut rig, "library.refresh", &[], 1);
    assert_eq!(rate(&mut rig).await, Value::Num(2_000_000.0));
    // Emptied to go back to the defaults: the watch passes over it...
    std::fs::write(&file, "").expect("emptied");
    assert_eq!(rig.engine.reload_settings(true, |_| {}), None);
    assert_eq!(rate(&mut rig).await, Value::Num(2_000_000.0));
    // ...and a refresh takes it.
    call(&mut rig, "library.refresh", &[], 2);
    let limit = row_once(&mut rig, "download.limit", |r| {
        field(r, "source") == &Value::str("default")
    })
    .await;
    assert_eq!(field(&limit, "value"), &Value::Num(0.0));
    assert_eq!(rate(&mut rig).await, Value::Null);
}

/// A reload that read the file before a write must not apply what it read after the
/// write: both wait their turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_reload_and_a_write_of_the_limit_take_turns() {
    let server = MockServer::start().await;
    let (rig, file) = unwatched(&server);
    std::fs::write(&file, "[download]\nlimit = 1048576\n").expect("a file");
    let (told, applied) = std::sync::mpsc::channel();
    let turn = rig.engine.settings_turn();
    let (engine, tell) = (Arc::clone(&rig.engine), told.clone());
    let writer = std::thread::spawn(move || {
        engine
            .store_download_limit("2MiB", |r| tell.send(r).expect("heard"))
            .expect("stored")
    });
    let (engine, tell) = (Arc::clone(&rig.engine), told);
    let reader = std::thread::spawn(move || {
        engine.reload_settings(true, |r| tell.send(r).expect("heard"));
    });
    std::thread::sleep(std::time::Duration::from_millis(300));
    // Neither went while the turn was held.
    assert!(applied.try_recv().is_err());
    let text = std::fs::read_to_string(&file).expect("there");
    assert!(text.contains("limit = 1048576"), "{text}");
    drop(turn);
    assert_eq!(writer.join().expect("no panic"), 2 << 20);
    reader.join().expect("no panic");
    // Whichever went first, the last rate applied is the file's.
    let last = applied.try_iter().last();
    assert_eq!(last, Some(2 << 20));
    let Value::List(rows) = rows(&rig) else {
        panic!("not a list");
    };
    let limit = rows
        .iter()
        .find(|r| field(r, "key") == &Value::str("download.limit"))
        .expect("the limit");
    assert_eq!(field(limit, "value"), &Value::Num(2_097_152.0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_settings_file_saved_by_an_editor_is_read_again() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    // Saved as many editors do: a new file renamed over the old one.
    let new = rig.dir.path().join(".config.toml.swp");
    std::fs::write(&new, "[download]\nlimit = 3000000\n").expect("an edit");
    std::fs::rename(&new, &file).expect("saved");
    let limit = row_once(&mut rig, "download.limit", |r| {
        field(r, "value") == &Value::Num(3_000_000.0)
    })
    .await;
    assert_eq!(field(&limit, "source"), &Value::str("file"));
    assert_eq!(rate(&mut rig).await, Value::Num(3_000_000.0));
}

/// A stopped update is on every `GameSummary` (design 26 §3.2): the library card and the
/// Updates row read it there, and it is the app's own answer, `none` where none stopped.
#[test]
fn a_summary_says_whether_an_update_stopped() {
    use super::engine::summary;
    use super::local::{Built, Machine};

    let state = |stopped: Option<&'static str>, known: bool| {
        let mut machine = Machine::default();
        if known {
            machine.built.insert(
                7,
                Built {
                    linux: true,
                    stopped_update: stopped,
                    ..Built::default()
                },
            );
        }
        let fields = summary(7, "Made Up", &machine);
        let (_, v) = fields
            .iter()
            .find(|(k, _)| *k == "update_state")
            .expect("update_state");
        v.display()
    };
    assert_eq!(state(Some("download_stopped"), true), "download_stopped");
    assert_eq!(state(Some("half_laid"), true), "half_laid");
    assert_eq!(state(None, true), "none");
    // A game that is not set up here has none to finish.
    assert_eq!(state(None, false), "none");
    // Every field the shape names is there, and no other.
    let names: std::collections::BTreeSet<_> = summary(7, "Made Up", &Machine::default())
        .iter()
        .map(|(k, _)| (*k).to_owned())
        .collect();
    let shape: std::collections::BTreeSet<_> = gogo_contract::shapes::GAME_SUMMARY
        .all_fields()
        .iter()
        .map(|f| f.name.to_owned())
        .collect();
    assert_eq!(names, shape);
}
