//! The real adapter over a local server standing in for GOG, a canned account and a
//! canned machine. Nothing here talks to GOG or reads this machine's state.

use gogo::auth::sign_out::Purged;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gogo::auth::TokenProvider;
use gogo::gog::endpoints::Endpoints;
use gogo::gog::error::AuthError;
use gogo_contract::{Value, actions, shapes, sources};
use gogo_gui_model::{InputEvent, Invocation, Modal, Model, Retry, SourceKey};
use gogo_ui_scene::{ImageKey, ImageStore};
use image::ImageFormat;
use wiremock::matchers::{header, header_exists, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::account::Account;
use super::art::ArtStore;
use super::browser::Browser;
use super::engine::PAGES_KEPT;
use super::local::{
    Built, Check, Checks, Installed, Local, Machine, Saves, Shelved, Snapshots, Unread,
    UnreadRecords, Unreadable,
};
use super::play::{Ended, Launcher, Started};
use super::{CoreBackend, Engine, Parts};
use crate::data::Data;
use crate::page::{DrawError, Page};

pub(crate) const ACCESS: &str = "FAKE-ACCESS-5b1f0c9d2e";

struct Token;

#[async_trait]
impl TokenProvider for Token {
    async fn bearer(&self) -> Result<String, AuthError> {
        Ok(ACCESS.to_string())
    }

    fn user_id(&self) -> Option<u64> {
        Some(1)
    }
}

pub(crate) struct SignedIn(pub(crate) bool);

#[async_trait]
impl Account for SignedIn {
    async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError> {
        Ok(self.0.then(|| Arc::new(Token) as Arc<dyn TokenProvider>))
    }

    async fn username(&self, _: &dyn TokenProvider) -> Result<Option<String>, AuthError> {
        Ok(Some("made_up_player".to_string()))
    }

    async fn login(&self, _: zeroize::Zeroizing<String>) -> Result<(), AuthError> {
        Err(AuthError::LoginAborted)
    }

    async fn sign_out(&self) -> Result<(), AuthError> {
        unreachable!("it stays as it is made")
    }
}

/// The folders [`NoBrowser`] was asked to open. A test that reads it runs in a
/// process of its own.
pub(crate) static OPENED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// What [`NoLauncher`] was asked to start, and what its launchers end with: nothing
/// while they run. A test that uses them runs in a process of its own.
pub(crate) static LAUNCHED: std::sync::Mutex<Vec<(PathBuf, Vec<std::ffi::OsString>)>> =
    std::sync::Mutex::new(Vec::new());
/// The file the last launcher was asked to create when the game ran.
pub(crate) static STARTED: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
pub(crate) static EXITS: std::sync::Mutex<Option<Ended>> = std::sync::Mutex::new(None);

/// Starts nothing. Its launchers have the test's own pid, so that a test can write
/// the record a live one would.
pub(crate) struct NoLauncher;

impl Launcher for NoLauncher {
    fn start(
        &self,
        program: &std::path::Path,
        args: &[std::ffi::OsString],
        started: Option<&std::path::Path>,
    ) -> std::io::Result<Box<dyn Started>> {
        *STARTED.lock().expect("started") = started.map(std::path::Path::to_path_buf);
        let mut launched = LAUNCHED.lock().expect("launched");
        launched.push((program.to_path_buf(), args.to_vec()));
        Ok(Box::new(Pretend))
    }
}

struct Pretend;

impl Started for Pretend {
    fn pid(&self) -> u32 {
        std::process::id()
    }

    fn ended(&mut self) -> Option<Ended> {
        *EXITS.lock().expect("exits")
    }
}

/// The addresses [`NoBrowser`] was asked to open, as [`OPENED`].
pub(crate) static VISITED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Opens nothing.
pub(crate) struct NoBrowser;

impl Browser for NoBrowser {
    fn open(&self, url: &str) -> bool {
        VISITED.lock().expect("visited").push(url.to_string());
        true
    }

    fn open_dir(&self, dir: &std::path::Path) -> bool {
        OPENED.lock().expect("opened").push(dir.to_path_buf());
        true
    }

    fn open_file(&self, file: &std::path::Path) -> bool {
        OPENED.lock().expect("opened").push(file.to_path_buf());
        true
    }
}

/// Game 10 is built; nothing else is on this machine.
pub(crate) struct Canned;

impl Local for Canned {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Ok(HashMap::from([(
            10,
            Built {
                linux: true,
                bytes: 4096,
                runtime: Some("ge-proton/1".to_string()),
                installed_build: Some(("1.0".to_string(), "b1".to_string())),
                ..Built::default()
            },
        )]))
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }
}

const LIBRARY: &str = r#"{"page":1,"totalPages":1,"products":[
    {"id":10,"title":"Made Up","slug":"made_up","isGame":true},
    {"id":11,"title":"Nothing Real","isGame":true}]}"#;

const DETAIL: &str = r#"{"id":10,"title":"Made Up",
    "downloads":{"installers":[{"id":"en1","name":"setup","os":"windows",
        "language":"en","language_full":"English","total_size":100,
        "files":[{"id":"en1f","size":100,"downlink":"/products/10/downlink/installer/en1f"}]}]},
    "expanded_dlcs":[{"id":12,"title":"More","downloads":{"installers":[
        {"id":"en2","os":"windows","language":"en","total_size":5,
         "files":[{"id":"en2f","size":5,"downlink":"/x"}]}]}}]}"#;

fn page(server: &str) -> String {
    format!(
        r#"{{"description":"<p>Made &amp; up.</p><a href='https://example.com'>x</a>",
        "_links":{{"boxArtImage":{{"href":"{server}/box.jpg"}},
                  "galaxyBackgroundImage":{{"href":"{server}/away.jpg"}}}},
        "_embedded":{{"product":{{"title":"Made Up","globalReleaseDate":"2001-02-03"}},
            "developers":[{{"name":"Nobody"}}],"publishers":[{{"name":"No One"}}],
            "tags":[{{"name":"Puzzle"}}]}}}}"#
    )
}

