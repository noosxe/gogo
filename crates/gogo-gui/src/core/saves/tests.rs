//! The cloud-save actions over the real core, on a made-up home and a mock cloud: as
//! `core::local_tests`, each test runs its body in a child process of its own. Nothing
//! here can reach GOG: the storage client and the remote config both point at the mock,
//! and the sign-in and token exchange are made up.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gogo::auth::TokenProvider;
use gogo::cloud::auth::CloudAuth;
use gogo::cloud::error::CloudError;
use gogo::cloud::http::StorageClient;
use gogo::cloud::locations::SkipReason;
use gogo::cloud::record::{self, FileRecord, Record, SyncLock};
use gogo::cloud::storage::{gzip, md5_hex};
use gogo::cloud::testing::{FixedExchange, MainSession, NoManifests, SECRET, keep_manifest};
use gogo::gog::error::AuthError;
use gogo_contract::{Tier, Value, actions};
use gogo_gui_model::{
    HOLD, Invocation, JobState, Modal, PromptAnswer, PromptSpec, Side, SourceKey, Strength,
};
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
    /// The cloud-writes gate.
    writes: bool,
    session: MainSession,
    exchange: FixedExchange,
}

impl Cloud for MockCloud {
    fn writes(&self) -> bool {
        self.writes
    }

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
        Self::gated(false).await
    }

    /// With cloud writes on: to the mock.
    pub async fn writable() -> Arc<MockCloud> {
        Self::gated(true).await
    }

    async fn gated(writes: bool) -> Arc<MockCloud> {
        let cloud = MockCloud {
            writes,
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
        self.list(objects, None).await;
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

    /// Mount the listing of `objects`, answered `times` times.
    async fn list(&self, objects: &[(&str, &[u8])], times: Option<u64>) {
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
        let mock = Mock::given(method("GET"))
            .and(path(format!("/v1/7/{CLIENT}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-container-object-count", objects.len().to_string())
                    .set_body_string(format!("[{}]", listing.join(","))),
            );
        match times {
            Some(n) => {
                mock.up_to_n_times(n)
                    .with_priority(1)
                    .mount(&self.server)
                    .await
            }
            None => mock.mount(&self.server).await,
        }
    }

    /// Serve `first`, and `later` from the `n + 1`th listing on: a cloud that changes
    /// meanwhile.
    pub async fn serve_then(&self, first: &[(&str, &[u8])], n: u64, later: &[(&str, &[u8])]) {
        self.serve(later).await;
        self.list(first, Some(n)).await;
    }

    /// The requests that would have changed the cloud.
    pub async fn changes(&self) -> Vec<String> {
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
        assert_eq!(cloud.changes().await, Vec::<String>::new());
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

/// The card on screen: its text and its tier.
async fn card(app: &mut Driven) -> (String, Tier) {
    app.until("a plan card", |d| {
        matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
    })
    .await;
    let Some(Modal::PlanCard { plan, tier, .. }) = app.model.modal() else {
        unreachable!("just seen");
    };
    let text: Vec<&str> = plan.steps.iter().map(|s| s.text.as_str()).collect();
    (
        format!("{}\n{}", text.join("\n"), plan.warnings.join("\n")),
        tier,
    )
}

/// Hold the button of the strong confirmation on screen.
async fn hold(app: &mut Driven) {
    app.until("a hold", |d| {
        matches!(
            d.model.modal(),
            Some(Modal::Strong {
                strength: Strength::Hold,
                ..
            })
        )
    })
    .await;
    let Some(Modal::Strong { ticket, .. }) = app.model.modal() else {
        unreachable!("just seen");
    };
    let press = app.press(ticket);
    app.model.hold_start(ticket, press);
    app.model.tick(press.at + HOLD);
    app.model.pump();
}

/// How the `n`th job ended, once it has: its state, what it said and why it failed.
async fn job(app: &mut Driven, n: usize) -> (JobState, String) {
    app.until("the job to end", |d| {
        let jobs = d.model.jobs();
        jobs.ids().count() == n
            && jobs
                .ids()
                .last()
                .and_then(|id| jobs.status(id))
                .is_some_and(|s| s.state.is_terminal())
    })
    .await;
    let jobs = app.model.jobs();
    let status = jobs
        .ids()
        .last()
        .and_then(|id| jobs.status(id))
        .expect("the job");
    let mut said: Vec<String> = status.steps.iter().map(|s| s.name.clone()).collect();
    said.extend(status.error.iter().map(|e| e.message.clone()));
    (status.state, said.join("\n"))
}

/// A run's backup folders.
fn backups() -> Vec<PathBuf> {
    let dir = root().join("cloud-saves/backups").join(ID);
    std::fs::read_dir(dir)
        .map(|d| d.map(|e| e.expect("an entry").path()).collect())
        .unwrap_or_default()
}

#[test]
fn a_pull_that_only_adds_files_takes_the_plain_card() {
    if !isolated("a_pull_that_only_adds_files_takes_the_plain_card") {
        return;
    }
    let saves = game();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/theirs.sav", b"only there")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.pull", &[]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Confirm, "{text}");
        assert!(text.contains("1 file not on this computer yet"), "{text}");
        assert!(
            !saves.join("theirs.sav").exists(),
            "nothing before the confirm"
        );
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(said, "1 file downloaded");
        assert_eq!(
            std::fs::read(saves.join("theirs.sav")).expect("pulled"),
            b"only there"
        );
        assert!(backups().is_empty(), "nothing was replaced");
        assert_eq!(cloud.changes().await, Vec::<String>::new());
    });
}

/// Record `name` as synced with `body` on both sides, as on disk now.
fn synced(record: &mut Record, saves: &Path, name: &str, body: &[u8]) {
    let file = saves.join(name);
    std::fs::write(&file, body).expect("a save");
    let meta = std::fs::metadata(&file).expect("its metadata");
    record.files.insert(
        format!("saves/{name}"),
        FileRecord {
            cloud_hash: md5_hex(&gzip(body)),
            local_md5: md5_hex(body),
            size: meta.len(),
            mtime: record::datetime(meta.modified().expect("a time")),
        },
    );
}

fn keep(record: &Record) {
    SyncLock::acquire(&root().join("cloud-saves"), 10)
        .expect("the lock")
        .save(record)
        .expect("a record");
}

/// A save changed in the cloud since the last sync, which a pull overwrites.
fn newer_in_the_cloud() -> PathBuf {
    let saves = game();
    let mut record = Record::new(CLIENT);
    synced(&mut record, &saves, "slot.sav", b"old");
    keep(&record);
    saves
}

#[test]
fn a_pull_that_overwrites_asks_for_a_hold_and_copies_and_snapshots_first() {
    if !isolated("a_pull_that_overwrites_asks_for_a_hold_and_copies_and_snapshots_first") {
        return;
    }
    let saves = newer_in_the_cloud();
    let file = saves.join("slot.sav");
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/slot.sav", b"newer")]).await;
        let mut app = app(&cloud).await;
        app.invoke("snapshot.set_auto", &[("on", Value::Bool(true))]);
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");

        // A snapshot that can't be taken stops the run with the save as it was.
        std::fs::write(root().join("fail-snapshot"), b"").expect("a marker");
        app.invoke("saves.pull", &[]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Destructive, "{text}");
        assert!(
            text.contains("On this computer: saves/slot.sav (3 B, "),
            "{text}"
        );
        assert!(text.contains("keep a copy of everything"), "{text}");
        private(&text);
        app.confirm().await;
        assert_eq!(std::fs::read(&file).expect("there"), b"old");
        hold(&mut app).await;
        let (state, said) = job(&mut app, 2).await;
        assert_eq!(state, JobState::Failed, "{said}");
        assert_eq!(std::fs::read(&file).expect("there"), b"old");
        assert!(backups().is_empty(), "nothing was changed at all");
        app.error().await;

        std::fs::remove_file(root().join("fail-snapshot")).expect("the marker");
        app.invoke("saves.pull", &[]);
        app.confirm().await;
        hold(&mut app).await;
        let (state, said) = job(&mut app, 3).await;
        assert_eq!(state, JobState::Done, "{said}");
        private(&said);
        assert_eq!(std::fs::read(&file).expect("there"), b"newer");
        let kept = backups();
        let [dir] = kept.as_slice() else {
            panic!("one backup: {kept:?}");
        };
        assert_eq!(
            std::fs::read(dir.join("local/saves/slot.sav")).expect("the copy"),
            b"old"
        );
        assert_eq!(cloud.changes().await, Vec::<String>::new());
    });
}

