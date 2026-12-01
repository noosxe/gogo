//! The cloud-save actions over the real core, on a made-up home and a mock cloud: as
//! `core::local_tests`, each test runs its body in a child process of its own. Nothing
//! here can reach GOG: the storage client and the remote config both point at the mock,
//! and the sign-in and token exchange are made up.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gogo::auth::TokenProvider;
use gogo::cloud::auth::CloudAuth;
use gogo::cloud::error::CloudError;
use gogo::cloud::http::StorageClient;
use gogo::cloud::storage::{gzip, md5_hex};
use gogo::cloud::testing::{FixedExchange, MainSession, NoManifests, SECRET, keep_manifest};
use gogo::gog::error::AuthError;
use gogo_contract::{Value, actions};
use gogo_gui_model::{Invocation, SourceKey};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::Cloud;
use crate::core::account::Account;
use crate::core::actions::tests::Driven;
use crate::core::local_tests::{ID, build_game, isolated_in, root, tree};
use crate::core::play::Ended;
use crate::core::tests::{EXITS, SignedIn, assert_shape, field, value};

const CLIENT: &str = "11111111111111111";
const CONFIG: &str = r#"{"content":{"Windows":{"cloudStorage":{"enabled":true,
    "locations":[{"name":"saves","location":"<?DOCUMENTS?>/G"}]}}}}"#;
/// The uploader's mtime the mock storage sends.
const UPLOADED: &str = "2024-02-11T03:49:20Z";

fn isolated(test: &str) -> bool {
    isolated_in("core::saves::tests", test, false)
}

/// The cloud as a mock server.
pub(super) struct MockCloud {
    pub server: MockServer,
    session: MainSession,
    exchange: FixedExchange,
}

impl Cloud for MockCloud {
    fn config_base(&self) -> String {
        self.server.uri()
    }

    fn storage(&self) -> Result<StorageClient, CloudError> {
        StorageClient::with_base(
            format!("{}/v1/", self.server.uri())
                .parse()
                .expect("the mock's address"),
        )
    }

    fn auth<'a>(&'a self, _: &'a dyn TokenProvider) -> Result<CloudAuth<'a>, CloudError> {
        Ok(CloudAuth::with_parts(
            &self.session,
            || Ok(()),
            NoManifests,
            &self.exchange,
        ))
    }
}

impl MockCloud {
    pub async fn new() -> Arc<MockCloud> {
        let cloud = MockCloud {
            server: MockServer::start().await,
            session: MainSession::new(),
            exchange: FixedExchange::default(),
        };
        cloud.serve(&[]).await;
        Arc::new(cloud)
    }

    pub async fn serve(&self, objects: &[(&str, &[u8])]) {
        self.serve_config(CONFIG, objects).await;
    }