/// GOG's endpoints, made up.
pub(crate) async fn gog() -> MockServer {
    let server = MockServer::start().await;
    let bearer = format!("Bearer {ACCESS}");
    let json =
        |body: &str| ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/json");
    Mock::given(path("/account/getFilteredProducts"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(json(LIBRARY))
        .mount(&server)
        .await;
    Mock::given(path("/products/10"))
        .and(header("authorization", bearer.as_str()))
        .respond_with(json(DETAIL))
        .mount(&server)
        .await;
    Mock::given(path("/user/data/games"))
        .respond_with(json(r#"{"owned":[10,12]}"#))
        .mount(&server)
        .await;
    Mock::given(path("/v2/games/10"))
        .respond_with(json(&page(&server.uri())))
        .mount(&server)
        .await;
    let jpeg = super::art::tests::encoded(40, 60, ImageFormat::Jpeg);
    Mock::given(path("/box.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(jpeg))
        .mount(&server)
        .await;
    // A redirect off the allowed server.
    Mock::given(path("/away.jpg"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "http://127.0.0.1:9/b.jpg"),
        )
        .mount(&server)
        .await;
    // Pictures never carry a credential.
    for picture in ["/box.jpg", "/away.jpg", "/v2/games/10"] {
        Mock::given(path(picture))
            .and(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(500))
            .with_priority(1)
            .expect(0)
            .mount(&server)
            .await;
    }
    server
}

/// A scratch folder under `target/`, removed when dropped. It is 0700 whatever the
/// umask, since gogo refuses a folder others can write.
pub(crate) fn scratch() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt as _;
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/gui-tests");
    std::fs::create_dir_all(&base).expect("a folder under target");
    // It is on the way to the leaf, so it must be private too.
    std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).expect("a mode");
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(base)
        .expect("a scratch folder")
}

pub(crate) struct Rig {
    pub model: Model<CoreBackend>,
    pub engine: Arc<Engine>,
    pub(crate) dir: tempfile::TempDir,
}

pub(crate) fn rig(server: &MockServer, account: Arc<dyn Account>) -> Rig {
    rig_on(server, account, Arc::new(Canned))
}

pub(crate) fn rig_on(server: &MockServer, account: Arc<dyn Account>, local: Arc<dyn Local>) -> Rig {
    rig_with(
        server,
        account,
        local,
        Arc::new(super::install::NoPipelines),
    )
}

pub(crate) fn rig_with(
    server: &MockServer,
    account: Arc<dyn Account>,
    local: Arc<dyn Local>,
    pipelines: Arc<dyn super::install::Pipelines>,
) -> Rig {
    rig_cloud(server, account, local, pipelines, Arc::new(NoCloud))
}

/// No test reaches GOG's cloud saves: a mock does, or nothing.
pub(crate) struct NoCloud;

impl super::saves::Cloud for NoCloud {
    fn writes(&self) -> bool {
        false
    }

    fn config_base(&self) -> String {
        "http://127.0.0.1:1".to_string()
    }

    fn storage(&self) -> Result<gogo::cloud::http::StorageClient, gogo::cloud::error::CloudError> {
        Err(gogo::cloud::error::CloudError::NotLoggedIn)
    }

    fn auth<'a>(
        &'a self,
        _: &'a dyn TokenProvider,
    ) -> Result<gogo::cloud::auth::CloudAuth<'a>, gogo::cloud::error::CloudError> {
        Err(gogo::cloud::error::CloudError::NotLoggedIn)
    }
}

/// [`rig_with`] over `cloud`.
pub(crate) fn rig_cloud(
    server: &MockServer,
    account: Arc<dyn Account>,
    local: Arc<dyn Local>,
    pipelines: Arc<dyn super::install::Pipelines>,
    cloud: Arc<dyn super::saves::Cloud>,
) -> Rig {
    rig_at(server, account, local, pipelines, cloud, "config.toml")
}

/// A rig whose settings file is at `config` in its folder: under a folder not made
/// yet, nothing watches it until it is made and the library is refreshed.
pub(crate) fn rig_at(
    server: &MockServer,
    account: Arc<dyn Account>,
    local: Arc<dyn Local>,
    pipelines: Arc<dyn super::install::Pipelines>,
    cloud: Arc<dyn super::saves::Cloud>,
    config: &str,
) -> Rig {
    let settings = gogo::config::Config::default();
    rig_configured(
        server, account, local, pipelines, cloud, config, settings, true,
    )
}

/// [`rig_at`] made with `settings` as its configuration.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rig_configured(
    server: &MockServer,
    account: Arc<dyn Account>,
    local: Arc<dyn Local>,
    pipelines: Arc<dyn super::install::Pipelines>,
    cloud: Arc<dyn super::saves::Cloud>,
    config: &str,
    settings: gogo::config::Config,
    sends_sessions: bool,
) -> Rig {
    let dir = scratch();
    let engine = Arc::new(Engine::new(Parts {
        account,
        local,
        http: reqwest::Client::new(),
        endpoints: Endpoints::at(&server.uri()),
        language: "en".to_string(),
        download_dir: PathBuf::from(dir.path()),
        browser: Arc::new(NoBrowser),
        launcher: Arc::new(NoLauncher),
        config: settings,
        settings: gogo_contract::Value::List(Vec::new()),
        config_path: dir.path().join(config),
        pipelines,
        cloud,
        playtime: Some(gogo::state::playtime::PlaytimeStore::at(
            dir.path().join("playtime.json"),
        )),
        sessions: Some(gogo::state::sessions::Sessions::at(
            dir.path().join("sessions.json"),
            dir.path().join("logs"),
            dir.path().join("games"),
        )),
        sends_sessions,
        free_space: Arc::new(gogo::engine::Fs4FreeSpace),
    }));
    let backend = CoreBackend::new(Arc::clone(&engine), tokio::runtime::Handle::current(), None);
    Rig {
        model: Model::new(backend, || {}),
        engine,
        dir,
    }
}

/// Watches `key` and pumps until it has a value.
pub(crate) async fn value(model: &mut Model<CoreBackend>, name: &str, args: &[&str]) -> Value {
    let key = SourceKey::new(name, args).expect("a source");
    model.watch(&key);
    let started = Instant::now();
    loop {
        model.pump();
        if let Some(value) = model.value(&key) {
            return value.clone();
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{name} never arrived"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub(crate) fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    match value {
        Value::Map(m) => m
            .get(name)
            .unwrap_or_else(|| panic!("no {name} in {value:?}")),
        other => panic!("not a record: {other:?}"),
    }
}

fn items(value: &Value) -> &[Value] {
    match value {
        Value::List(l) => l,
        other => panic!("not a list: {other:?}"),
    }
}

/// Every field the contract names, and no other.
pub(crate) fn assert_shape(name: &str, value: &Value) {
    let ty = shapes::source_shape(name).expect("a shape");
    let (shape, records) = match (&ty, value) {
        (gogo_contract::FieldType::List(item), Value::List(l)) => (*item, l.iter().collect()),
        (_, v) => (&ty, vec![v]),
    };
    let gogo_contract::FieldType::Record(shape) = shape else {
        return;
    };
    let mut want: Vec<&str> = shape.all_fields().iter().map(|f| f.name).collect();
    want.sort_unstable();
    for record in records {
        let Value::Map(m) = record else {
            panic!("{name}: not a record: {record:?}");
        };
        let have: Vec<&str> = m.keys().map(String::as_str).collect();
        assert_eq!(have, want, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_library_and_a_game_come_from_the_engine() {
    let server = gog().await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    let model = &mut rig.model;

    let account = value(model, "account", &[]).await;
    assert_eq!(field(&account, "username"), &Value::str("made_up_player"));

    let library = value(model, "library", &[]).await;
    let first = &items(&library)[0];
    assert_eq!(field(first, "status"), &Value::str("ready"));
    assert_eq!(field(first, "runs_via"), &Value::str("ge-proton/1"));
    assert_eq!(
        field(&items(&library)[1], "status"),
        &Value::str("not_installed")
    );

    let stats = value(model, "library.stats", &[]).await;
    assert_eq!(field(&stats, "count"), &Value::Num(2.0));
    assert_eq!(field(&stats, "installed"), &Value::Num(1.0));

    let game = value(model, "game", &["10"]).await;
    assert_eq!(field(&game, "description"), &Value::str("Made & up.\nx"));
    assert_eq!(field(&game, "year"), &Value::Num(2001.0));
    assert_eq!(field(&game, "lane"), &Value::str("linux_app"));
    // Art is a handle, not the address the page gave.
    assert!(!format!("{game:?}").contains("http"), "{game:?}");

    let files = value(model, "game.files", &["10"]).await;
    assert_eq!(field(&items(&files)[0], "downloaded"), &Value::Bool(false));
    assert!(!format!("{files:?}").contains("downlink"), "{files:?}");

    let dlc = value(model, "game.dlc", &["10"]).await;
    assert_eq!(field(&items(&dlc)[0], "owned"), &Value::Bool(true));

    // No live session in a test: nothing, and no error.
    let builds = value(model, "game.builds", &["10"]).await;
    assert!(items(&builds).is_empty());
    let linux = value(model, "game.builds", &["10", "linux"]).await;
    assert!(items(&linux).is_empty());
    assert!(
        model.modal().is_none(),
        "{:?}",
        model.modal().map(|m| m.ticket())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_source_gets_a_well_shaped_value() {
    let server = gog().await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    for spec in sources::SOURCES {
        let args: Vec<&str> = spec
            .params
            .iter()
            .filter(|p| !p.optional)
            .map(|_| "10")
            .collect();
        // The model answers its own, and widgets' sources have no key.
        if matches!(
            spec.name,
            "queue" | "queue.summary" | "job" | "route" | "ui" | "plan.preview"
        ) {
            continue;
        }
        if SourceKey::new(spec.name, &args).is_none() {
            continue;
        }
        let got = value(&mut rig.model, spec.name, &args).await;
        assert_shape(spec.name, &got);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_out_there_is_nothing_and_nothing_is_asked() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let account = value(&mut rig.model, "account", &[]).await;
    assert_eq!(field(&account, "signed_in"), &Value::Bool(false));
    assert!(items(&value(&mut rig.model, "library", &[]).await).is_empty());
    assert!(
        server
            .received_requests()
            .await
            .expect("recorded")
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_is_empty_and_raises_one_error_without_the_token() {
    let server = MockServer::start().await;
    Mock::given(path("/account/getFilteredProducts"))
        .respond_with(ResponseTemplate::new(500).set_body_string(ACCESS))
        .mount(&server)
        .await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    assert!(items(&value(&mut rig.model, "library", &[]).await).is_empty());
    rig.model.pump();
    match rig.model.modal() {
        Some(Modal::Error { error, .. }) => {
            assert_eq!(error.class, "Network");
            assert!(!format!("{error:?}").contains(ACCESS), "{error:?}");
        }
        other => panic!("{:?}", other.map(|m| m.ticket())),
    }
    // The other sources of the same read raise nothing more.
    rig.model.dismiss();
    value(&mut rig.model, "library.stats", &[]).await;
    value(&mut rig.model, "account", &[]).await;
    rig.model.pump();
    assert!(rig.model.modal().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_is_in_the_stats_with_a_retry_until_a_refresh_reads_it() {
    let server = gog().await;
    Mock::given(path("/account/getFilteredProducts"))
        .respond_with(ResponseTemplate::new(500).set_body_string(ACCESS))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    let stats = value(&mut rig.model, "library.stats", &[]).await;
    assert_eq!(
        field(&stats, "error"),
        &Value::str("The library could not be read")
    );
    rig.model.pump();
    match rig.model.modal() {
        Some(Modal::Error { error, .. }) => {
            assert_eq!(error.retry.as_deref(), Some(&Retry::new("library.refresh")));
        }
        other => panic!("{:?}", other.map(|m| m.ticket())),
    }
    rig.model.dismiss();

    let refresh = actions::action("library.refresh").expect("an action");
    rig.model.invoke(&Invocation::new(refresh), InputEvent(1));
    let key = SourceKey::new("library.stats", &[]).expect("a source");
    let started = Instant::now();
    loop {
        rig.model.pump();
        if let Some(stats) = rig.model.value(&key)
            && field(stats, "error") == &Value::Null
        {
            assert_eq!(field(stats, "count"), &Value::Num(2.0));
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the error never went"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(rig.model.modal().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn refresh_reads_again() {
    let server = gog().await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    value(&mut rig.model, "library", &[]).await;
    let asked = || async {
        let all = server.received_requests().await.expect("recorded");
        all.iter()
            .filter(|r| r.url.path() == "/account/getFilteredProducts")
            .count()
    };
    assert_eq!(asked().await, 1);
    let refresh = actions::action("library.refresh").expect("an action");
    rig.model.invoke(&Invocation::new(refresh), InputEvent(1));
    let started = Instant::now();
    while asked().await < 2 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "never asked again"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_that_arrives_after_failures_are_forgotten_still_gets_a_frame() {
    let server = gog().await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let origin = server.uri();
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    let art = ArtStore::new(
        Arc::clone(&rig.engine),
        tokio::runtime::Handle::current(),
        Arc::new(move |url: &reqwest::Url| url.as_str().starts_with(&origin)),
        Some(rig.dir.path().join("covers")),
        move || {
            count.fetch_add(1, Ordering::SeqCst);
        },
    )
    .expect("a store");
    let woken = || wakes.load(Ordering::SeqCst);

    // The background redirects elsewhere, so it fails. Until it has, there is nothing
    // to forget.
    let background = ImageKey::Handle("art:10:background".into());
    assert!(art.get(&background).is_none());
    let started = Instant::now();
    while woken() == 0 {
        assert!(started.elapsed() < Duration::from_secs(20), "no wake");
        tokio::time::sleep(Duration::from_millis(5)).await;
        art.forget_failures();
    }
    assert_eq!(woken(), 1, "forgetting wakes the window");
    art.forget_failures();
    assert_eq!(woken(), 1, "nothing left to forget");

    // A frame that input asked for requests pictures before the wake is taken. What
    // arrives then rides on that wake.
    let cover = ImageKey::Handle("art:10:cover".into());
    assert!(art.get(&cover).is_none(), "not yet");
    let started = Instant::now();
    while art.get(&cover).is_none() {
        assert!(started.elapsed() < Duration::from_secs(20), "no cover");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(woken(), 1, "one wake is pending");
    assert!(art.take_arrived(), "and its frame draws the picture");

    // Taken, the next arrival wakes again.
    let other = ImageKey::Handle("art:10:background".into());
    assert!(art.get(&other).is_none());
    let started = Instant::now();
    while woken() == 1 {
        assert!(started.elapsed() < Duration::from_secs(20), "no wake");
        tokio::time::sleep(Duration::from_millis(5)).await;
        art.forget_failures();
    }
    assert!(art.take_arrived());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cover_is_fetched_once_kept_and_never_follows_a_redirect_away() {
    let server = gog().await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let origin = server.uri();
    let cache = rig.dir.path().join("covers");
    let arrived = Arc::new(AtomicBool::new(false));
    let store = |cache: PathBuf, arrived: Arc<AtomicBool>| {
        let origin = origin.clone();
        ArtStore::new(
            Arc::clone(&rig.engine),
            tokio::runtime::Handle::current(),
            Arc::new(move |url: &reqwest::Url| url.as_str().starts_with(&origin)),
            Some(cache),
            move || arrived.store(true, Ordering::SeqCst),
        )
        .expect("a store")
    };
    let art = store(cache.clone(), Arc::clone(&arrived));
    let cover = ImageKey::Handle("art:10:cover".into());
    assert!(art.get(&cover).is_none(), "not yet");
    let started = Instant::now();
    while !arrived.load(Ordering::SeqCst) {
        assert!(started.elapsed() < Duration::from_secs(20), "no cover");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(art.take_arrived());
    let image = art.get(&cover).expect("arrived");
    assert_eq!((image.width, image.height), (40, 60));
    let kept = |kind: &str| {
        let prefix = format!("10-{kind}-");
        std::fs::read_dir(&cache)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .count()
    };
    assert_eq!(kept("cover"), 1);

    // The background redirects elsewhere: refused, and nothing kept.
    let background = ImageKey::Handle("art:10:background".into());
    assert!(art.get(&background).is_none());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(art.get(&background).is_none());
    assert_eq!(kept("background"), 0);

    // A second run reads the cover from the cache.
    let again = store(cache, Arc::default());
    assert!(again.get(&cover).is_none());
    let started = Instant::now();
    while again.get(&cover).is_none() {
        assert!(started.elapsed() < Duration::from_secs(20), "not read back");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let boxes = server.received_requests().await.expect("recorded");
    assert_eq!(
        boxes.iter().filter(|r| r.url.path() == "/box.jpg").count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cover_a_purge_overtook_is_shown_but_not_kept() {
    let home = scratch();
    let home = gogo::state::set_test_home(home.path().to_path_buf());
    assert!(Purged::ALL.iter().all(|p| p.path().starts_with(&home)));
    let server = gog().await;
    let jpeg = super::art::tests::encoded(40, 60, ImageFormat::Jpeg);
    Mock::given(path("/box.jpg"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(jpeg)
                .set_delay(Duration::from_millis(500)),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    let rig = rig(
        &server,
        Arc::new(super::account::StoredAccount::new(Arc::new(Empty), None)),
    );
    let cache = rig.dir.path().join("covers");
    let origin = server.uri();
    let arrived = Arc::new(AtomicBool::new(false));
    let woken = Arc::clone(&arrived);
    let art = ArtStore::new(
        Arc::clone(&rig.engine),
        tokio::runtime::Handle::current(),
        Arc::new(move |url: &reqwest::Url| url.as_str().starts_with(&origin)),
        Some(cache.clone()),
        move || woken.store(true, Ordering::SeqCst),
    )
    .expect("a store");
    let cover = ImageKey::Handle("art:10:cover".into());
    assert!(art.get(&cover).is_none(), "not yet");
    let started = Instant::now();
    let asked = || async {
        let requests = server.received_requests().await.expect("recorded");
        requests.iter().any(|r| r.url.path() == "/box.jpg")
    };
    while !asked().await {
        assert!(started.elapsed() < Duration::from_secs(20), "never asked");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert!(
        rig.engine
            .sign_out(true)
            .await
            .expect("signed out")
            .is_empty()
    );

    while !arrived.load(Ordering::SeqCst) {
        assert!(started.elapsed() < Duration::from_secs(20), "no cover");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(art.get(&cover).is_some(), "it is still drawn");
    assert!(!cache.exists(), "and nothing of it written");
}

#[tokio::test(flavor = "multi_thread")]
async fn whole_pages_are_kept_for_the_last_games_opened_only() {
    let server = gog().await;
    Mock::given(path_regex("^/v2/games/1[0-9]{3}$"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(page(&server.uri()), "application/json"),
        )
        .mount(&server)
        .await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let origin = server.uri();
    let art = ArtStore::new(
        Arc::clone(&rig.engine),
        tokio::runtime::Handle::current(),
        Arc::new(move |url: &reqwest::Url| url.as_str().starts_with(&origin)),
        None,
        || {},
    )
    .expect("a store");
    let games: Vec<u64> = (1000..1000 + PAGES_KEPT as u64 + 8).collect();
    let started = Instant::now();
    loop {
        // Every one is asked for, each round: only so many wait at once.
        let waiting = games
            .iter()
            .filter(|id| {
                let cover = ImageKey::Handle(format!("art:{id}:cover").into());
                art.get(&cover).is_none()
            })
            .count();
        if waiting == 0 {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "no covers");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(rig.engine.pages_kept(), (Vec::new(), games.len()));

    for &id in &games {
        assert!(rig.engine.overview(id).await.is_some());
    }
    assert_eq!(rig.engine.pages_kept().0, games[8..]);

    // A use keeps a page; the one used longest ago goes, and is read again.
    rig.engine.overview(games[8]).await;
    rig.engine.overview(games[0]).await;
    let (kept, _) = rig.engine.pages_kept();
    assert_eq!(kept.len(), PAGES_KEPT);
    assert!(kept.contains(&games[8]) && !kept.contains(&games[9]));
    let requests = server.received_requests().await.expect("recorded");
    let read = |id: u64| {
        let page = format!("/v2/games/{id}");
        requests.iter().filter(|r| r.url.path() == page).count()
    };
    // Once for its cover, then once each time it was opened anew.
    assert_eq!((read(games[0]), read(games[8])), (3, 2));
}

/// A token store with nothing in it.
pub(super) struct Empty;

impl gogo::auth::store::TokenStore for Empty {
    fn load(&self) -> Result<Option<String>, AuthError> {
        Ok(None)
    }

    fn save(&self, _: &str) -> Result<(), AuthError> {
        unreachable!("nothing to keep")
    }

    fn clear(&self) -> Result<(), AuthError> {
        Ok(())
    }
}

/// Every route of the contract, and every view of those with several, binds and lays out
/// on the built-in skin over the real adapter: no source it reads is missing a value or a
/// field, whether the engine has one yet or not.
#[tokio::test(flavor = "multi_thread")]
async fn every_route_of_the_default_skin_draws_over_the_engine() {
    let server = gog().await;
    let signed_out = MockServer::start().await;
    let mut failures = Vec::new();
    for (who, server, account) in [
        ("signed in", &server, true),
        ("signed out", &signed_out, false),
    ] {
        let rig = rig(server, Arc::new(SignedIn(account)));
        let backend = CoreBackend::new(
            Arc::clone(&rig.engine),
            tokio::runtime::Handle::current(),
            None,
        );
        let mut data = Data::core(backend, None, || {});
        let mut page = Page::new().expect("the built-in skin");
        let mut event = 1;
        for route in gogo_contract::routes::ROUTES {
            let name = route.name;
            if name == "shell" {
                continue;
            }
            let go = actions::action("nav.go").expect("an action");
            let mut invocation = Invocation::new(go).arg("route", Value::str(name));
            if name == "game" {
                invocation = invocation.route_arg("id", Value::str("10"));
            }
            event += 1;
            data.invoke(&invocation, InputEvent(event));
            assert_eq!(data.location().route, name);
            let views: &[(&str, &str)] = match name {
                "game" => &[
                    ("tab", "overview"),
                    ("tab", "builds"),
                    ("tab", "dlc"),
                    ("tab", "saves"),
                    ("tab", "snapshots"),
                    ("tab", "setup"),
                    ("tab", "files"),
                ],
                "library" => &[("view", "grid"), ("view", "list")],
                _ => &[("view", "grid")],
            };
            for (var, word) in views {
                page.set_ui(var, Value::str(*word)).expect("a ui value");
                let started = Instant::now();
                loop {
                    data.pump();
                    match page.screen(&mut data, "shell", (1280.0, 800.0), None) {
                        Ok(_) => break,
                        Err(DrawError::Loading) => {
                            assert!(
                                started.elapsed() < Duration::from_secs(20),
                                "{who} {name} {word}: still loading"
                            );
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        Err(e) => {
                            failures.push(format!("{who} {name} {word}: {e}"));
                            break;
                        }
                    }
                }
                data.pump();
                if data.modal_ticket().is_some() {
                    failures.push(format!("{who} {name} {word}: an error screen"));
                    break;
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Two games with no sign-in to name them: one with a newer build cached and a runtime
/// of the user's own, one with no title recorded.
struct Two;

impl Local for Two {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Ok(HashMap::from([
            (
                10,
                Built {
                    title: Some("Zed".to_string()),
                    linux: true,
                    bytes: 4096,
                    custom_runtime: true,
                    renderer: Some("dxvk".to_string()),
                    dlc_count: 2,
                    last_played: Some(60.0),
                    update: Some(("1.0".to_string(), "1.1".to_string())),
                    ..Built::default()
                },
            ),
            (
                11,
                Built {
                    unchecked: Some("2.0".to_string()),
                    ..Built::default()
                },
            ),
            (13, Built::default()),
        ]))
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }

    fn shelf(&self, renderers: bool) -> Vec<Shelved> {
        let id = if renderers { "a-renderer" } else { "a-runtime" };
        vec![Shelved {
            id: id.to_string(),
            cached: vec!["1.0".to_string()],
            pinned: (!renderers).then(|| "1.1".to_string()),
            used_by: vec![10, 12],
        }]
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_library_title_reaches_a_skin_made_plain() {
    let server = gog().await;
    let dirty = LIBRARY.replace(
        "Made Up",
        "\\u202eMa\\u200bde U\\u200ep\\u0301\\u0301\\u0301\\u0301\\u0301\\u0301",
    );
    Mock::given(path("/account/getFilteredProducts"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(dirty, "application/json"))
        .with_priority(1)
        .mount(&server)
        .await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    let library = value(&mut rig.model, "library", &[]).await;
    let titles: Vec<_> = items(&library).iter().map(|g| field(g, "title")).collect();
    let made = format!("Made Up{}", "\u{301}".repeat(4));
    assert!(titles.contains(&&Value::str(made)), "{titles:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn runtimes_and_renderers_say_what_is_here_and_ask_nobody() {
    let server = MockServer::start().await;
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::new(Two));
    for (source, id) in [("runtimes", "a-runtime"), ("renderers", "a-renderer")] {
        let value = value(&mut rig.model, source, &[]).await;
        assert_shape(source, &value);
        let [entry] = items(&value) else {
            panic!("{value:?}");
        };
        assert_eq!(field(entry, "id"), &Value::str(id));
        // Only the runtime has a pin: what is here is not it.
        let (latest, cached) = match source {
            "runtimes" => ("1.1", Value::Bool(false)),
            _ => ("not checked", Value::Null),
        };
        assert_eq!(field(entry, "latest"), &Value::str(latest));
        assert_eq!(field(entry, "latest_cached"), &cached);
        assert_eq!(items(field(entry, "cached")), [Value::str("1.0")]);
        let users = items(field(entry, "used_by"));
        let titles: Vec<_> = users.iter().map(|g| field(g, "title")).collect();
        // A game that is not installed any more is called by its id.
        assert_eq!(titles, [&Value::str("Zed"), &Value::str("12")]);
    }
    let asked = server.received_requests().await.expect("recorded");
    assert!(asked.is_empty(), "{asked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn installed_games_and_updates_need_no_sign_in_and_no_network() {
    let server = MockServer::start().await;
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::new(Two));

    let apps = value(&mut rig.model, "apps", &[]).await;
    assert_shape("apps", &apps);
    let [first, _, second] = items(&apps) else {
        panic!("{apps:?}");
    };
    // By title; a game with none is called by its id.
    assert_eq!(field(field(first, "game"), "title"), &Value::str("11"));
    assert_eq!(field(first, "entry_kind"), &Value::str("app_bundle"));
    assert_eq!(field(first, "runtime"), &Value::str(""));
    assert_eq!(field(first, "last_launch"), &Value::Null);
    assert_eq!(field(second, "entry_kind"), &Value::str("menu"));
    assert_eq!(field(second, "runtime"), &Value::str("custom path"));
    assert_eq!(field(second, "renderer"), &Value::str("dxvk"));
    assert_eq!(field(second, "dlc"), &Value::Num(2.0));
    assert_eq!(field(second, "size"), &Value::Num(4096.0));
    assert_eq!(field(second, "last_launch"), &Value::Num(60.0));

    let updates = value(&mut rig.model, "updates", &[]).await;
    assert_shape("updates", &updates);
    // Game 13 was checked and is current: it is not listed.
    let [update, unchecked] = items(&updates) else {
        panic!("{updates:?}");
    };
    assert_eq!(field(unchecked, "from"), &Value::str("2.0"));
    assert_eq!(field(unchecked, "to"), &Value::str(""));
    assert_eq!(field(unchecked, "state"), &Value::str("not_checked"));
    assert_eq!(field(update, "state"), &Value::str("available"));
    assert_eq!(field(update, "size"), &Value::Null);
    assert_eq!(field(update, "from"), &Value::str("1.0"));
    assert_eq!(field(update, "to"), &Value::str("1.1"));
    assert_eq!(
        field(field(update, "game"), "status"),
        &Value::str("update_available")
    );
    let asked = server.received_requests().await.expect("recorded");
    assert!(asked.is_empty(), "{asked:?}");
}

struct Broken;

impl Local for Broken {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Err(Unreadable)
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_install_records_are_an_error_and_an_empty_list() {
    let server = MockServer::start().await;
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::new(Broken));
    assert!(items(&value(&mut rig.model, "apps", &[]).await).is_empty());
    rig.model.pump();
    match rig.model.modal() {
        Some(Modal::Error { error, .. }) => {
            assert_eq!(error.title, "The installed games could not be read");
        }
        other => panic!("{:?}", other.map(|m| m.ticket())),
    }
}

/// Holds one more game each time it is read, after failing `failures` times.
#[derive(Default)]
struct Growing {
    failures: usize,
    reads: AtomicUsize,
}

impl Local for Growing {
    fn installed(&self) -> Result<Installed, Unreadable> {
        let read = self.reads.fetch_add(1, Ordering::SeqCst);
        if read < self.failures {
            return Err(Unreadable);
        }
        Ok((0..=read as u64).map(|id| (id, Built::default())).collect())
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_of_the_installed_games_is_not_kept() {
    let server = MockServer::start().await;
    let local = Arc::new(Growing {
        failures: 1,
        ..Growing::default()
    });
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), local);
    assert!(items(&value(&mut rig.model, "updates", &[]).await).is_empty());
    // The next source to ask has the machine read again.
    assert_eq!(items(&value(&mut rig.model, "apps", &[]).await).len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_route_reads_the_installed_games_again() {
    let server = MockServer::start().await;
    let mut rig = rig_on(
        &server,
        Arc::new(SignedIn(false)),
        Arc::new(Growing::default()),
    );
    assert_eq!(items(&value(&mut rig.model, "apps", &[]).await).len(), 1);
    let go = |route: &str| {
        Invocation::new(actions::action("nav.go").expect("an action"))
            .arg("route", Value::str(route))
    };
    let key = SourceKey::new("apps", &[]).expect("a source");
    let grown_to = |model: &mut Model<CoreBackend>, count: usize| {
        let started = Instant::now();
        loop {
            model.pump();
            if matches!(model.value(&key), Some(Value::List(games)) if games.len() == count) {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "not read again"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    rig.model.invoke(&go("apps"), InputEvent(1));
    grown_to(&mut rig.model, 2);
    // A route that lists no installed game reads nothing; going back to one does.
    rig.model.invoke(&go("settings"), InputEvent(2));
    let back = Invocation::new(actions::action("nav.back").expect("an action"));
    rig.model.invoke(&back, InputEvent(3));
    grown_to(&mut rig.model, 3);
}

/// Install records that read, and download records that fail `failures` times.
#[derive(Default)]
struct NoDownloads {
    failures: usize,
    reads: AtomicUsize,
}

impl Local for NoDownloads {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Ok(Installed::new())
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        if self.reads.fetch_add(1, Ordering::SeqCst) < self.failures {
            return Err(UnreadRecords);
        }
        Ok(Machine::default())
    }
}

async fn unread_records_title(rig: &mut Rig) -> String {
    let started = Instant::now();
    loop {
        rig.model.pump();
        if let Some(Modal::Error { error, .. }) = rig.model.modal() {
            assert_eq!(error.retry.as_deref(), Some(&Retry::new("library.refresh")));
            return error.title.to_string();
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "no error screen"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unread_download_records_are_an_error_on_the_files_tab_not_nothing_downloaded() {
    let server = gog().await;
    // The library's own read and the tab's first: the first two reads fail.
    let local = Arc::new(NoDownloads {
        failures: 2,
        ..NoDownloads::default()
    });
    let mut rig = rig_on(&server, Arc::new(SignedIn(true)), local);
    // The library lists its games all the same, said once.
    let stats = value(&mut rig.model, "library.stats", &[]).await;
    assert_eq!(field(&stats, "count"), &Value::Num(2.0));
    assert_eq!(field(&stats, "error"), &Value::Null);
    assert_eq!(
        unread_records_title(&mut rig).await,
        "The download records could not be read"
    );
    rig.model.dismiss();
    let files = value(&mut rig.model, "game.files", &["10"]).await;
    assert!(items(&files).is_empty(), "{files:?}");
    assert_eq!(
        unread_records_title(&mut rig).await,
        "The download records could not be read"
    );
    rig.model.dismiss();
    // Try again reads them again: the tab shows the files.
    let refresh = actions::action("library.refresh").expect("an action");
    rig.model.invoke(&Invocation::new(refresh), InputEvent(1));
    let key = SourceKey::new("game.files", &["10"]).expect("a source");
    let started = Instant::now();
    loop {
        rig.model.pump();
        if rig.model.value(&key).is_some_and(|v| !items(v).is_empty()) {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no files came");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Shelves that can be read on a machine whose install records cannot.
struct ShelvesOnly;

impl Local for ShelvesOnly {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Err(Unreadable)
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }

    fn shelf(&self, renderers: bool) -> Vec<Shelved> {
        Two.shelf(renderers)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shelves_show_when_the_installed_games_cannot_be_read() {
    let server = MockServer::start().await;
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::new(ShelvesOnly));
    let runtimes = value(&mut rig.model, "runtimes", &[]).await;
    let users = items(field(&items(&runtimes)[0], "used_by"));
    assert_eq!(field(&users[0], "title"), &Value::str("10"));
    // And the failure is said, with a Try again.
    assert_eq!(
        unread_installed_retry(&mut rig).await,
        "The installed games could not be read"
    );
}

/// Pumps until the error screen is up, and gives its title once its retry is checked.
async fn unread_installed_retry(rig: &mut Rig) -> String {
    let started = Instant::now();
    loop {
        rig.model.pump();
        if let Some(Modal::Error { error, .. }) = rig.model.modal() {
            assert_eq!(error.retry.as_deref(), Some(&Retry::new("library.refresh")));
            return error.title.to_string();
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "no error screen came"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unread_install_records_are_in_the_stats_until_a_refresh_reads_them() {
    let server = gog().await;
    let local = Arc::new(Growing {
        failures: 1,
        ..Growing::default()
    });
    let mut rig = rig_on(&server, Arc::new(SignedIn(true)), local);
    let stats = value(&mut rig.model, "library.stats", &[]).await;
    assert_eq!(
        field(&stats, "error"),
        &Value::str("The installed games could not be read")
    );
    assert_eq!(
        unread_installed_retry(&mut rig).await,
        "The installed games could not be read"
    );
    rig.model.dismiss();

    let refresh = actions::action("library.refresh").expect("an action");
    rig.model.invoke(&Invocation::new(refresh), InputEvent(1));
    let key = SourceKey::new("library.stats", &[]).expect("a source");
    let started = Instant::now();
    loop {
        rig.model.pump();
        if let Some(stats) = rig.model.value(&key)
            && field(stats, "error") == &Value::Null
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the error never went"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(rig.model.modal().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unread_library_is_what_the_stats_say_when_the_install_records_fail_too() {
    let server = gog().await;
    Mock::given(path("/account/getFilteredProducts"))
        .respond_with(ResponseTemplate::new(500))
        .with_priority(1)
        .mount(&server)
        .await;
    let mut rig = rig_on(&server, Arc::new(SignedIn(true)), Arc::new(Broken));
    let stats = value(&mut rig.model, "library.stats", &[]).await;
    assert_eq!(
        field(&stats, "error"),
        &Value::str("The library could not be read")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_page_that_reads_the_install_records_says_no_older_failure() {
    let server = gog().await;
    // The snapshot's read fails; the page's own read, right after, works.
    let local = Arc::new(Growing {
        failures: 1,
        ..Growing::default()
    });
    let mut rig = rig_on(&server, Arc::new(SignedIn(true)), Arc::clone(&local) as _);
    value(&mut rig.model, "game", &["10"]).await;
    // Both reads are done: the snapshot's, which failed, and the page's own.
    let started = Instant::now();
    while local.reads.load(Ordering::SeqCst) < 2 {
        rig.model.pump();
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "no second read"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // What the read reports comes just after its value. A fixed bounded pump: a late
    // report has no done flag to wait for.
    for _ in 0..40 {
        rig.model.pump();
        assert!(rig.model.modal().is_none());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Reads the install records `ok` times, then fails: the library has read them, and a
/// page that reads them afresh can't.
struct FailsAfter {
    ok: usize,
    reads: AtomicUsize,
}

impl Local for FailsAfter {
    fn installed(&self) -> Result<Installed, Unreadable> {
        if self.reads.fetch_add(1, Ordering::SeqCst) < self.ok {
            return Ok(Installed::from([(10, Built::default())]));
        }
        Err(Unreadable)
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }
}

/// #977: the DLC tab, and the page of a game the library doesn't hold, don't show
/// "not installed" for what they could not read.
#[tokio::test(flavor = "multi_thread")]
async fn tabs_and_an_unlisted_game_say_when_the_install_records_cannot_be_read() {
    for (name, args) in [("game.dlc", ["10"]), ("game", ["99"])] {
        let server = gog().await;
        let local = Arc::new(FailsAfter {
            ok: 1,
            reads: AtomicUsize::new(0),
        });
        let mut rig = rig_on(&server, Arc::new(SignedIn(true)), local);
        // The library's read, which works.
        value(&mut rig.model, "library", &[]).await;
        rig.model.pump();
        assert!(rig.model.modal().is_none(), "{name}");
        let read = value(&mut rig.model, name, &args).await;
        if name == "game.dlc" {
            assert!(items(&read).is_empty(), "{name}: {read:?}");
        }
        assert_eq!(
            unread_installed_retry(&mut rig).await,
            "The installed games could not be read",
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_page_says_when_the_install_records_cannot_be_read() {
    let server = gog().await;
    let mut rig = rig_on(&server, Arc::new(SignedIn(true)), Arc::new(Broken));
    value(&mut rig.model, "game", &["10"]).await;
    assert_eq!(
        unread_installed_retry(&mut rig).await,
        "The installed games could not be read"
    );
    // Said once, not once for the snapshot and again for the page.
    rig.model.dismiss();
    rig.model.pump();
    assert!(rig.model.modal().is_none());
}

/// Counts the doctor runs it is asked for.
#[derive(Default)]
struct Checked(
    std::sync::Mutex<Vec<(u64, bool, bool)>>,
    AtomicBool,
    AtomicUsize,
);

/// Of [`Two`]: the Linux game, and on a Mac the Mac games too.
const CHECKED: &[(u64, bool, bool)] = if cfg!(target_os = "macos") {
    &[(10, true, false), (11, false, false), (13, false, false)]
} else {
    &[(10, true, false)]
};

impl Local for Checked {
    fn installed(&self) -> Result<Installed, Unreadable> {
        self.2.fetch_add(1, Ordering::SeqCst);
        Two.installed()
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        if self.1.load(Ordering::SeqCst) {
            return Err(UnreadRecords);
        }
        Ok(Machine::default())
    }

    fn doctor(&self, id: u64, linux: bool, signed_in: bool) -> Option<Checks> {
        self.0.lock().expect("runs").push((id, linux, signed_in));
        Some(Checks {
            warn: 1,
            rows: vec![Check {
                name: "links",
                result: "warn",
                message: "a made-up warning".to_string(),
                hint: String::new(),
            }],
            ..Checks::default()
        })
    }
}

/// [`Two`], where every game asked about has snapshots and saves.
struct Kept;

impl Local for Kept {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Two.installed()
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }

    fn snapshots(&self, _: u64) -> Result<Option<Snapshots>, Unread> {
        Ok(Some(Snapshots {
            auto: true,
            items: Vec::new(),
        }))
    }

    fn saves(&self, _: u64, linux: bool) -> Result<Option<Saves>, Unread> {
        Ok(Some(Saves {
            disabled: false,
            last_sync: Some(if linux { 1.0 } else { 2.0 }),
        }))
    }
}

/// 10 is a Linux build and 11 a Mac app: its saves are read on a Mac, nothing else is.
#[tokio::test(flavor = "multi_thread")]
async fn a_mac_app_has_saves_on_a_mac_and_no_snapshots() {
    let server = MockServer::start().await;
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::new(Kept));
    let mac = cfg!(target_os = "macos").then_some(2.0);
    for (id, auto, synced) in [("10", true, Some(1.0)), ("11", false, mac)] {
        let snapshots = value(&mut rig.model, "game.snapshots", &[id]).await;
        assert_eq!(field(&snapshots, "auto"), &Value::Bool(auto), "{id}");
        let saves = value(&mut rig.model, "game.saves", &[id]).await;
        let synced = synced.map_or(Value::Null, Value::Num);
        assert_eq!(field(&saves, "last_sync"), &synced, "{id}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_doctor_runs_only_when_asked() {
    let server = MockServer::start().await;
    let local = Arc::new(Checked::default());
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::clone(&local) as _);
    assert!(items(&value(&mut rig.model, "doctor.all", &[]).await).is_empty());
    assert!(local.0.lock().expect("runs").is_empty());

    let run = Invocation::new(actions::action("doctor.run").expect("an action"))
        .arg("id", Value::str("10"));
    rig.model.invoke(&run, InputEvent(1));

    let key = SourceKey::new("doctor.all", &[]).expect("a source");
    let started = Instant::now();
    let rows = loop {
        rig.model.pump();
        match rig.model.value(&key) {
            Some(Value::List(rows)) if !rows.is_empty() => break rows.clone(),
            _ => {}
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no result");
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert_shape("doctor.all", &Value::List(rows.clone()));
    let [row] = rows.as_slice() else {
        panic!("{rows:?}");
    };
    assert_eq!(field(field(row, "game"), "id"), &Value::str("10"));
    assert_eq!(field(field(row, "summary"), "warn"), &Value::Num(1.0));
    assert_eq!(*local.0.lock().expect("runs"), [(10, true, false)]);

    // The game's own report is the same run's, and reading it runs nothing more.
    let doctor = value(&mut rig.model, "game.doctor", &["10"]).await;
    assert_shape("game.doctor", &doctor);
    assert_ne!(field(&doctor, "checked_at"), &Value::Null);
    let [check] = items(field(&doctor, "checks")) else {
        panic!("{doctor:?}");
    };
    assert_eq!(field(check, "result"), &Value::str("warn"));
    assert_eq!(local.0.lock().expect("runs").len(), 1);
    let other = value(&mut rig.model, "game.doctor", &["11"]).await;
    assert_eq!(other, super::values::nothing("game.doctor"));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_doctor_checks_linux_games_and_on_a_mac_mac_games() {
    let server = MockServer::start().await;
    let local = Arc::new(Checked::default());
    let rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::clone(&local) as _);
    assert!(rig.engine.start_checking());
    rig.engine.run_doctor(None, || {}).await.expect("a run");
    assert_eq!(*local.0.lock().expect("runs"), CHECKED);
    let all = rig.engine.doctor_all().await.expect("the results");
    assert_eq!(items(&all).len(), CHECKED.len());
    let mac = rig.engine.game_doctor(11).await;
    let nothing = super::values::nothing("game.doctor");
    assert_eq!(mac == nothing, CHECKED.len() == 1, "{mac:?}");
}

/// What reads only the installed games doesn't fail for the download records.
#[tokio::test(flavor = "multi_thread")]
async fn the_doctor_and_the_update_check_do_not_need_the_download_records() {
    let server = MockServer::start().await;
    let local = Arc::new(Checked::default());
    local.1.store(true, Ordering::SeqCst);
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::clone(&local) as _);
    // The lists that show download sizes do say it.
    let title = rig.engine.here().await.err().map(|e| e.title);
    assert_eq!(
        title.as_deref(),
        Some("The download records could not be read")
    );
    assert!(rig.engine.here_installed().await.is_ok());

    let run = Invocation::new(actions::action("doctor.run").expect("an action"));
    rig.model.invoke(&run, InputEvent(1));
    let started = Instant::now();
    loop {
        rig.model.pump();
        if local.0.lock().expect("runs").len() == CHECKED.len() {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "no doctor run");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(*local.0.lock().expect("runs"), CHECKED);
    // Signed out, the update check stops before it reads anything.
    let ended = rig.engine.check_updates(|| {}).await;
    assert_eq!(
        ended.err().map(|e| e.title).as_deref(),
        Some("Sign in to check for updates")
    );

    // Signed in, the check gets as far as the installed games, whose records it
    // needs, and the download records it doesn't need still can't be read.
    let rig = rig_on(&server, Arc::new(SignedIn(true)), Arc::clone(&local) as _);
    let reads = local.2.load(Ordering::SeqCst);
    let ended = rig.engine.check_updates(|| {}).await;
    assert!(
        local.2.load(Ordering::SeqCst) > reads,
        "the check never read the installed games"
    );
    let title = ended.err().map(|e| e.title);
    assert_ne!(
        title.as_deref(),
        Some("The download records could not be read")
    );
    assert_ne!(title.as_deref(), Some("Sign in to check for updates"));
}

/// Game 10 is built until it is removed behind the app's back.
#[derive(Default)]
struct Removed(AtomicBool);

impl Local for Removed {
    fn installed(&self) -> Result<Installed, Unreadable> {
        let built = Built {
            linux: true,
            ..Built::default()
        };
        let gone = self.0.load(Ordering::Acquire);
        Ok((!gone).then_some((10, built)).into_iter().collect())
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        Ok(Machine::default())
    }

    fn doctor(&self, _: u64, _: bool, _: bool) -> Option<Checks> {
        Some(Checks {
            warn: 1,
            ..Checks::default()
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_doctor_found_goes_with_the_game() {
    let server = MockServer::start().await;
    let local = Arc::new(Removed::default());
    let rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::clone(&local) as _);
    assert!(rig.engine.start_checking());
    rig.engine.run_doctor(None, || {}).await.expect("a run");
    let found = rig.engine.game_doctor(10).await;
    assert_ne!(field(&found, "checked_at"), &Value::Null);

    local.0.store(true, Ordering::Release);
    rig.engine.forget_installed();
    let gone = rig.engine.game_doctor(10).await;
    assert_eq!(gone, super::values::nothing("game.doctor"));
}

/// Signed out, and counts how often it is asked.
#[derive(Default)]
struct Asked(AtomicUsize);

#[async_trait]
impl Account for Asked {
    async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }

    async fn username(&self, _: &dyn TokenProvider) -> Result<Option<String>, AuthError> {
        Ok(None)
    }

    async fn login(&self, _: zeroize::Zeroizing<String>) -> Result<(), AuthError> {
        Err(AuthError::LoginAborted)
    }

    async fn sign_out(&self) -> Result<(), AuthError> {
        Ok(())
    }
}

/// The keychain may prompt for it.
#[tokio::test(flavor = "multi_thread")]
async fn the_doctor_asks_for_the_sign_in_only_for_a_linux_game() {
    let server = MockServer::start().await;
    let account = Arc::new(Asked::default());
    let rig = rig_on(
        &server,
        Arc::clone(&account) as _,
        Arc::new(Checked::default()),
    );
    // The app asks too, when it reads the play sessions as it starts. Nothing else runs
    // after that.
    let started = Instant::now();
    while !matches!(rig.engine.passes_ended(), (1.., false)) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "it never ended"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(account.0.load(Ordering::SeqCst), 1);
    for (game, asks) in [(11, false), (10, true)] {
        let before = account.0.load(Ordering::SeqCst);
        assert!(rig.engine.start_checking());
        rig.engine
            .run_doctor(Some(game), || {})
            .await
            .expect("a run");
        let asked = account.0.load(Ordering::SeqCst) > before;
        assert_eq!(asked, asks, "{game}");
    }
}

/// Signed in; saving a refreshed sign-in fails while `failing` is set, with a store
/// error that names a made-up file and a made-up token.
struct Unsaved {
    failing: AtomicBool,
    /// When set, a save waits for `release` after saying it began on `entered`.
    held: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Unsaved {
    fn failing() -> Self {
        Unsaved {
            failing: AtomicBool::new(true),
            held: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }
}

const STORE_WORDS: &str = "/made/up/tokens.json: FAKE-refresh-0123";

#[async_trait]
impl Account for Unsaved {
    async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError> {
        SignedIn(true).session().await
    }

    async fn username(&self, t: &dyn TokenProvider) -> Result<Option<String>, AuthError> {
        SignedIn(true).username(t).await
    }

    async fn login(&self, _: zeroize::Zeroizing<String>) -> Result<(), AuthError> {
        Ok(())
    }

    async fn persist(&self) -> Result<(), AuthError> {
        if self.held.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        if self.failing.load(Ordering::SeqCst) {
            Err(AuthError::Store(STORE_WORDS.to_string()))
        } else {
            Ok(())
        }
    }

    async fn sign_out(&self) -> Result<(), AuthError> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_that_cannot_be_saved_is_said_once_until_a_save_works() {
    let server = MockServer::start().await;
    let account = Arc::new(Unsaved::failing());
    let mut rig = rig_on(
        &server,
        Arc::clone(&account) as Arc<dyn Account>,
        Arc::new(Canned),
    );
    rig.engine.persist().await;
    rig.model.pump();
    match rig.model.modal() {
        Some(Modal::Error { error, .. }) => {
            assert_eq!(error.title, "The sign-in could not be saved");
            assert_eq!(error.class, "Auth");
            assert_eq!(
                error.message,
                "The token store did not take the refreshed sign-in."
            );
            assert!(error.hint.contains("next launch"), "{error:?}");
            assert!(error.retry.is_none(), "{error:?}");
            let shown = format!("{error:?}");
            assert!(
                !shown.contains("made/up") && !shown.contains("FAKE-"),
                "{shown}"
            );
        }
        other => panic!("{:?}", other.map(|m| m.ticket())),
    }
    rig.model.dismiss();

    // Every later save tries again, and says nothing more.
    for _ in 0..3 {
        rig.engine.persist().await;
    }
    rig.model.pump();
    assert!(rig.model.modal().is_none());

    // Once a save worked, a new failure is news again.
    account.failing.store(false, Ordering::SeqCst);
    rig.engine.persist().await;
    account.failing.store(true, Ordering::SeqCst);
    rig.engine.persist().await;
    rig.model.pump();
    match rig.model.modal() {
        Some(Modal::Error { error, .. }) => {
            assert_eq!(error.title, "The sign-in could not be saved");
        }
        other => panic!("{:?}", other.map(|m| m.ticket())),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unsaved_sign_in_is_said_once_the_errors_can_be_shown() {
    let server = MockServer::start().await;
    let mut rig = rig_on(&server, Arc::new(Unsaved::failing()), Arc::new(Canned));
    // Before the model takes errors, nothing can be said, and nothing counts as said.
    let failures = rig.engine.detach().expect("attached");
    rig.engine.persist().await;
    rig.engine.attach(failures);
    rig.model.pump();
    assert!(rig.model.modal().is_none());
    rig.engine.persist().await;
    rig.model.pump();
    match rig.model.modal() {
        Some(Modal::Error { error, .. }) => {
            assert_eq!(error.title, "The sign-in could not be saved");
        }
        other => panic!("{:?}", other.map(|m| m.ticket())),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_that_ends_during_a_sign_out_says_nothing() {
    let server = MockServer::start().await;
    let account = Arc::new(Unsaved::failing());
    let mut rig = rig_on(
        &server,
        Arc::clone(&account) as Arc<dyn Account>,
        Arc::new(Canned),
    );
    // A sign-out that began while the save ran, and still runs.
    save_across(&rig, &account, async |engine| {
        assert!(engine.start_sign_out());
    })
    .await;
    rig.model.pump();
    assert!(rig.model.modal().is_none());
}

/// Holds a failing save until `between` has run, then lets it end.
async fn save_across(rig: &Rig, account: &Unsaved, between: impl AsyncFnOnce(&Engine)) {
    account.held.store(true, Ordering::SeqCst);
    let engine = Arc::clone(&rig.engine);
    let saving = tokio::spawn(async move { engine.persist().await });
    let soon = Duration::from_secs(10);
    tokio::time::timeout(soon, account.entered.notified())
        .await
        .expect("the save never began");
    between(&rig.engine).await;
    account.held.store(false, Ordering::SeqCst);
    account.release.notify_one();
    tokio::time::timeout(soon, saving)
        .await
        .expect("the save never ended")
        .expect("the save ended");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_of_a_sign_in_that_is_gone_says_nothing() {
    let server = MockServer::start().await;
    let account = Arc::new(Unsaved::failing());
    let mut rig = rig_on(
        &server,
        Arc::clone(&account) as Arc<dyn Account>,
        Arc::new(Canned),
    );
    // A sign-out that ended while the save ran.
    save_across(&rig, &account, async |engine| {
        assert!(engine.start_sign_out());
        engine.sign_out(false).await.expect("signed out");
        engine.end_sign_out();
    })
    .await;
    // A sign-in that ended while the save ran.
    save_across(&rig, &account, async |engine| {
        let code = zeroize::Zeroizing::new("made-up".to_string());
        engine.sign_in(code).await.expect("signed in");
    })
    .await;
    rig.model.pump();
    assert!(rig.model.modal().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_sign_in_that_cannot_be_saved_is_said_again() {
    let server = MockServer::start().await;
    let account = Arc::new(Unsaved::failing());
    let mut rig = rig_on(
        &server,
        Arc::clone(&account) as Arc<dyn Account>,
        Arc::new(Canned),
    );
    for _ in 0..2 {
        rig.engine.persist().await;
        rig.model.pump();
        match rig.model.modal() {
            Some(Modal::Error { error, .. }) => {
                assert_eq!(error.title, "The sign-in could not be saved");
            }
            other => panic!("{:?}", other.map(|m| m.ticket())),
        }
        rig.model.dismiss();
        rig.model.pump();
        let code = zeroize::Zeroizing::new("made-up".to_string());
        rig.engine.sign_in(code).await.expect("signed in");
    }
}

/// Nothing is set up; the download records hold what `bytes` says.
#[derive(Default)]
struct Downloaded {
    bytes: std::sync::Mutex<HashMap<u64, u64>>,
    /// The records can't be read.
    broken: AtomicBool,
}

impl Local for Downloaded {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Ok(Installed::new())
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(UnreadRecords);
        }
        Ok(Machine {
            downloaded_bytes: self.bytes.lock().expect("bytes").clone(),
            ..Machine::default()
        })
    }
}

async fn library_reads(server: &MockServer) -> usize {
    let asked = server.received_requests().await.unwrap_or_default();
    asked
        .iter()
        .filter(|r| r.url.path() == "/account/getFilteredProducts")
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_download_shows_in_the_library_without_asking_gog_again() {
    let server = gog().await;
    let local = Arc::new(Downloaded::default());
    let mut rig = rig_on(&server, Arc::new(SignedIn(true)), Arc::clone(&local) as _);
    let stats = value(&mut rig.model, "library.stats", &[]).await;
    assert_eq!(field(&stats, "installed"), &Value::Num(0.0));
    let game = value(&mut rig.model, "game", &["11"]).await;
    assert_eq!(field(&game, "lane"), &Value::str("none"));
    value(&mut rig.model, "library", &[]).await;
    let asked = library_reads(&server).await;

    local.bytes.lock().expect("bytes").insert(11, 700);
    rig.model.backend().shared.refresh_downloaded(11);

    let stats_key = SourceKey::new("library.stats", &[]).expect("a source");
    let game_key = SourceKey::new("game", &["11"]).expect("a source");
    let library_key = SourceKey::new("library", &[]).expect("a source");
    let started = Instant::now();
    loop {
        rig.model.pump();
        let stats = rig.model.value(&stats_key).expect("stats");
        let game = rig.model.value(&game_key).expect("the game");
        let library = rig.model.value(&library_key).expect("the library");
        let row = items(library)
            .iter()
            .find(|g| field(g, "id") == &Value::str("11"))
            .expect("game 11");
        if field(stats, "installed") == &Value::Num(1.0)
            && field(stats, "disk_bytes") == &Value::Num(700.0)
            && field(game, "lane") == &Value::str("installer")
            && field(row, "size_on_disk") == &Value::Num(700.0)
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the library never showed the download"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(library_reads(&server).await, asked);
}

/// The download records hold `bytes`. While gated, each read of them tells `arrived`
/// what it read and waits for a word on `go`. The installed games can't be read.
struct Gated {
    bytes: std::sync::Mutex<u64>,
    gated: AtomicBool,
    arrived: std::sync::Mutex<std::sync::mpsc::Sender<u64>>,
    go: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

/// What the test holds of a [`Gated`].
struct Gate {
    local: Arc<Gated>,
    arrived: std::sync::mpsc::Receiver<u64>,
    go: std::sync::mpsc::Sender<()>,
}

impl Gate {
    fn new() -> Self {
        let (arrive, arrived) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel();
        let local = Arc::new(Gated {
            bytes: std::sync::Mutex::new(0),
            gated: AtomicBool::new(false),
            arrived: std::sync::Mutex::new(arrive),
            go: std::sync::Mutex::new(wait),
        });
        Gate { local, arrived, go }
    }

    fn set(&self, bytes: u64) {
        *self.local.bytes.lock().expect("bytes") = bytes;
    }

    /// Waits for a gated read and says what it read.
    async fn arrival(&self) -> u64 {
        let started = Instant::now();
        loop {
            if let Ok(read) = self.arrived.try_recv() {
                return read;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "no read came");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl Local for Gated {
    fn installed(&self) -> Result<Installed, Unreadable> {
        Err(Unreadable)
    }

    fn read(&self, _: &[u64]) -> Result<Machine, UnreadRecords> {
        let bytes = *self.bytes.lock().expect("bytes");
        if self.gated.load(Ordering::SeqCst) {
            let go = self.go.lock().expect("go");
            self.arrived
                .lock()
                .expect("arrived")
                .send(bytes)
                .expect("a test");
            go.recv().expect("a word");
        }
        Ok(Machine {
            downloaded_bytes: HashMap::from([(11, bytes)]),
            ..Machine::default()
        })
    }
}

fn disk(stats: &Value) -> &Value {
    field(stats, "disk_bytes")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_ends_while_the_library_is_read_is_in_it() {
    let server = gog().await;
    let gate = Gate::new();
    let rig = rig_on(
        &server,
        Arc::new(SignedIn(true)),
        Arc::clone(&gate.local) as _,
    );
    gate.local.gated.store(true, Ordering::SeqCst);
    let engine = Arc::clone(&rig.engine);
    let first = tokio::spawn(async move { engine.store_page(10).await });
    // The library's read has the records from before the download.
    assert_eq!(gate.arrival().await, 0);
    gate.set(700);
    let engine = Arc::clone(&rig.engine);
    let again = tokio::spawn(async move { engine.reread_records().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.go.send(()).expect("the first read");
    first.await.expect("the library read");
    // The re-read waited for it, and reads the records after.
    assert_eq!(gate.arrival().await, 700);
    gate.go.send(()).expect("the re-read");
    assert!(again.await.expect("the re-read"));
    gate.local.gated.store(false, Ordering::SeqCst);
    let key = SourceKey::new("library.stats", &[]).expect("a source");
    let (stats, _) = rig.engine.read(&key).await;
    assert_eq!(disk(&stats), &Value::Num(700.0));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_library_read_a_reread_reads_nothing() {
    let server = gog().await;
    let gate = Gate::new();
    let rig = rig_on(
        &server,
        Arc::new(SignedIn(true)),
        Arc::clone(&gate.local) as _,
    );
    assert!(!rig.engine.reread_records().await);
    assert_eq!(library_reads(&server).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_newest_records_are_kept_and_the_librarys_failures_too() {
    let server = gog().await;
    let gate = Gate::new();
    let rig = rig_on(
        &server,
        Arc::new(SignedIn(true)),
        Arc::clone(&gate.local) as _,
    );
    // The installed games can't be read: the snapshot holds that failure, unsaid.
    rig.engine.store_page(10).await;

    gate.local.gated.store(true, Ordering::SeqCst);
    gate.set(500);
    let engine = Arc::clone(&rig.engine);
    let older = tokio::spawn(async move { engine.reread_records().await });
    assert_eq!(gate.arrival().await, 500);
    gate.set(700);
    let engine = Arc::clone(&rig.engine);
    let newer = tokio::spawn(async move { engine.reread_records().await });
    // Give a second read the chance to start before the first ends.
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.go.send(()).expect("the older");
    assert!(older.await.expect("the older"));
    assert_eq!(gate.arrival().await, 700);
    gate.go.send(()).expect("the newer");
    assert!(newer.await.expect("the newer"));
    gate.local.gated.store(false, Ordering::SeqCst);

    let key = SourceKey::new("library.stats", &[]).expect("a source");
    let (stats, failures) = rig.engine.read(&key).await;
    assert_eq!(disk(&stats), &Value::Num(700.0));
    assert!(
        failures
            .iter()
            .any(|f| f.title == "The installed games could not be read"),
        "{failures:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_library_forgotten_during_a_reread_is_read_whole_again() {
    let server = gog().await;
    let gate = Gate::new();
    let rig = rig_on(
        &server,
        Arc::new(SignedIn(true)),
        Arc::clone(&gate.local) as _,
    );
    rig.engine.store_page(10).await;
    let asked = library_reads(&server).await;

    gate.local.gated.store(true, Ordering::SeqCst);
    gate.set(500);
    let engine = Arc::clone(&rig.engine);
    let again = tokio::spawn(async move { engine.reread_records().await });
    assert_eq!(gate.arrival().await, 500);
    rig.engine.forget();
    gate.set(700);
    gate.go.send(()).expect("the re-read");
    assert!(!again.await.expect("the re-read"));
    gate.local.gated.store(false, Ordering::SeqCst);

    let key = SourceKey::new("library.stats", &[]).expect("a source");
    let (stats, _) = rig.engine.read(&key).await;
    assert_eq!(disk(&stats), &Value::Num(700.0));
    assert_eq!(library_reads(&server).await, asked + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reread_after_a_forget_waits_for_no_older_read_and_asks_gog_nothing() {
    let server = gog().await;
    let gate = Gate::new();
    let rig = rig_on(
        &server,
        Arc::new(SignedIn(true)),
        Arc::clone(&gate.local) as _,
    );
    gate.local.gated.store(true, Ordering::SeqCst);
    let engine = Arc::clone(&rig.engine);
    let first = tokio::spawn(async move { engine.store_page(10).await });
    assert_eq!(gate.arrival().await, 0);
    // A refresh or a sign-out leaves that read behind, and the download ends after.
    rig.engine.forget();
    let engine = Arc::clone(&rig.engine);
    let again = tokio::spawn(async move { engine.reread_records().await });
    let done = tokio::time::timeout(Duration::from_secs(5), again).await;
    assert!(
        !done
            .expect("not held by the older read")
            .expect("the re-read"),
        "nothing to read again"
    );
    assert_eq!(library_reads(&server).await, 1);
    gate.go.send(()).expect("the first read");
    first.await.expect("the first read");
}

/// A game whose catalog entry is cached keeps its installers' systems; any other takes
/// the library listing's.
#[test]
fn platforms_come_from_the_listing_where_no_catalog_entry_is_cached() {
    use gogo::gog::catalog::Os;
    use gogo::gog::library::LibraryProduct;
    let row = |id: u64, works_on: &[Os]| LibraryProduct {
        id,
        title: format!("Game {id}"),
        slug: None,
        is_hidden: false,
        is_game: true,
        works_on: works_on.to_vec(),
    };
    let products = [
        row(1, &[Os::Windows, Os::Mac]),
        row(2, &[Os::Windows, Os::Linux]),
        row(3, &[Os::Mac]),
        row(4, &[]),
    ];
    let mut machine = Machine::default();
    machine.platforms.insert(1, vec![Os::Linux]);
    machine.platforms.insert(2, Vec::new());
    machine.platforms.insert(4, Vec::new());
    super::engine::listed_platforms(&mut machine, &products);
    assert_eq!(machine.platforms[&1], [Os::Linux]);
    assert_eq!(machine.platforms[&2], [Os::Windows, Os::Linux]);
    assert_eq!(machine.platforms[&3], [Os::Mac]);
    assert!(machine.platforms[&4].is_empty());
}

#[test]
fn the_builds_listed_follow_the_system_asked_for() {
    use super::engine::builds_for;
    assert_eq!(builds_for(None), Some(false));
    assert_eq!(builds_for(Some("windows")), Some(false));
    assert_eq!(builds_for(Some("mac")), Some(true));
    assert_eq!(builds_for(Some("linux")), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lists_that_show_download_sizes_say_when_the_download_records_cannot_be_read() {
    for name in ["apps", "updates"] {
        let server = MockServer::start().await;
        let local = Arc::new(Downloaded::default());
        local.broken.store(true, Ordering::SeqCst);
        let mut rig = rig_on(&server, Arc::new(SignedIn(false)), local);
        assert!(items(&value(&mut rig.model, name, &[]).await).is_empty());
        assert_eq!(
            unread_records_title(&mut rig).await,
            "The download records could not be read",
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unlisted_games_page_says_once_when_the_download_records_cannot_be_read() {
    let server = gog().await;
    let local = Arc::new(Downloaded::default());
    local.broken.store(true, Ordering::SeqCst);
    let mut rig = rig_on(&server, Arc::new(SignedIn(true)), local);
    // The library's read fails too: the same failure, listed once for both.
    value(&mut rig.model, "game", &["99"]).await;
    assert_eq!(
        unread_records_title(&mut rig).await,
        "The download records could not be read"
    );
    rig.model.dismiss();
    rig.model.pump();
    assert!(rig.model.modal().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reread_that_cannot_read_the_records_leaves_the_library_as_it_was() {
    let server = gog().await;
    let local = Arc::new(Downloaded::default());
    local.bytes.lock().expect("bytes").insert(11, 700);
    let rig = rig_on(&server, Arc::new(SignedIn(true)), Arc::clone(&local) as _);
    let key = SourceKey::new("library.stats", &[]).expect("a source");
    let (stats, _) = rig.engine.read(&key).await;
    assert_eq!(disk(&stats), &Value::Num(700.0));
    local.bytes.lock().expect("bytes").insert(11, 900);
    local.broken.store(true, Ordering::SeqCst);
    assert!(!rig.engine.reread_records().await);
    let (stats, _) = rig.engine.read(&key).await;
    assert_eq!(disk(&stats), &Value::Num(700.0));
    local.broken.store(false, Ordering::SeqCst);
    assert!(rig.engine.reread_records().await);
    let (stats, _) = rig.engine.read(&key).await;
    assert_eq!(disk(&stats), &Value::Num(900.0));
}

#[tokio::test]
async fn the_api_client_stops_a_later_hop_to_another_host() {
    let (first, other) = (MockServer::start().await, MockServer::start().await);
    gogo::gog::trust::allow_mock_server(&first.uri());
    // `localhost`: not the mock server that was named.
    let away = format!("http://localhost:{}/c", other.address().port());
    for (from, to) in [("/a", "/b"), ("/b", away.as_str())] {
        Mock::given(path(from))
            .respond_with(ResponseTemplate::new(302).insert_header("location", to))
            .mount(&first)
            .await;
    }

    let client = super::api_client().expect("a client");
    let request = client.get(format!("{}/a", first.uri())).bearer_auth("t");
    let got = request.send().await.expect("an answer");

    assert_eq!(got.status().as_u16(), 302);
    assert!(other.received_requests().await.expect("kept").is_empty());
}

/// A server that answers `/v2/games/{id}` with a page after `failing` failures.
async fn store_failing(server: &MockServer, id: u64, failing: u64) {
    let route = format!("/v2/games/{id}");
    Mock::given(path(route.as_str()))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(failing)
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(path(route.as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(page(&server.uri()), "application/json"),
        )
        .with_priority(2)
        .mount(server)
        .await;
}

async fn page_reads(server: &MockServer, id: u64) -> usize {
    let route = format!("/v2/games/{id}");
    server
        .received_requests()
        .await
        .expect("recorded")
        .iter()
        .filter(|r| r.url.path() == route)
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_failed_is_read_again_only_after_the_cool_down() {
    let server = gog().await;
    store_failing(&server, 50, 2).await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let engine = &rig.engine;
    let wait = super::engine::RETRY_AFTER;

    // However often it is asked for, a failure is read once.
    for _ in 0..20 {
        assert!(engine.links(50).await.is_none());
    }
    assert_eq!(page_reads(&server, 50).await, 1);
    // The whole page has a slot of its own and is left alone just the same.
    for _ in 0..20 {
        assert!(engine.overview(50).await.is_none());
    }
    assert_eq!(page_reads(&server, 50).await, 2);

    engine.advance(wait - Duration::from_secs(30));
    assert!(engine.links(50).await.is_none());
    assert!(engine.overview(50).await.is_none());
    assert_eq!(page_reads(&server, 50).await, 2, "not yet");

    // Due: read once more, and the server answers now. A success is kept for good.
    engine.advance(Duration::from_secs(30));
    assert!(engine.links(50).await.is_some());
    assert_eq!(page_reads(&server, 50).await, 3);
    engine.advance(wait * 10);
    assert!(engine.links(50).await.is_some());
    assert_eq!(page_reads(&server, 50).await, 3);
    assert_eq!(rig.engine.pages_kept().1, 1, "one entry, not one per try");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_failure_starts_the_cool_down_again() {
    let server = gog().await;
    store_failing(&server, 51, 2).await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let engine = &rig.engine;
    let wait = super::engine::RETRY_AFTER;
    assert!(engine.links(51).await.is_none());
    engine.advance(wait);
    assert!(engine.links(51).await.is_none(), "failed again");
    assert_eq!(page_reads(&server, 51).await, 2);
    engine.advance(wait - Duration::from_secs(30));
    assert!(engine.links(51).await.is_none());
    assert_eq!(page_reads(&server, 51).await, 2, "the window began anew");
    engine.advance(Duration::from_secs(30));
    assert!(engine.links(51).await.is_some());
    assert_eq!(page_reads(&server, 51).await, 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_being_read_is_shared_with_its_pictures() {
    let server = gog().await;
    Mock::given(path("/v2/games/52"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(page(&server.uri()), "application/json")
                .set_delay(Duration::from_millis(300)),
        )
        .mount(&server)
        .await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let engine = Arc::clone(&rig.engine);
    let opened = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move { engine.overview(52).await }
    });
    // The page is being read; its pictures are asked for now, and ride on that read.
    while !engine.pages_kept().0.contains(&52) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(engine.links(52).await.is_some());
    assert!(opened.await.expect("joined").is_some());
    assert_eq!(page_reads(&server, 52).await, 1);
    assert_eq!(engine.pages_kept().1, 0, "no second entry made");
}

const MARKER: &str = "GOGO_GUI_ISOLATED";

/// `true` in the child, which runs `test` of `module` in a made-up home of its own; the
/// parent waits for it and returns. `comet` gives the child a made-up Comet.
pub(crate) fn isolated_in(module: &str, test: &str, comet: bool) -> bool {
    if std::env::var_os(MARKER).is_some() {
        return true;
    }
    let scratch = scratch();
    let home = scratch.path().canonicalize().expect("a scratch home");
    // A runtime dir, as a session has one: the app uses it only if nobody else can enter.
    // And gogo's home, private whatever the umask: its folders are walked and vetted.
    for dir in ["run", "gogo"] {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(home.join(dir))
            .expect("a private folder");
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("this binary"));
    child
        .args([&format!("{module}::{test}"), "--exact", "--nocapture"])
        .env(MARKER, "1")
        // A limit set for the developer's runs would refuse the tests' own.
        .env_remove("GOGO_LIMIT")
        .env("HOME", &home)
        .env("GOGO_HOME", home.join("gogo"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env_remove("GOGO_CONFIG")
        .env_remove("GOGO_COMPAT_DIR")
        .env_remove("GOGO_COMET");
    // A Mac's app uses the user's temp dir for the same, and looks in two Applications folders.
    #[cfg(target_os = "macos")]
    child
        .env("TMPDIR", home.join("run"))
        .env(
            "GOGO_TEST_APPLICATIONS",
            std::env::join_paths([home.join("apps"), home.join("own-apps")]).expect("a list"),
        )
        .env_remove("GOGO_LOG_DIR");
    if comet {
        use std::os::unix::fs::PermissionsExt as _;
        let file = home.join("comet");
        std::fs::write(&file, "#!/bin/sh\n").expect("a made-up Comet");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("a mode");
        child.env("GOGO_COMET", file);
    }
    let status = child.output().expect("the child runs");
    let out = String::from_utf8_lossy(&status.stdout);
    assert!(
        status.status.success() && out.contains("1 passed"),
        "{out}\n{}",
        String::from_utf8_lossy(&status.stderr)
    );
    false
}

pub(crate) fn root() -> PathBuf {
    PathBuf::from(std::env::var_os("GOGO_HOME").expect("set for the child"))
}