#[test]
fn a_conflict_is_asked_before_the_card() {
    if !isolated("a_conflict_is_asked_before_the_card") {
        return;
    }
    let saves = game();
    std::fs::write(saves.join("a.sav"), b"mine").expect("a save");
    std::fs::write(saves.join("b.sav"), b"mine too").expect("a save");
    run(async {
        let cloud = MockCloud::new().await;
        cloud
            .serve(&[("saves/a.sav", b"theirs"), ("saves/b.sav", b"theirs too")])
            .await;
        let mut app = app(&cloud).await;
        app.invoke("saves.pull", &[]);
        let asked = app
            .answer(|spec| {
                let PromptSpec::Conflicts { files } = spec else {
                    panic!("conflicts: {spec:?}");
                };
                PromptAnswer::Sides(
                    files
                        .iter()
                        .zip([Side::Cloud, Side::Skip])
                        .map(|(f, side)| (f.id.clone(), side))
                        .collect(),
                )
            })
            .await;
        let PromptSpec::Conflicts { files } = asked else {
            unreachable!("just seen");
        };
        assert_eq!(
            files[0].choices,
            [Side::Cloud, Side::Local, Side::Both, Side::Skip]
        );
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Destructive);
        assert!(text.contains("saves/a.sav"), "{text}");
        assert!(text.contains("a conflict you settled"), "{text}");
        assert!(!text.contains("saves/b.sav"), "{text}");
        assert!(text.contains("Skipped and left alone: 1 file"), "{text}");
        app.confirm().await;
        hold(&mut app).await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert!(said.contains("1 file skipped"), "{said}");
        assert_eq!(std::fs::read(saves.join("a.sav")).expect("a"), b"theirs");
        assert_eq!(std::fs::read(saves.join("b.sav")).expect("b"), b"mine too");
    });
}