    /// Serve `config`, and `objects` (name and plain content) as the listing and as
    /// objects; every write is accepted.
    pub async fn serve_config(&self, config: &str, objects: &[(&str, &[u8])]) {
        self.server.reset().await;
        Mock::given(method("GET"))
            .and(path(format!("/components/galaxy_client/clients/{CLIENT}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(config))
            .mount(&self.server)
            .await;
        let listing: Vec<String> = objects
            .iter()
            .map(|(name, body)| {
                let stored = gzip(body);
                format!(
                    r#"{{"name":"{name}","bytes":{},"hash":"{}","last_modified":"2024-02-11T03:49:21.000000"}}"#,
                    stored.len(),
                    md5_hex(&stored),
                )
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/v1/7/{CLIENT}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-container-object-count", objects.len().to_string())
                    .set_body_string(format!("[{}]", listing.join(","))),
            )
            .mount(&self.server)
            .await;
        for (name, body) in objects {
            let stored = gzip(body);
            let at = format!("/v1/7/{CLIENT}/{name}");
            Mock::given(method("HEAD"))
                .and(path(at.clone()))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("etag", md5_hex(&stored))
                        .insert_header("x-object-meta-locallastmodified", UPLOADED),
                )
                .mount(&self.server)
                .await;
            Mock::given(method("GET"))
                .and(path(at))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("x-object-meta-locallastmodified", UPLOADED)
                        .set_body_bytes(stored),
                )
                .mount(&self.server)
                .await;
        }
        for verb in ["PUT", "DELETE"] {
            Mock::given(method(verb))
                .respond_with(ResponseTemplate::new(201))
                .mount(&self.server)
                .await;
        }
    }

    /// The requests that would have changed the cloud.
    pub async fn writes(&self) -> Vec<String> {
        self.server
            .received_requests()
            .await
            .expect("recorded")
            .iter()
            .filter(|r| !matches!(r.method.as_str(), "GET" | "HEAD"))
            .map(|r| format!("{} {}", r.method, r.url.path()))
            .collect()
    }

    pub async fn asked(&self) -> usize {
        self.server
            .received_requests()
            .await
            .expect("recorded")
            .len()
    }
}

/// A built Linux game with cloud saves, and its save folder.
pub(super) fn game() -> PathBuf {
    build_game();
    let dir = root().join("games").join(ID);
    std::fs::write(
        dir.join("game/goggame-10.info"),
        format!(r#"{{"gameId":"10","rootGameId":"10","clientId":"{CLIENT}","name":"Made Up"}}"#),
    )
    .expect("an info file");
    keep_manifest(&dir, CLIENT);
    let saves = dir.join("prefix/drive_c/users/steamuser/Documents/G");
    std::fs::create_dir_all(&saves).expect("the save folder");
    saves
}

pub(super) fn run<F: std::future::Future<Output = ()>>(body: F) {
    tokio::runtime::Runtime::new()
        .expect("a runtime")
        .block_on(body);
}

pub(super) async fn app(cloud: &Arc<MockCloud>) -> Driven {
    Driven::over(
        Arc::new(SignedIn(true)),
        Arc::clone(cloud) as Arc<dyn Cloud>,
    )
    .await
}

/// The `game.saves` value once its state is `state`.
pub(super) async fn saves_when(app: &mut Driven, state: &str) -> Value {
    let key = SourceKey::new("game.saves", &[ID]).expect("a source");
    app.model.watch(&key);
    let started = Instant::now();
    loop {
        app.model.pump();
        if let Some(saves) = app.model.value(&key)
            && field(saves, "state") == &Value::str(state)
        {
            return saves.clone();
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "never {state}: {:?}, {:?}",
            app.model.value(&key),
            app.model.modal()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// `library.refresh`: it takes no game.
fn refresh(app: &mut Driven) {
    let event = app.event();
    let action = actions::action("library.refresh").expect("an action");
    app.model.invoke(&Invocation::new(action), event);
    app.model.pump();
}

/// No secret, token, user or client id, and no folder of this machine.
#[track_caller]
pub(super) fn private(said: &str) {
    let home = std::env::var("HOME").expect("set for the child");
    for bad in [
        SECRET,
        CLIENT,
        "made-up-game-token",
        "made-up-access",
        &home,
    ] {
        assert!(!said.contains(bad), "shows {bad}: {said}");
    }
}

#[test]
fn a_check_compares_with_the_cloud_and_reading_stays_local() {
    if !isolated("a_check_compares_with_the_cloud_and_reading_stays_local") {
        return;
    }
    let saves = game();
    std::fs::write(saves.join("mine.sav"), b"only here").expect("a save");
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/theirs.sav", b"only there")]).await;
        let mut app = app(&cloud).await;

        let before = value(&mut app.model, "game.saves", &[ID]).await;
        assert_eq!(field(&before, "state"), &Value::str("unchecked"));
        assert_eq!(cloud.asked().await, 0, "a read asks nothing");

        let disk = tree(&root().join("games"));
        app.invoke("saves.check", &[]);
        let checked = saves_when(&mut app, "to_pull").await;
        assert_shape("game.saves", &checked);
        let counts = field(&checked, "counts");
        assert_eq!(field(counts, "pull"), &Value::Num(1.0));
        assert_eq!(field(counts, "push"), &Value::Num(1.0));
        assert_eq!(field(counts, "conflict"), &Value::Num(0.0));
        let Value::List(files) = field(&checked, "files") else {
            panic!("files: {checked:?}");
        };
        let names: Vec<_> = files.iter().map(|f| field(f, "display_path")).collect();
        assert_eq!(
            names,
            [
                &Value::str("saves/mine.sav"),
                &Value::str("saves/theirs.sav")
            ]
        );
        assert!(matches!(field(&checked, "checked_at"), Value::Num(n) if *n > 0.0));
        private(&format!("{checked:?}"));
        assert_eq!(cloud.writes().await, Vec::<String>::new());
        assert_eq!(tree(&root().join("games")), disk, "the game is untouched");
        assert!(!root().join("cloud-saves").exists(), "no record, no lock");

        // Reading again asks nothing more.
        let asked = cloud.asked().await;
        refresh(&mut app);
        saves_when(&mut app, "to_pull").await;
        assert_eq!(cloud.asked().await, asked);

        // A sync made elsewhere (the CLI) makes the check stale.
        std::fs::create_dir_all(root().join("cloud-saves")).expect("a folder");
        std::fs::write(
            root().join("cloud-saves/10.toml"),
            format!("schema = 1\nclient_id = \"{CLIENT}\"\nlast_sync = 2001-02-03T04:05:06Z\n"),
        )
        .expect("a record");
        refresh(&mut app);
        saves_when(&mut app, "unchecked").await;
    });
}

#[test]
fn a_check_says_when_a_game_has_cloud_saves_off() {
    if !isolated("a_check_says_when_a_game_has_cloud_saves_off") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        cloud
            .serve_config(
                r#"{"content":{"Windows":{"cloudStorage":{"enabled":false}}}}"#,
                &[],
            )
            .await;
        // Nobody needs to be signed in to be told so.
        let mut app =
            Driven::over(Arc::new(SignedIn(false)), cloud.clone() as Arc<dyn Cloud>).await;
        app.invoke("saves.check", &[]);
        saves_when(&mut app, "disabled").await;
        assert_eq!(cloud.asked().await, 1, "the configuration alone");
    });
}

#[test]
fn a_check_that_fails_says_so_in_the_apps_words() {
    if !isolated("a_check_that_fails_says_so_in_the_apps_words") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        let mut app =
            Driven::over(Arc::new(SignedIn(false)), cloud.clone() as Arc<dyn Cloud>).await;
        app.invoke("saves.check", &[]);
        let said = app.error().await;
        assert_eq!(
            said,
            "The saves could not be checked: GOG did not accept the sign-in."
        );
        private(&said);
        assert_eq!(
            field(&value(&mut app.model, "game.saves", &[ID]).await, "state"),
            &Value::str("unchecked")
        );
    });
}