#[test]
fn a_cloud_that_changed_before_the_confirm_shows_a_new_card() {
    if !isolated("a_cloud_that_changed_before_the_confirm_shows_a_new_card") {
        return;
    }
    let saves = newer_in_the_cloud();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/slot.sav", b"newer")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.pull", &[]);
        card(&mut app).await;
        cloud.serve(&[("saves/slot.sav", b"newer still")]).await;
        // The check comes after the hold: nothing runs on what was shown.
        app.confirm().await;
        hold(&mut app).await;
        app.until("the new card", |d| {
            matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        assert_eq!(app.model.jobs().ids().count(), 0);
        assert_eq!(
            std::fs::read(saves.join("slot.sav")).expect("there"),
            b"old"
        );
    });
}

#[test]
fn a_cloud_that_changed_after_the_confirm_stops_the_job() {
    if !isolated("a_cloud_that_changed_after_the_confirm_stops_the_job") {
        return;
    }
    let saves = newer_in_the_cloud();
    run(async {
        let cloud = MockCloud::new().await;
        // The card's listing and the check after the hold; then it changes.
        cloud
            .serve_then(
                &[("saves/slot.sav", b"newer")],
                2,
                &[("saves/slot.sav", b"newer still")],
            )
            .await;
        let mut app = app(&cloud).await;
        app.invoke("saves.pull", &[]);
        app.confirm().await;
        hold(&mut app).await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Failed, "{said}");
        assert!(said.contains("changed since you confirmed"), "{said}");
        assert_eq!(
            std::fs::read(saves.join("slot.sav")).expect("there"),
            b"old"
        );
        assert!(backups().is_empty());
    });
}

/// Type the game's title into the strong confirmation on screen.
async fn type_title(app: &mut Driven) {
    app.until("a typed confirmation", |d| {
        matches!(
            d.model.modal(),
            Some(Modal::Strong {
                strength: Strength::Typed(_),
                ..
            })
        )
    })
    .await;
    let Some(Modal::Strong {
        ticket,
        strength: Strength::Typed(title),
        ..
    }) = app.model.modal()
    else {
        unreachable!("just seen");
    };
    let title = title.clone();
    let press = app.press(ticket);
    app.model.type_name(ticket, &title, press);
    app.model.pump();
}

/// `slot.sav` changed here since the last sync, `gone.sav` deleted here, and one
/// file that stays, so the folder isn't taken for emptied.
fn changed_here() -> PathBuf {
    let saves = game();
    let mut record = Record::new(CLIENT);
    synced(&mut record, &saves, "slot.sav", b"old");
    synced(&mut record, &saves, "gone.sav", b"gone");
    synced(&mut record, &saves, "same.sav", b"same");
    keep(&record);
    std::fs::write(saves.join("slot.sav"), b"newer here").expect("a save");
    std::fs::remove_file(saves.join("gone.sav")).expect("a save");
    saves
}

const AS_SYNCED: [(&str, &[u8]); 3] = [
    ("saves/slot.sav", b"old"),
    ("saves/gone.sav", b"gone"),
    ("saves/same.sav", b"same"),
];

#[test]
fn push_and_sync_are_refused_while_cloud_writes_are_off() {
    if !isolated("push_and_sync_are_refused_while_cloud_writes_are_off") {
        return;
    }
    changed_here();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&AS_SYNCED).await;
        let mut app = app(&cloud).await;
        for action in ["saves.push", "saves.sync"] {
            app.invoke(action, &[]);
            let said = app.error().await;
            assert!(said.starts_with("Cloud writes are off"), "{said}");
        }
        assert_eq!(cloud.asked().await, 0, "nothing is even read");
        assert_eq!(app.model.jobs().ids().count(), 0);
    });
}

#[test]
fn a_push_that_replaces_cloud_saves_asks_for_the_title_and_copies_them_first() {
    if !isolated("a_push_that_replaces_cloud_saves_asks_for_the_title_and_copies_them_first") {
        return;
    }
    changed_here();
    run(async {
        let cloud = MockCloud::writable().await;
        cloud.serve(&AS_SYNCED).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.push", &[]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Destructive, "{text}");
        assert!(text.contains("In the cloud: saves/slot.sav ("), "{text}");
        assert!(text.contains("In the cloud: saves/gone.sav ("), "{text}");
        assert!(!text.contains("snapshot"), "{text}");
        private(&text);
        app.confirm().await;
        assert_eq!(cloud.changes().await, Vec::<String>::new());
        type_title(&mut app).await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert!(
            said.contains("1 file uploaded") && said.contains("1 file deleted in the cloud"),
            "{said}"
        );
        private(&said);
        let mut changes = cloud.changes().await;
        changes.sort();
        assert_eq!(
            changes,
            [
                format!("DELETE /v1/7/{CLIENT}/saves/gone.sav"),
                format!("PUT /v1/7/{CLIENT}/saves/slot.sav"),
            ]
        );
        let kept = backups();
        let [dir] = kept.as_slice() else {
            panic!("one backup: {kept:?}");
        };
        for (name, body) in [("slot.sav", &b"old"[..]), ("gone.sav", b"gone")] {
            assert_eq!(
                std::fs::read(dir.join("cloud/saves").join(name)).expect("the copy"),
                gzip(body)
            );
        }
    });
}