/// An account that counts how often it is kept, and lets one sign in.
#[derive(Default)]
struct Counting(AtomicUsize);

#[async_trait::async_trait]
impl Account for Counting {
    async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError> {
        SignedIn(true).session().await
    }

    async fn username(&self, session: &dyn TokenProvider) -> Result<Option<String>, AuthError> {
        SignedIn(true).username(session).await
    }

    async fn login(&self, _: zeroize::Zeroizing<String>) -> Result<(), AuthError> {
        Ok(())
    }

    async fn persist(&self) -> Result<(), AuthError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn the_sign_in_is_kept_after_a_refresh_and_after_a_check_that_fails() {
    if !isolated("the_sign_in_is_kept_after_a_refresh_and_after_a_check_that_fails") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        // The listing answers with an error: the check fails after the token.
        cloud.server.reset().await;
        Mock::given(method("GET"))
            .and(path(format!("/components/galaxy_client/clients/{CLIENT}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(CONFIG))
            .mount(&cloud.server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/7/{CLIENT}")))
            .respond_with(ResponseTemplate::new(400))
            .mount(&cloud.server)
            .await;
        let account = Arc::new(Counting::default());
        let mut app = Driven::over(account.clone(), cloud.clone() as Arc<dyn Cloud>).await;
        app.invoke("saves.check", &[]);
        let said = app.error().await;
        assert!(said.starts_with("The saves could not be checked"), "{said}");
        assert!(account.0.load(Ordering::SeqCst) >= 2, "kept on the way out");

        // What a run is handed keeps a refresh at once, in the middle of it.
        let before = account.0.load(Ordering::SeqCst);
        let engine = Arc::clone(&app.model.backend().shared.engine);
        let session = MainSession::new();
        engine
            .one_refresh(&session)
            .bearer()
            .await
            .expect("a token");
        assert_eq!(account.0.load(Ordering::SeqCst), before + 1);
    });
}

#[test]
fn a_check_is_refused_while_the_game_is_busy_or_starting() {
    if !isolated("a_check_is_refused_while_the_game_is_busy_or_starting") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        let mut app = app(&cloud).await;
        let engine = Arc::clone(&app.model.backend().shared.engine);
        assert!(engine.begin_start(10));
        app.invoke("saves.check", &[]);
        let said = app.error().await;
        assert!(said.contains("starting"), "{said}");
        engine.end_start(10);

        // A job that waits for the game, as behind a download of it.
        let downloads = Arc::clone(&app.model.backend().downloads);
        let mut held = downloads.lease(10);
        held.turn().await;
        app.invoke("snapshot.set_auto", &[("on", Value::Bool(true))]);
        app.confirm().await;
        app.until("the job", |d| d.model.jobs().ids().count() == 1)
            .await;
        app.invoke("saves.check", &[]);
        let said = app.error().await;
        assert!(said.starts_with("The game is busy"), "{said}");
        assert_eq!(cloud.asked().await, 0);
        drop(held);
    });
}

#[test]
fn a_check_is_dropped_when_the_game_starts_and_exits_and_at_a_sign_in() {
    if !isolated("a_check_is_dropped_when_the_game_starts_and_exits_and_at_a_sign_in") {
        return;
    }
    game();
    let dir = root().join("games").join(ID);
    for (file, text) in [("launch.sh", "#!/bin/sh\nexit 99\n"), ("launch.conf", "")] {
        std::fs::write(dir.join(file), text).expect("a launcher");
    }
    std::fs::write(
        dir.join("game/goggame-10.info"),
        format!(
            r#"{{"gameId":"10","rootGameId":"10","clientId":"{CLIENT}","name":"Made Up",
            "playTasks":[{{"name":"Made Up","path":"game.exe","type":"FileTask",
            "category":"game","isPrimary":true}}]}}"#
        ),
    )
    .expect("an info file");
    std::fs::write(dir.join("game/game.exe"), "").expect("a program");
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/theirs.sav", b"only there")]).await;
        let account = Arc::new(Counting::default());
        let mut app = Driven::over(account, cloud.clone() as Arc<dyn Cloud>).await;
        app.invoke("saves.check", &[]);
        saves_when(&mut app, "to_pull").await;

        app.invoke("game.play", &[]);
        // Dropped at once; the source says so at its next read.
        refresh(&mut app);
        saves_when(&mut app, "unchecked").await;

        // Its launcher registers: the game runs, and may be checked.
        let stat = std::fs::read_to_string("/proc/self/stat").expect("a stat");
        let started = stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.split_whitespace().nth(19))
            .expect("a start time");
        std::fs::create_dir_all(dir.join(".launchers")).expect("a folder");
        std::fs::write(
            dir.join(".launchers").join(std::process::id().to_string()),
            started,
        )
        .expect("a record");
        let engine = Arc::clone(&app.model.backend().shared.engine);
        app.until("it runs", |_| !engine.any_starting()).await;
        app.invoke("saves.check", &[]);
        saves_when(&mut app, "to_pull").await;

        *EXITS.lock().expect("exits") = Some(Ended::Well);
        saves_when(&mut app, "unchecked").await;

        std::fs::remove_dir_all(dir.join(".launchers")).expect("removed");
        app.invoke("saves.check", &[]);
        saves_when(&mut app, "to_pull").await;
        engine
            .sign_in(zeroize::Zeroizing::new("made-up".to_string()))
            .await
            .expect("signed in");
        refresh(&mut app);
        saves_when(&mut app, "unchecked").await;
    });
}