#[test]
fn a_push_of_new_files_takes_the_plain_card_and_conflicts_offer_no_cloud_side() {
    if !isolated("a_push_of_new_files_takes_the_plain_card_and_conflicts_offer_no_cloud_side") {
        return;
    }
    let saves = game();
    std::fs::write(saves.join("new.sav"), b"only here").expect("a save");
    std::fs::write(saves.join("both.sav"), b"mine").expect("a save");
    run(async {
        let cloud = MockCloud::writable().await;
        cloud.serve(&[("saves/both.sav", b"theirs")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.push", &[]);
        let asked = app
            .answer(|spec| {
                let PromptSpec::Conflicts { files } = spec else {
                    panic!("conflicts: {spec:?}");
                };
                PromptAnswer::Sides(vec![(files[0].id.clone(), Side::Skip)])
            })
            .await;
        let PromptSpec::Conflicts { files } = asked else {
            unreachable!("just seen");
        };
        assert_eq!(files[0].choices, [Side::Local, Side::Skip]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Gated, "{text}");
        assert!(
            text.contains("1 file not in the cloud yet, to upload"),
            "{text}"
        );
        // Nothing in the app takes a cloud write back, an added file included.
        assert!(!reversible(&app));
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(
            cloud.changes().await,
            [format!("PUT /v1/7/{CLIENT}/saves/new.sav")]
        );
    });
}

#[test]
fn a_sync_asks_as_strongly_as_what_it_loses() {
    if !isolated("a_sync_asks_as_strongly_as_what_it_loses") {
        return;
    }
    newer_in_the_cloud();
    run(async {
        let cloud = MockCloud::writable().await;
        cloud.serve(&[("saves/slot.sav", b"newer")]).await;
        let mut app = app(&cloud).await;
        // Only this computer's save is replaced: a hold.
        app.invoke("saves.sync", &[]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Destructive, "{text}");
        app.confirm().await;
        hold(&mut app).await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(cloud.changes().await, Vec::<String>::new());

        // A conflict settled for this computer replaces the cloud's: the title.
        let saves = root()
            .join("games")
            .join(ID)
            .join("prefix/drive_c/users/steamuser/Documents/G");
        std::fs::write(saves.join("slot.sav"), b"played on").expect("a save");
        cloud.serve(&[("saves/slot.sav", b"elsewhere")]).await;
        app.invoke("saves.sync", &[("prefer", Value::str("local"))]);
        let (text, _) = card(&mut app).await;
        assert!(text.contains("In the cloud: "), "{text}");
        assert!(text.contains("settled by the skin's choice"), "{text}");
        app.confirm().await;
        type_title(&mut app).await;
        let (state, said) = job(&mut app, 2).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(
            cloud.changes().await,
            [format!("PUT /v1/7/{CLIENT}/saves/slot.sav")]
        );
    });
}

#[test]
fn a_side_an_action_cant_take_is_refused() {
    if !isolated("a_side_an_action_cant_take_is_refused") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::writable().await;
        let mut app = app(&cloud).await;
        for (action, prefer) in [
            ("saves.pull", "local"),
            ("saves.pull", "newer"),
            ("saves.push", "cloud"),
            ("saves.push", "newer"),
        ] {
            app.invoke(action, &[("prefer", Value::str(prefer))]);
            let said = app.error().await;
            assert!(said.contains("can't be preferred"), "{action}: {said}");
        }
        assert_eq!(cloud.asked().await, 0);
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

    async fn sign_out(&self) -> Result<(), AuthError> {
        unreachable!("it stays signed in")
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

/// Every reason is said in the app's words: no variable, command or core wording, and
/// none of the detail core carries (a path part, a variable's name).
#[test]
fn every_skip_reason_has_the_apps_words() {
    let detail = "XDETAILX";
    for reason in [
        SkipReason::NotAVariable(detail.into()),
        SkipReason::UnknownVariable(detail.into()),
        SkipReason::NotForWindowsBuild,
        SkipReason::BadPath(detail.into()),
        SkipReason::BadName(detail.into()),
        SkipReason::DuplicateName,
        SkipReason::Ambiguous(detail.into()),
        SkipReason::EscapesPrefix,
        SkipReason::BuildFilesUnknown(detail.into()),
    ] {
        let said = super::skip_reason(&reason);
        assert!(!said.is_empty());
        assert_ne!(said, reason.to_string());
        for core in ["<?", "`", detail, "gogo saves"] {
            assert!(!said.contains(core), "{reason:?}: {said}");
        }
    }
}

#[test]
fn skipped_locations_are_named_on_the_check_and_counted_on_the_card() {
    if !isolated("skipped_locations_are_named_on_the_check_and_counted_on_the_card") {
        return;
    }
    game();
    // One usable location, one with a variable gogo doesn't know, one with a `..` part.
    let config = r#"{"content":{"Windows":{"cloudStorage":{"enabled":true,
        "locations":[{"name":"saves","location":"<?DOCUMENTS?>/G"},
                     {"name":"odd","location":"<?NOPE?>/G"},
                     {"name":"up","location":"<?DOCUMENTS?>/../G"}]}}}}"#;
    let expected = [
        ("odd", SkipReason::UnknownVariable("NOPE".into())),
        ("up", SkipReason::BadPath("..".into())),
    ];
    run(async {
        let cloud = MockCloud::new().await;
        cloud
            .serve_config(config, &[("saves/theirs.sav", b"only there")])
            .await;
        let mut app = app(&cloud).await;
        app.invoke("saves.check", &[]);
        let checked = saves_when(&mut app, "to_pull").await;
        assert_shape("game.saves", &checked);
        let Value::List(skipped) = field(&checked, "skipped") else {
            panic!("skipped: {checked:?}");
        };
        let got: Vec<(&Value, &Value)> = skipped
            .iter()
            .map(|s| (field(s, "name"), field(s, "reason")))
            .collect();
        let want: Vec<(Value, Value)> = expected
            .iter()
            .map(|(n, r)| (Value::str(*n), Value::str(super::skip_reason(r))))
            .collect();
        assert_eq!(got, want.iter().map(|(n, r)| (n, r)).collect::<Vec<_>>());
        let said = format!("{checked:?}");
        assert!(
            !said.contains("<?") && !said.contains("saves locations"),
            "{said}"
        );
        assert!(
            !said.contains("can't be synced"),
            "the note is gone: {said}"
        );

        // The card counts them and says where they are named.
        app.invoke("saves.pull", &[]);
        let (text, _) = card(&mut app).await;
        assert!(
            text.contains("2 save locations can't be synced; the Cloud saves tab says why"),
            "{text}"
        );
        assert!(!text.contains("<?") && !text.contains("\"odd\""), "{text}");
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

/// Serve `name` with bytes that aren't what the listing says.
async fn damaged(cloud: &MockCloud, name: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/v1/7/{CLIENT}/{name}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(gzip(b"something else")))
        .with_priority(1)
        .mount(&cloud.server)
        .await;
}

#[test]
fn what_the_card_left_alone_does_not_fail_the_run_and_a_surprise_does() {
    if !isolated("what_the_card_left_alone_does_not_fail_the_run_and_a_surprise_does") {
        return;
    }
    let saves = game();
    // On both sides with no record: compared by content while planning.
    std::fs::write(saves.join("bad.sav"), b"mine").expect("a save");
    run(async {
        let cloud = MockCloud::new().await;
        cloud
            .serve(&[("saves/bad.sav", b"theirs"), ("saves/new.sav", b"new")])
            .await;
        damaged(&cloud, "saves/bad.sav").await;
        let mut app = app(&cloud).await;
        app.invoke("saves.pull", &[]);
        let (text, _) = card(&mut app).await;
        assert!(text.contains("damaged in the cloud: 1 file"), "{text}");
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(std::fs::read(saves.join("new.sav")).expect("new"), b"new");

        // Only downloading finds this one out: the card didn't say.
        cloud
            .serve(&[
                ("saves/bad.sav", b"theirs"),
                ("saves/new.sav", b"new"),
                ("saves/later.sav", b"later"),
            ])
            .await;
        damaged(&cloud, "saves/bad.sav").await;
        std::fs::remove_file(saves.join("bad.sav")).expect("removed");
        app.invoke("saves.pull", &[]);
        app.confirm().await;
        let (state, said) = job(&mut app, 2).await;
        assert_eq!(state, JobState::Failed, "{said}");
        assert!(said.contains("could not be done: 1 file"), "{said}");
    });
}

#[test]
fn keeping_both_loses_nothing_and_takes_the_plain_card() {
    if !isolated("keeping_both_loses_nothing_and_takes_the_plain_card") {
        return;
    }
    let saves = game();
    std::fs::write(saves.join("a.sav"), b"mine").expect("a save");
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/a.sav", b"theirs")]).await;
        let mut app = app(&cloud).await;
        app.invoke("snapshot.set_auto", &[("on", Value::Bool(true))]);
        app.confirm().await;
        job(&mut app, 1).await;
        // A snapshot would fail: none is taken for a `both`.
        std::fs::write(root().join("fail-snapshot"), b"").expect("a marker");
        app.invoke("saves.pull", &[]);
        app.answer(|spec| {
            let PromptSpec::Conflicts { files } = spec else {
                panic!("conflicts: {spec:?}");
            };
            PromptAnswer::Sides(vec![(files[0].id.clone(), Side::Both)])
        })
        .await;
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Confirm, "{text}");
        assert!(text.contains("is kept under another name"), "{text}");
        assert!(text.contains("keep a copy of everything"), "{text}");
        assert!(!text.contains("snapshot"), "{text}");
        app.confirm().await;
        let (state, said) = job(&mut app, 2).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(std::fs::read(saves.join("a.sav")).expect("a"), b"theirs");
        let kept: Vec<Vec<u8>> = std::fs::read_dir(&saves)
            .expect("the folder")
            .map(|e| e.expect("an entry").path())
            .filter(|p| p.file_name().is_some_and(|n| n != "a.sav"))
            .map(|p| std::fs::read(p).expect("the copy"))
            .collect();
        assert_eq!(kept, [b"mine".to_vec()]);
    });
}