#[test]
fn a_check_says_nothing_is_in_sync_that_was_not_compared() {
    if !isolated("a_check_says_nothing_is_in_sync_that_was_not_compared") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        // A file under no location of the configuration.
        cloud.serve(&[("elsewhere/a.sav", b"theirs")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.check", &[]);
        app.until("the check", |d| {
            d.model.backend().shared.engine.any_check(10)
        })
        .await;
        refresh(&mut app);
        let saves = value(&mut app.model, "game.saves", &[ID]).await;
        assert_eq!(
            field(&saves, "state"),
            &Value::str("unchecked"),
            "{saves:?}"
        );
        let Value::List(notes) = field(&saves, "notes") else {
            panic!("notes: {saves:?}");
        };
        assert!(format!("{notes:?}").contains("no place"), "{notes:?}");
    });
}

#[test]
fn a_record_of_another_client_and_its_marks_are_told_as_status_tells_them() {
    if !isolated("a_record_of_another_client_and_its_marks_are_told_as_status_tells_them") {
        return;
    }
    game();
    std::fs::create_dir_all(root().join("cloud-saves")).expect("a folder");
    let record = |client: &str, marks: &str| {
        std::fs::write(
            root().join("cloud-saves/10.toml"),
            format!(
                "schema = 1\nclient_id = \"{client}\"\nlast_sync = 2001-02-03T04:05:06Z\n{marks}"
            ),
        )
        .expect("a record");
    };
    run(async {
        let cloud = MockCloud::new().await;
        let mut app = app(&cloud).await;
        record(
            "99999999999999999",
            "pending_push = true\nrolled_back = 2001-02-04T00:00:00Z\n",
        );
        app.invoke("saves.check", &[]);
        // Another client's: no record, so neither its marks nor its time; and the
        // check stays, though the file on disk still has that time.
        let saves = saves_when(&mut app, "in_sync").await;
        assert_eq!(field(&saves, "last_sync"), &Value::Null);
        let notes = format!("{:?}", field(&saves, "notes"));
        assert!(notes.contains("another edition"), "{notes}");
        assert!(
            !notes.contains("rolled back") && !notes.contains("pending"),
            "{notes}"
        );

        record(
            CLIENT,
            "pending_push = true\nrolled_back = 2001-02-04T00:00:00Z\n",
        );
        app.invoke("saves.check", &[]);
        let saves = saves_when(&mut app, "to_push").await;
        let notes = format!("{:?}", field(&saves, "notes"));
        assert!(
            notes.contains("rolled back") && notes.contains("pending"),
            "{notes}"
        );
    });
}