#[test]
fn preferring_the_cloud_settles_a_pull_and_the_card_says_who_did() {
    if !isolated("preferring_the_cloud_settles_a_pull_and_the_card_says_who_did") {
        return;
    }
    let saves = game();
    std::fs::write(saves.join("a.sav"), b"mine").expect("a save");
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/a.sav", b"theirs")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.pull", &[("prefer", Value::str("cloud"))]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Destructive, "{text}");
        assert!(text.contains("settled by the skin's choice"), "{text}");
        assert!(!text.contains("you settled"), "{text}");
        app.confirm().await;
        hold(&mut app).await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(std::fs::read(saves.join("a.sav")).expect("a"), b"theirs");
    });
}

/// A confirmed pull whose job waits for the game, as behind a download of it.
async fn queued_pull(app: &mut Driven) -> impl Drop + use<> {
    let downloads = Arc::clone(&app.model.backend().downloads);
    let mut held = downloads.lease(10);
    held.turn().await;
    // The lease is the test's: planning looks only at jobs and builds.
    app.invoke("saves.pull", &[]);
    app.confirm().await;
    hold(app).await;
    app.until("the job", |d| d.model.jobs().ids().count() == 1)
        .await;
    held
}

#[test]
fn a_save_changed_after_the_confirm_is_left_as_it_is() {
    if !isolated("a_save_changed_after_the_confirm_is_left_as_it_is") {
        return;
    }
    let saves = newer_in_the_cloud();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/slot.sav", b"newer")]).await;
        let mut app = app(&cloud).await;
        let held = queued_pull(&mut app).await;
        std::fs::write(saves.join("slot.sav"), b"played since").expect("a save");
        drop(held);
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Failed, "{said}");
        assert!(said.contains("changed since you confirmed"), "{said}");
        assert_eq!(
            std::fs::read(saves.join("slot.sav")).expect("there"),
            b"played since"
        );
        assert!(backups().is_empty());
    });
}

#[test]
fn a_queued_pull_can_be_cancelled() {
    if !isolated("a_queued_pull_can_be_cancelled") {
        return;
    }
    let saves = newer_in_the_cloud();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/slot.sav", b"newer")]).await;
        let mut app = app(&cloud).await;
        let held = queued_pull(&mut app).await;
        let id = app.model.jobs().ids().next().expect("the job").clone();
        let cancel = Invocation::new(actions::action("job.cancel").expect("an action"))
            .arg("job", Value::str(id.as_str()));
        let event = app.event();
        app.model.invoke(&cancel, event);
        drop(held);
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Cancelled, "{said}");
        assert_eq!(
            std::fs::read(saves.join("slot.sav")).expect("there"),
            b"old"
        );
        assert!(backups().is_empty());
    });
}

/// What the card on screen says of undoing it.
fn reversible(app: &Driven) -> bool {
    let Some(Modal::PlanCard { plan, .. }) = app.model.modal() else {
        panic!("a card: {:?}", app.model.modal());
    };
    plan.reversible
}

/// `slot.sav` on both sides with no record, so a conflict; the cloud's copy says it
/// was written in 2024.
fn conflicting(modified: Option<&str>) -> PathBuf {
    let saves = game();
    let file = saves.join("slot.sav");
    std::fs::write(&file, b"mine").expect("a save");
    if let Some(at) = modified {
        let at: jiff::Timestamp = at.parse().expect("a time");
        let at = std::time::UNIX_EPOCH + Duration::from_secs(at.as_second().unsigned_abs());
        std::fs::File::options()
            .write(true)
            .open(&file)
            .expect("the save")
            .set_modified(at)
            .expect("its time");
    }
    saves
}

/// Ask for `action` preferring `prefer`: the card says the choice settled it, and
/// the run leaves `here` on this computer after `writes` to the cloud.
fn preferred(test: &str, action: &str, prefer: &str, modified: Option<&str>, here: &[u8]) {
    if !isolated(test) {
        return;
    }
    let saves = conflicting(modified);
    let cloud_wins = here == b"theirs";
    run(async {
        let cloud = MockCloud::writable().await;
        cloud.serve(&[("saves/slot.sav", b"theirs")]).await;
        let mut app = app(&cloud).await;
        app.invoke(action, &[("prefer", Value::str(prefer))]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Destructive, "{text}");
        assert!(text.contains("settled by the skin's choice"), "{text}");
        assert_eq!(reversible(&app), cloud_wins);
        app.confirm().await;
        if cloud_wins {
            hold(&mut app).await;
        } else {
            type_title(&mut app).await;
        }
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(std::fs::read(saves.join("slot.sav")).expect("there"), here);
        let want = if cloud_wins {
            Vec::new()
        } else {
            vec![format!("PUT /v1/7/{CLIENT}/saves/slot.sav")]
        };
        assert_eq!(cloud.changes().await, want);
    });
}

#[test]
fn a_push_preferring_this_computer_replaces_the_cloud_save() {
    preferred(
        "a_push_preferring_this_computer_replaces_the_cloud_save",
        "saves.push",
        "local",
        None,
        b"mine",
    );
}

#[test]
fn a_sync_preferring_the_cloud_replaces_the_save_here() {
    preferred(
        "a_sync_preferring_the_cloud_replaces_the_save_here",
        "saves.sync",
        "cloud",
        None,
        b"theirs",
    );
}

#[test]
fn a_sync_preferring_the_newer_takes_this_computers_when_it_is() {
    preferred(
        "a_sync_preferring_the_newer_takes_this_computers_when_it_is",
        "saves.sync",
        "newer",
        None,
        b"mine",
    );
}

#[test]
fn a_sync_preferring_the_newer_takes_the_clouds_when_it_is() {
    preferred(
        "a_sync_preferring_the_newer_takes_the_clouds_when_it_is",
        "saves.sync",
        "newer",
        Some("2001-02-03T04:05:06Z"),
        b"theirs",
    );
}

/// The folders of the game's full backups.
fn full_backups() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root().join("cloud-saves/full").join(ID))
        .map(|d| {
            d.map(|e| {
                e.expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_backup_takes_the_plain_card_and_writes_only_its_folder() {
    if !isolated("a_backup_takes_the_plain_card_and_writes_only_its_folder") {
        return;
    }
    let saves = game();
    std::fs::write(saves.join("mine.sav"), b"mine").expect("a save");
    run(async {
        // Cloud writes are off: a backup doesn't ask.
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/theirs.sav", b"only there")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.backup", &[]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Confirm, "{text}");
        assert!(
            text.contains("1 file from the cloud, into a new folder in "),
            "{text}"
        );
        assert!(
            text.contains("Nothing in the game's folders or in the cloud changes"),
            "{text}"
        );
        let outside = root().to_string_lossy().into_owned();
        assert!(!text.contains(&outside), "{text}");
        assert!(full_backups().is_empty(), "nothing before the confirm");
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert!(said.starts_with("1 file downloaded\nBackup in "), "{said}");
        assert!(!said.contains(&outside), "{said}");
        let made = full_backups();
        assert_eq!(made.len(), 1, "{made:?}");
        let file = root()
            .join("cloud-saves/full")
            .join(ID)
            .join(&made[0])
            .join("files/saves/theirs.sav");
        assert_eq!(std::fs::read(file).expect("saved"), b"only there");
        assert_eq!(
            std::fs::read(saves.join("mine.sav")).expect("kept"),
            b"mine"
        );
        assert!(!saves.join("theirs.sav").exists());
        assert!(!root().join("cloud-saves/10.toml").exists(), "no record");
        assert!(backups().is_empty());
        assert_eq!(cloud.changes().await, Vec::<String>::new());
    });
}

/// A card is planned again when it is confirmed, and runs only if it is what was shown:
/// the clock must not be in it (#861, #1103). The sleep passes a whole second, the
/// resolution of every time the runs put in a folder name.
const CLOCK_TICK: Duration = Duration::from_millis(2100);

#[test]
fn a_pull_goes_on_when_the_clock_ticked_since_its_card() {
    if !isolated("a_pull_goes_on_when_the_clock_ticked_since_its_card") {
        return;
    }
    let saves = newer_in_the_cloud();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/slot.sav", b"newer")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.pull", &[]);
        let (shown, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Destructive, "{shown}");
        tokio::time::sleep(CLOCK_TICK).await;
        app.confirm().await;
        hold(&mut app).await;
        // A card that differed would be shown again and nothing would run.
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(
            std::fs::read(saves.join("slot.sav")).expect("there"),
            b"newer"
        );
    });
}

#[test]
fn a_backup_goes_on_when_the_clock_ticked_since_its_card() {
    if !isolated("a_backup_goes_on_when_the_clock_ticked_since_its_card") {
        return;
    }
    let _saves = game();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/theirs.sav", b"only there")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.backup", &[]);
        let (_, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Confirm);
        tokio::time::sleep(CLOCK_TICK).await;
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert_eq!(full_backups().len(), 1);
    });
}

#[test]
fn a_backup_runs_beside_the_game_but_not_beside_another_job() {
    if !isolated("a_backup_runs_beside_the_game_but_not_beside_another_job") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/a.sav", b"a")]).await;
        let mut app = app(&cloud).await;
        let engine = Arc::clone(&app.model.backend().shared.engine);
        assert!(engine.begin_start(10));
        app.invoke("saves.backup", &[]);
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        engine.end_start(10);

        let downloads = Arc::clone(&app.model.backend().downloads);
        let mut held = downloads.lease(10);
        held.turn().await;
        app.invoke("snapshot.set_auto", &[("on", Value::Bool(true))]);
        app.confirm().await;
        app.until("the job", |d| d.model.jobs().ids().count() == 2)
            .await;
        let before = cloud.asked().await;
        app.invoke("saves.backup", &[]);
        let said = app.error().await;
        assert!(said.starts_with("The game is busy"), "{said}");
        assert_eq!(cloud.asked().await, before);
        drop(held);
    });
}

#[test]
fn a_backup_of_nothing_says_so() {
    if !isolated("a_backup_of_nothing_says_so") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        let mut app = app(&cloud).await;
        app.invoke("saves.backup", &[]);
        let said = app.error().await;
        assert!(said.starts_with("Nothing to back up"), "{said}");
        cloud
            .serve_config(
                r#"{"content":{"Windows":{"cloudStorage":{"enabled":false}}}}"#,
                &[],
            )
            .await;
        // The first answer is cached for a day.
        std::fs::remove_dir_all(gogo::state::cache::cache_dir().join("remote-config"))
            .expect("the cache");
        app.invoke("saves.backup", &[]);
        let said = app.error().await;
        assert!(said.starts_with("This game has no cloud saves"), "{said}");
        assert!(full_backups().is_empty());
    });
}

#[test]
fn a_backup_that_misses_a_file_fails() {
    if !isolated("a_backup_that_misses_a_file_fails") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        cloud
            .serve(&[("saves/bad.sav", b"theirs"), ("saves/new.sav", b"new")])
            .await;
        damaged(&cloud, "saves/bad.sav").await;
        let mut app = app(&cloud).await;
        app.invoke("saves.backup", &[]);
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Failed, "{said}");
        assert!(said.contains("1 file could not be saved"), "{said}");
        assert!(said.contains("1 of 2 files saved, in "), "{said}");
        let made = full_backups();
        assert!(made.len() == 1 && made[0].ends_with(".partial"), "{made:?}");
    });
}

/// Files of a backup too many for one batch of downloads, each answered late.
async fn slow(cloud: &MockCloud) {
    let names: Vec<String> = (0..6).map(|i| format!("saves/{i}.sav")).collect();
    let objects: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), n.as_bytes())).collect();
    cloud.serve(&objects).await;
    for (name, body) in objects {
        Mock::given(method("GET"))
            .and(path(format!("/v1/7/{CLIENT}/{name}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_bytes(gzip(body))
                    .set_delay(Duration::from_millis(800)),
            )
            .with_priority(1)
            .mount(&cloud.server)
            .await;
    }
}

/// A confirmed backup whose first downloads are on their way.
async fn downloading(app: &mut Driven, cloud: &MockCloud) {
    app.invoke("saves.backup", &[]);
    app.confirm().await;
    // The card's listing, then the job's.
    let started = Instant::now();
    loop {
        app.model.pump();
        let requests = cloud.server.received_requests().await.expect("recorded");
        if requests.iter().any(|r| r.url.path().ends_with(".sav")) {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no download");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The backup stopped after its first batch, and kept what it had.
async fn cancelled(app: &mut Driven) {
    let (state, said) = job(app, 1).await;
    assert_eq!(state, JobState::Cancelled, "{said}");
    let made = full_backups();
    assert!(made.len() == 1 && made[0].ends_with(".partial"), "{made:?}");
    let kept = root()
        .join("cloud-saves/full")
        .join(ID)
        .join(&made[0])
        .join("files/saves");
    assert_eq!(std::fs::read_dir(kept).expect("files").count(), 4);
}

#[test]
fn a_running_backup_can_be_cancelled() {
    if !isolated("a_running_backup_can_be_cancelled") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        slow(&cloud).await;
        let mut app = app(&cloud).await;
        downloading(&mut app, &cloud).await;
        let id = app.model.jobs().ids().next().expect("the job").clone();
        assert!(app.model.jobs().status(&id).expect("its status").stoppable);
        let cancel = Invocation::new(actions::action("job.cancel").expect("an action"))
            .arg("job", Value::str(id.as_str()));
        let event = app.event();
        app.model.invoke(&cancel, event);
        cancelled(&mut app).await;
    });
}

#[test]
fn closing_the_app_stops_a_backup() {
    if !isolated("closing_the_app_stops_a_backup") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        slow(&cloud).await;
        let mut app = app(&cloud).await;
        downloading(&mut app, &cloud).await;
        app.model.backend().actions().shutdown().await;
        cancelled(&mut app).await;
    });
}

#[test]
fn a_backup_is_held_to_its_card() {
    if !isolated("a_backup_is_held_to_its_card") {
        return;
    }
    game();
    // Doesn't compress: more than the margin once it is in the cloud.
    let mut seed = 1u32;
    let big: Vec<u8> = (0..2 << 20)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect();
    run(async {
        let cloud = MockCloud::new().await;
        // The card's listing and the confirm's check see one file; the job, more.
        cloud
            .serve_then(
                &[("saves/a.sav", b"a")],
                2,
                &[("saves/a.sav", b"a"), ("saves/big.sav", &big)],
            )
            .await;
        let mut app = app(&cloud).await;
        app.invoke("saves.backup", &[]);
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Failed, "{said}");
        assert!(said.contains("grew since you confirmed"), "{said}");
        assert!(full_backups().is_empty());
    });
}

#[test]
fn a_backup_of_deletion_markers_alone_records_them() {
    if !isolated("a_backup_of_deletion_markers_alone_records_them") {
        return;
    }
    game();
    run(async {
        let cloud = MockCloud::new().await;
        cloud.serve(&[("saves/gone.sav", b"")]).await;
        let mut app = app(&cloud).await;
        app.invoke("saves.backup", &[]);
        let (text, tier) = card(&mut app).await;
        assert_eq!(tier, Tier::Confirm, "{text}");
        assert!(
            text.contains("note of its 1 deletion marker goes into a new folder in "),
            "{text}"
        );
        app.confirm().await;
        let (state, said) = job(&mut app, 1).await;
        assert_eq!(state, JobState::Done, "{said}");
        assert!(said.starts_with("1 deletion marker noted"), "{said}");
        assert_eq!(full_backups().len(), 1);
    });
}
