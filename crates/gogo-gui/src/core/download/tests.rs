//! Downloads over a local server standing in for GOG and a scratch folder under
//! `target/`. Nothing here talks to GOG or touches this machine's state.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gogo::config::Config;
use gogo::engine::{FreeSpace, sidecar};
use gogo::gog::endpoints::Endpoints;
use gogo_contract::{Value, actions};
use gogo_gui_model::{
    DWELL, InputEvent, Invocation, JobId, JobState, JobStatus, Modal, Model, Outcome, Press,
    SourceKey,
};
use md5::{Digest, Md5};
use wiremock::matchers::{header, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::tests::{ACCESS, NoBrowser, SignedIn, scratch};
use super::super::{CoreBackend, Engine, Parts};
use super::Downloads;
use crate::app::App;
use crate::data::Data;
use crate::s1::Driven;

/// Far longer than any test waits: a request that only a cancel ends.
pub(in crate::core) const NEVER: Duration = Duration::from_secs(60);
const SOON: Duration = Duration::from_secs(20);
/// Bytes of one file, in three chunks.
const SIZE: usize = 15;

fn contents(name: &str) -> Vec<u8> {
    name.bytes().cycle().take(SIZE).collect()
}

fn md5_hex(data: &[u8]) -> String {
    Md5::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The listing of product `id`: one Windows installer, `files` naming its parts.
fn listing(server: &MockServer, id: u64, files: &[&str], version: &str) -> ResponseTemplate {
    listing_sized(server, id, files, version, SIZE)
}

fn listing_sized(
    server: &MockServer,
    id: u64,
    files: &[&str],
    version: &str,
    size: usize,
) -> ResponseTemplate {
    let parts: Vec<String> = files
        .iter()
        .map(|name| {
            let link = format!("{}/dl/{name}", server.uri());
            format!(r#"{{"id":"{name}","size":{size},"downlink":"{link}"}}"#)
        })
        .collect();
    let body = format!(
        r#"{{"id":{id},"title":"Game {id}","downloads":{{"installers":[{{
            "id":"en1","name":"Setup","os":"windows","language":"en",
            "language_full":"English","version":"{version}",
            "total_size":{},"files":[{}]}}]}}}}"#,
        size * files.len(),
        parts.join(",")
    );
    ResponseTemplate::new(200).set_body_raw(body, "application/json")
}

pub(in crate::core) async fn product(server: &MockServer, id: u64, files: &[&str], version: &str) {
    Mock::given(path(format!("/products/{id}")))
        .and(header("authorization", format!("Bearer {ACCESS}").as_str()))
        .respond_with(listing(server, id, files, version))
        .mount(server)
        .await;
}

/// The link and checksum of file `name`.
async fn links(server: &MockServer, name: &str) {
    let data = contents(name);
    let chunks: String = data
        .chunks(5)
        .enumerate()
        .map(|(i, c)| {
            format!(
                r#"<chunk id="{i}" from="{}" to="{}" method="md5">{}</chunk>"#,
                i * 5,
                i * 5 + 4,
                md5_hex(c)
            )
        })
        .collect();
    let xml = format!(
        r#"<file name="{name}.bin" available="1" chunks="3" total_size="{SIZE}">{chunks}</file>"#
    );
    let link = format!(
        r#"{{"downlink":"{0}/cdn/{name}?token=FAKE-LINK-TOKEN","checksum":"{0}/sum/{name}"}}"#,
        server.uri()
    );
    Mock::given(path(format!("/dl/{name}")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(link, "application/json"))
        .mount(server)
        .await;
    Mock::given(path(format!("/sum/{name}")))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml))
        .mount(server)
        .await;
}

fn range(i: usize) -> String {
    format!("bytes={}-{}", i * 5, i * 5 + 4)
}

fn chunk(name: &str, i: usize) -> ResponseTemplate {
    ResponseTemplate::new(206).set_body_bytes(contents(name)[i * 5..i * 5 + 5].to_vec())
}

/// Chunk `i` of file `name` answers after `delay`.
pub(in crate::core) async fn serve(server: &MockServer, name: &str, delays: [Duration; 3]) {
    links(server, name).await;
    for (i, delay) in delays.into_iter().enumerate() {
        Mock::given(path(format!("/cdn/{name}")))
            .and(header("range", range(i).as_str()))
            .respond_with(chunk(name, i).set_delay(delay))
            .mount(server)
            .await;
    }
}

/// File `name` whose last chunk hangs the first time it is asked for.
async fn serve_stalling_once(server: &MockServer, name: &str) {
    Mock::given(path(format!("/cdn/{name}")))
        .and(header("range", range(2).as_str()))
        .respond_with(chunk(name, 2).set_delay(NEVER))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(server)
        .await;
    serve(server, name, [Duration::ZERO; 3]).await;
}

struct Space(u64);

impl FreeSpace for Space {
    fn available_bytes(&self, _: &std::path::Path) -> std::io::Result<u64> {
        Ok(self.0)
    }
}

struct Scratch {
    root: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Self {
        let root = scratch();
        gogo::state::set_test_home(root.path().join("home"));
        Scratch { root }
    }

    /// Where downloads go.
    fn downloads(&self) -> PathBuf {
        self.root.path().join("downloads")
    }

    fn parts(&self, server: &MockServer, free: u64) -> Parts {
        let mut config = Config::default();
        config.download.dir = Some(self.downloads().display().to_string());
        config.download.workers = 3;
        config.network.retries = 1;
        Parts {
            account: Arc::new(SignedIn(true)),
            local: Arc::new(Nothing),
            http: reqwest::Client::new(),
            endpoints: Endpoints::at(&server.uri()),
            language: "en".to_string(),
            download_dir: self.downloads(),
            browser: Arc::new(NoBrowser),
            launcher: Arc::new(crate::core::tests::NoLauncher),
            config,
            settings: gogo_contract::Value::List(Vec::new()),
            config_path: self.downloads().join("config.toml"),
            pipelines: Arc::new(super::super::install::NoPipelines),
            cloud: std::sync::Arc::new(crate::core::tests::NoCloud),
            playtime: None,
            sessions: None,
            sends_sessions: true,
            free_space: Arc::new(Space(free)),
        }
    }

    /// The folder of product `id`'s files.
    fn game(&self, id: u64) -> PathBuf {
        self.downloads().join(format!("Game {id}"))
    }
}

struct Nothing;

impl super::super::local::Local for Nothing {
    fn installed(&self) -> Result<super::super::local::Installed, super::super::local::Unreadable> {
        Ok(Default::default())
    }

    fn read(
        &self,
        _: &[u64],
    ) -> Result<super::super::local::Machine, super::super::local::UnreadRecords> {
        Ok(super::super::local::Machine::default())
    }
}

struct Rig {
    model: Model<CoreBackend>,
    downloads: Arc<Downloads>,
    scratch: Scratch,
    input: u64,
    now: Duration,
}

impl Rig {
    fn new(server: &MockServer) -> Self {
        Self::with_space(server, u64::MAX)
    }

    fn with_space(server: &MockServer, free: u64) -> Self {
        let scratch = Scratch::new();
        let engine = Arc::new(Engine::new(scratch.parts(server, free)));
        let backend = CoreBackend::new(engine, tokio::runtime::Handle::current(), None);
        let downloads = backend.downloads();
        Rig {
            model: Model::new(backend, || {}),
            downloads,
            scratch,
            input: 0,
            now: Duration::ZERO,
        }
    }

    fn next(&mut self) -> InputEvent {
        self.input += 1;
        InputEvent(self.input)
    }

    fn invoke(&mut self, invocation: &Invocation) -> Outcome {
        let event = self.next();
        let outcome = self.model.invoke(invocation, event);
        self.model.pump();
        outcome
    }

    async fn until(&mut self, what: &str, done: impl Fn(&Model<CoreBackend>) -> bool) {
        let started = Instant::now();
        loop {
            self.model.pump();
            crate::dialog::assert_modal_says_kind_once(self.model.modal());
            if done(&self.model) {
                return;
            }
            assert!(
                started.elapsed() < SOON,
                "never {what}: {:?} {:?}",
                self.model.modal(),
                self.statuses()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn ids(&self) -> Vec<JobId> {
        self.model.jobs().ids().cloned().collect()
    }

    fn statuses(&self) -> Vec<JobStatus> {
        let jobs = self.model.jobs();
        jobs.ids()
            .filter_map(|id| jobs.status(id).cloned())
            .collect()
    }

    fn status(&self, n: usize) -> JobStatus {
        self.statuses()[n].clone()
    }

    async fn job_is(&mut self, n: usize, state: JobState) {
        self.until(&format!("job {n} {state:?}"), |m| {
            let id = m.jobs().ids().nth(n);
            // As of the last drain: what `job.resume` and `job.retry` go by.
            id.and_then(|id| m.jobs().status(id))
                .is_some_and(|s| s.state == state)
        })
        .await;
    }

    /// Wait until job `n` has `bytes` on disk.
    async fn job_has(&mut self, n: usize, bytes: u64) {
        self.until(&format!("job {n} at {bytes}"), |m| {
            let id = m.jobs().ids().nth(n);
            id.and_then(|id| m.jobs().status(id))
                .is_some_and(|s| s.bytes == Some(bytes))
        })
        .await;
    }

    fn job(&mut self, action: &str, n: usize) {
        let id = self.ids()[n].as_str().to_string();
        let spec = actions::action(action).expect("an action");
        let invocation = Invocation::new(spec).arg("job", Value::str(id));
        assert_eq!(self.invoke(&invocation), Outcome::Accepted, "{action}");
    }

    fn ask(&mut self, id: u64) -> Outcome {
        let spec = actions::action("game.download").expect("an action");
        let invocation = Invocation::new(spec).arg("id", Value::str(id.to_string()));
        self.invoke(&invocation)
    }

    /// The text of the plan card, once it is up.
    async fn card(&mut self) -> String {
        self.until("a plan card", |m| {
            matches!(m.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let Some(Modal::PlanCard { plan, .. }) = self.model.modal() else {
            unreachable!()
        };
        format!("{plan:?}")
    }

    /// The card is seen for long enough, and its confirm control pressed.
    fn confirm(&mut self) {
        let ticket = self.model.modal().expect("a screen").ticket();
        self.model
            .presented(ticket, InputEvent(self.input), self.now);
        self.now += DWELL;
        let press = Press {
            event: self.next(),
            at: self.now,
            repeat: false,
        };
        assert_eq!(self.model.confirm(ticket, press), Outcome::Accepted);
        self.model.pump();
    }

    /// Ask for product `id`, agree, and wait for the job.
    async fn start(&mut self, id: u64) {
        let before = self.ids().len();
        assert_eq!(self.ask(id), Outcome::Accepted);
        self.card().await;
        self.confirm();
        self.until("a job", |m| m.jobs().ids().count() > before)
            .await;
    }

    async fn error(&mut self) -> gogo_gui_model::ErrorView {
        self.until("an error", |m| {
            matches!(m.modal(), Some(Modal::Error { .. }))
        })
        .await;
        let Some(Modal::Error { error, .. }) = self.model.modal() else {
            unreachable!()
        };
        error.clone()
    }
}

fn assert_complete(dir: &std::path::Path, name: &str) {
    let dest = dir.join(format!("{name}.bin"));
    assert_eq!(std::fs::read(&dest).expect("the file"), contents(name));
    assert!(!sidecar::part_path(&dest).exists());
}

fn assert_resumable(dir: &std::path::Path, name: &str) {
    let dest = dir.join(format!("{name}.bin"));
    assert!(!dest.exists(), "no final name");
    assert!(sidecar::part_path(&dest).exists());
    assert!(sidecar::plan_path(&dest).exists());
}

/// How often anything under `prefix` was asked for.
async fn asked(server: &MockServer, prefix: &str) -> usize {
    let requests = server.received_requests().await.expect("recording");
    requests
        .iter()
        .filter(|r| r.url.path().starts_with(prefix))
        .count()
}

async fn downloads_asked(server: &MockServer) -> usize {
    asked(server, "/dl/").await + asked(server, "/sum/").await + asked(server, "/cdn/").await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_runs_only_after_confirming_on_the_drawn_plan_card() {
    let server = super::super::tests::gog().await;
    // Over the fixed listing of product 10.
    let scratch = Scratch::new();
    Mock::given(path("/products/10"))
        .respond_with(listing(&server, 10, &["aaa"], "1.0"))
        .with_priority(1)
        .mount(&server)
        .await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    let engine = Arc::new(Engine::new(scratch.parts(&server, u64::MAX)));
    let backend = CoreBackend::new(engine, tokio::runtime::Handle::current(), None);
    let data = Data::core(backend, None, || {});
    let mut driven = Driven {
        app: App::new(None, data).expect("the app"),
        now: Duration::ZERO,
        seen: String::new(),
    };
    driven.until("Made Up").await;
    driven.press("Details of Made Up");
    driven.until("Download files").await;
    driven.press("Files");
    // The files tab has the table of what there is.
    driven.until("Setup").await;
    driven.press("Download");
    driven.until("Nothing changes until you confirm").await;
    assert_eq!(
        downloads_asked(&server).await,
        0,
        "planning asks for no file"
    );
    assert!(!scratch.downloads().exists(), "and creates nothing");
    for _ in 0..20 {
        driven.step();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        downloads_asked(&server).await,
        0,
        "seeing the card is no answer"
    );
    assert!(!scratch.downloads().exists());

    driven.press("Download");
    let started = Instant::now();
    while !scratch.game(10).join("aaa.bin").is_file() {
        driven.step();
        assert!(started.elapsed() < SOON, "never downloaded");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_complete(&scratch.game(10), "aaa");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_card_says_what_where_and_how_much() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa", "bbb"], "1.0").await;
    let mut rig = Rig::with_space(&server, 1000);
    assert_eq!(rig.ask(1), Outcome::Accepted);
    let card = rig.card().await;
    for said in [
        "Save to ",
        "Game 1",
        "Setup · Windows · English · 1.0 · part 2 of 2",
        "download: Some(30)",
        "free: Some(1000)",
        "these are for Windows",
    ] {
        assert!(card.contains(said), "{said}: {card}");
    }
    assert!(!card.contains("http"), "{card}");
    assert!(!rig.scratch.downloads().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn too_little_space_refuses_the_plan() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    let mut rig = Rig::with_space(&server, 10);
    rig.ask(1);
    let error = rig.error().await;
    assert_eq!((error.class.as_str(), &*error.exit_class), ("Disk", "6"));
    assert!(rig.ids().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_one_of_two_downloads_leaves_the_other() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    product(&server, 2, &["bbb"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO, Duration::ZERO, NEVER]).await;
    let slow = Duration::from_millis(600);
    serve(&server, "bbb", [Duration::ZERO, Duration::ZERO, slow]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.start(2).await;
    rig.job_has(0, 10).await;
    rig.job_is(1, JobState::Running).await;
    // What a skin's queue reads comes from these jobs.
    let key = SourceKey::new("queue.summary", &[] as &[&str]).expect("a source");
    let Some(Value::Map(summary)) = rig.model.value(&key) else {
        panic!("no queue summary");
    };
    assert_eq!(summary["active"], Value::Num(2.0));
    let status = rig.status(0);
    assert_eq!((status.total, status.files[0].chunks_total), (Some(15), 3));
    assert_eq!(status.files[0].state, "downloading");
    assert!(status.game.is_some());

    rig.job("job.cancel", 0);
    rig.job_is(0, JobState::Cancelled).await;
    rig.job_is(1, JobState::Done).await;
    assert_eq!(rig.status(0).state, JobState::Cancelled, "it stays so");
    assert_resumable(&rig.scratch.game(1), "aaa");
    assert_complete(&rig.scratch.game(2), "bbb");
    assert!(rig.model.modal().is_none(), "a cancel is no error");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_download_resumes_without_a_card_and_verifies() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve_stalling_once(&server, "aaa").await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_has(0, 10).await;

    rig.job("job.pause", 0);
    rig.job_is(0, JobState::Paused).await;
    assert_resumable(&rig.scratch.game(1), "aaa");
    // A paused game takes no second download.
    rig.ask(1);
    assert_eq!(rig.error().await.title, "Already in the queue");
    rig.model.dismiss();

    let first = asked(&server, "/cdn/aaa").await;
    rig.job("job.resume", 0);
    rig.job_is(0, JobState::Done).await;
    assert!(rig.model.modal().is_none(), "the same files: no card");
    assert_eq!(
        asked(&server, "/cdn/aaa").await,
        first + 1,
        "one chunk left"
    );
    assert_complete(&rig.scratch.game(1), "aaa");
    let done = rig.status(0);
    assert_eq!(
        (done.bytes, done.total, done.rate),
        (Some(15), Some(15), None)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_waits_for_the_queue() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve_stalling_once(&server, "aaa").await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_has(0, 10).await;
    let spec = actions::action("account.sign_out").expect("an action");
    let sign_out = Invocation::new(spec).arg("purge_state", Value::Bool(false));
    let refused = "Finish or cancel the queue first";

    // Running, then paused.
    rig.invoke(&sign_out);
    assert_eq!(rig.error().await.title, refused);
    rig.model.dismiss();
    rig.job("job.pause", 0);
    rig.job_is(0, JobState::Paused).await;
    rig.invoke(&sign_out);
    assert_eq!(rig.error().await.title, refused);
    rig.model.dismiss();

    rig.job("job.cancel", 0);
    rig.job_is(0, JobState::Cancelled).await;
    // A stopped run closes its files first.
    let downloads = Arc::clone(&rig.downloads);
    rig.until("nothing held", |_| !downloads.holds_jobs()).await;
    rig.invoke(&sign_out);
    assert!(rig.card().await.contains("The stored sign-in"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_changed_while_paused_is_shown_again() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve_stalling_once(&server, "aaa").await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_has(0, 10).await;
    rig.job("job.pause", 0);
    rig.job_is(0, JobState::Paused).await;

    server.reset().await;
    product(&server, 1, &["aaa"], "2.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    rig.job("job.resume", 0);
    assert!(rig.card().await.contains("2.0"));
    assert_eq!(downloads_asked(&server).await, 0, "not before the answer");

    // Saying no puts the job back.
    rig.model.dismiss();
    rig.job_is(0, JobState::Paused).await;
    assert_eq!(downloads_asked(&server).await, 0);

    rig.job("job.resume", 0);
    rig.card().await;
    rig.confirm();
    rig.job_is(0, JobState::Done).await;
    assert_complete(&rig.scratch.game(1), "aaa");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_expires_mid_download_is_resolved_again() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    Mock::given(path("/cdn/aaa"))
        .and(header("range", range(1).as_str()))
        .respond_with(ResponseTemplate::new(403))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_is(0, JobState::Done).await;
    assert_eq!(asked(&server, "/dl/aaa").await, 2);
    assert_complete(&rig.scratch.game(1), "aaa");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_raises_an_alert_without_an_address_and_can_be_retried() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    links(&server, "aaa").await;
    Mock::given(path("/cdn/aaa"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"wrong".to_vec()))
        .mount(&server)
        .await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    let error = rig.error().await;
    assert_eq!(rig.status(0).state, JobState::Failed);
    assert_eq!((error.class.as_str(), &*error.exit_class), ("CORRUPT", "5"));
    let said = format!("{error:?} {:?}", rig.status(0));
    assert!(!said.contains("FAKE-") && !said.contains("http"), "{said}");
    rig.model.dismiss();

    server.reset().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    rig.job("job.retry", 0);
    rig.job_is(0, JobState::Done).await;
    assert_complete(&rig.scratch.game(1), "aaa");
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_of_one_game_run_one_at_a_time() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve_stalling_once(&server, "aaa").await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_has(0, 10).await;
    rig.job("job.cancel", 0);
    rig.job_is(0, JobState::Cancelled).await;

    // The same game again, held at its last chunk; then the first job back.
    server.reset().await;
    product(&server, 1, &["aaa"], "1.0").await;
    let slow = Duration::from_millis(800);
    serve(&server, "aaa", [Duration::ZERO, Duration::ZERO, slow]).await;
    rig.start(1).await;
    rig.job_is(1, JobState::Running).await;
    rig.job("job.resume", 0);
    for _ in 0..20 {
        rig.model.pump();
        assert_eq!(rig.status(0).state, JobState::Queued);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    rig.job_is(1, JobState::Done).await;
    rig.job_is(0, JobState::Done).await;
    // What the second brought is not fetched again by the first.
    assert_eq!(asked(&server, "/cdn/aaa").await, 1);
    assert_complete(&rig.scratch.game(1), "aaa");
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_app_stops_downloads_and_keeps_what_they_had() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO, Duration::ZERO, NEVER]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_has(0, 10).await;

    let started = Instant::now();
    rig.downloads.shutdown().await;
    assert!(
        started.elapsed() < super::STOPPING,
        "stopped, not timed out"
    );
    assert_eq!(*rig.downloads.going.borrow(), 0);
    assert_resumable(&rig.scratch.game(1), "aaa");
    let task_dir = rig.scratch.game(1);
    let dest = task_dir.join("aaa.bin");
    assert_eq!(sidecar::load_bitmap(&dest, 3), [0b011]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rate_limit_reaches_the_queue_summary() {
    let server = MockServer::start().await;
    let mut rig = Rig::new(&server);
    let spec = actions::action("queue.set_rate_limit").expect("an action");
    let set = Invocation::new(spec).arg("rate", Value::Num(1_000_000.0));
    assert_eq!(rig.invoke(&set), Outcome::Accepted);
    assert_eq!(rig.downloads.rate_limit(), Some(1_000_000));
    // Saved, as Settings saves it.
    let file = rig.scratch.downloads().join("config.toml");
    let saved = || std::fs::read_to_string(&file).expect("the settings file");
    assert!(saved().contains("limit = 1000000"), "{}", saved());
    assert_eq!(rig.invoke(&Invocation::new(spec)), Outcome::Accepted);
    assert_eq!(rig.downloads.rate_limit(), None);
    assert!(saved().contains("limit = 0"), "{}", saved());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_newer_version_under_the_same_file_id_has_nothing_on_disk() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO, Duration::ZERO, NEVER]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_has(0, 10).await;
    rig.job("job.cancel", 0);
    rig.job_is(0, JobState::Cancelled).await;

    server.reset().await;
    product(&server, 1, &["aaa"], "1.0").await;
    rig.ask(1);
    assert!(rig.card().await.contains("resumes"));
    rig.model.dismiss();

    server.reset().await;
    Mock::given(path("/products/1"))
        .respond_with(listing_sized(&server, 1, &["aaa"], "2.0", 20))
        .mount(&server)
        .await;
    rig.ask(1);
    let card = rig.card().await;
    assert!(!card.contains("resumes"), "{card}");
    assert!(card.contains("download: Some(20)"), "{card}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_appeared_in_the_folder_shows_the_card_again() {
    let server = MockServer::start().await;
    for (id, name) in [(1, "aaa"), (2, "bbb"), (3, "ccc")] {
        product(&server, id, &[name], "1.0").await;
        serve(&server, name, [NEVER; 3]).await;
    }
    let mut rig = Rig::new(&server);
    // Two others hold both slots, so the third waits and creates nothing.
    rig.start(2).await;
    rig.start(3).await;
    rig.start(1).await;
    rig.job_is(2, JobState::Queued).await;
    rig.job("job.pause", 2);
    rig.job_is(2, JobState::Paused).await;

    let folder = rig.scratch.game(1);
    std::fs::create_dir_all(&folder).expect("the folder");
    std::fs::write(folder.join("aaa.bin"), b"someone else's").expect("a file");
    rig.job("job.resume", 2);
    assert!(rig.card().await.contains("may be replaced"));
    assert_eq!(asked(&server, "/dl/aaa").await, 0, "not before the answer");
    rig.downloads.shutdown().await;
}

fn invocation(action: &str, id: u64) -> Invocation {
    Invocation::new(actions::action(action).expect("an action"))
        .arg("id", Value::str(id.to_string()))
}

impl Rig {
    /// Press `action` on product `id`, and close the error screen it raises.
    async fn refused(&mut self, action: &str, id: u64) -> String {
        self.invoke(&invocation(action, id));
        let error = self.error().await;
        self.close();
        format!("{}: {}", error.title, error.message)
    }

    fn close(&mut self) {
        let ticket = self.model.modal().expect("a screen").ticket();
        self.model.cancel(ticket);
        self.model.pump();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_file_is_found_and_only_it_is_downloaded_again() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa", "bbb"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    serve(&server, "bbb", [Duration::ZERO; 3]).await;
    let mut rig = Rig::new(&server);

    let said = rig.refused("game.verify", 1).await;
    assert!(said.starts_with("Nothing downloaded to check"), "{said}");
    rig.start(1).await;
    rig.job_is(0, JobState::Done).await;

    let said = rig.refused("game.verify_fix", 1).await;
    assert!(said.starts_with("Verify the files first"), "{said}");
    let before = downloads_asked(&server).await;
    rig.invoke(&invocation("game.verify", 1));
    rig.job_is(1, JobState::Done).await;
    assert_eq!(rig.status(1).kind, gogo_gui_model::JobKind::Verify);
    assert_eq!(rig.status(1).bytes, Some(2 * SIZE as u64));
    assert_eq!(downloads_asked(&server).await, before, "checked offline");
    let said = rig.refused("game.verify_fix", 1).await;
    assert!(said.starts_with("Nothing to repair"), "{said}");

    let damaged = rig.scratch.game(1).join("bbb.bin");
    std::fs::write(&damaged, vec![0u8; SIZE]).expect("damage");
    rig.invoke(&invocation("game.verify", 1));
    rig.job_is(2, JobState::Failed).await;
    let error = rig.status(2).error.expect("why");
    assert_eq!(error.class, "CORRUPT", "{error:?}");
    if rig.model.modal().is_some() {
        rig.close();
    }

    let asked_a = asked(&server, "/cdn/aaa").await;
    rig.invoke(&invocation("game.verify_fix", 1));
    let card = rig.card().await;
    assert!(card.contains(", again"), "{card}");
    assert!(
        card.contains("bbb") || card.contains("Setup · part 2"),
        "{card}"
    );
    assert_eq!(
        std::fs::read(&damaged).expect("the file"),
        vec![0u8; SIZE],
        "a plan changes nothing"
    );
    rig.confirm();
    rig.until("the repair", |m| m.jobs().ids().count() == 4)
        .await;
    rig.job_is(3, JobState::Done).await;
    assert_complete(&rig.scratch.game(1), "bbb");
    assert_eq!(
        asked(&server, "/cdn/aaa").await,
        asked_a,
        "only the damaged one"
    );
    // What was found no longer holds.
    let said = rig.refused("game.verify_fix", 1).await;
    assert!(said.starts_with("Verify the files first"), "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_waits_for_the_download_and_can_be_cancelled() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_is(0, JobState::Done).await;
    // Something else holds the game.
    let mut held = rig.downloads.lease(1);
    held.turn().await;
    rig.invoke(&invocation("game.verify", 1));
    rig.until("the check", |m| m.jobs().ids().count() == 2)
        .await;
    assert_eq!(rig.status(1).state, JobState::Queued);
    let said = rig.refused("game.verify", 1).await;
    assert!(said.starts_with("Already in the queue"), "{said}");
    rig.job("job.cancel", 1);
    rig.job_is(1, JobState::Cancelled).await;
    drop(held);
    // A check changes nothing, so it is simply run again.
    rig.job("job.resume", 1);
    rig.job_is(1, JobState::Done).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn removed_files_are_not_called_damaged_and_a_changed_one_voids_what_was_found() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_is(0, JobState::Done).await;
    let file = rig.scratch.game(1).join("aaa.bin");

    // Damaged and found so; then changed again, by whatever else.
    std::fs::write(&file, vec![0u8; SIZE]).expect("damage");
    rig.invoke(&invocation("game.verify", 1));
    rig.job_is(1, JobState::Failed).await;
    if rig.model.modal().is_some() {
        rig.close();
    }
    std::fs::write(&file, vec![0u8; SIZE + 1]).expect("another write");
    let said = rig.refused("game.verify_fix", 1).await;
    assert!(said.starts_with("Verify the files first"), "{said}");

    // Removed while the check waits for its turn: read at the turn, not at the press.
    let mut held = rig.downloads.lease(1);
    held.turn().await;
    rig.invoke(&invocation("game.verify", 1));
    rig.until("the check", |m| m.jobs().ids().count() == 3)
        .await;
    std::fs::remove_file(&file).expect("removed");
    drop(held);
    rig.job_is(2, JobState::Failed).await;
    let status = rig.status(2);
    let error = status.error.expect("why");
    assert_ne!(error.class, "CORRUPT", "{error:?}");
    assert!(error.message.contains("gone"), "{error:?}");
    assert!(status.steps[0].name.contains("not checked"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_repair_does_not_fetch_again_what_it_finished() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa", "bbb"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    serve(&server, "bbb", [Duration::ZERO; 3]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_is(0, JobState::Done).await;
    for name in ["aaa.bin", "bbb.bin"] {
        std::fs::write(rig.scratch.game(1).join(name), vec![0u8; SIZE]).expect("damage");
    }
    rig.invoke(&invocation("game.verify", 1));
    rig.job_is(1, JobState::Failed).await;
    if rig.model.modal().is_some() {
        rig.close();
    }
    // The last chunk of the second file hangs, once.
    Mock::given(path("/cdn/bbb"))
        .and(header("range", range(2).as_str()))
        .respond_with(chunk("bbb", 2).set_delay(NEVER))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    rig.invoke(&invocation("game.verify_fix", 1));
    rig.card().await;
    rig.confirm();
    rig.until("the repair", |m| m.jobs().ids().count() == 3)
        .await;
    rig.job_has(2, 2 * SIZE as u64 - 5).await;
    rig.job("job.pause", 2);
    rig.job_is(2, JobState::Paused).await;
    let first = asked(&server, "/cdn/aaa").await;
    rig.job("job.resume", 2);
    rig.job_is(2, JobState::Done).await;
    assert_eq!(asked(&server, "/cdn/aaa").await, first);
    assert_complete(&rig.scratch.game(1), "aaa");
    assert_complete(&rig.scratch.game(1), "bbb");
}

/// A sign-out waits for the queue: a download that has not started is held too.
#[tokio::test(flavor = "multi_thread")]
async fn signing_out_is_refused_while_a_download_is_queued() {
    let server = MockServer::start().await;
    for (id, name) in [(1, "aaa"), (2, "bbb"), (3, "ccc")] {
        product(&server, id, &[name], "1.0").await;
        serve(&server, name, [NEVER; 3]).await;
    }
    let mut rig = Rig::new(&server);
    // Two hold both slots, so the third waits.
    rig.start(2).await;
    rig.start(3).await;
    rig.start(1).await;
    rig.job_is(2, JobState::Queued).await;
    let spec = actions::action("account.sign_out").expect("an action");
    rig.invoke(&Invocation::new(spec).arg("purge_state", Value::Bool(false)));
    assert_eq!(rig.error().await.title, "Finish or cancel the queue first");
    // Still queued: the refusal changed nothing.
    assert_eq!(rig.status(2).state, JobState::Queued);
    rig.downloads.shutdown().await;
}

/// The refusal is made again when the card is agreed to: a job that appeared in between
/// stops the sign-out, whatever the card said.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_that_appears_after_the_card_stops_the_sign_out() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    let mut rig = Rig::new(&server);
    let spec = actions::action("account.sign_out").expect("an action");
    rig.invoke(&Invocation::new(spec).arg("purge_state", Value::Bool(false)));
    assert!(rig.card().await.contains("The stored sign-in"));
    assert!(!rig.downloads.holds_jobs(), "none when it was planned");

    // A run that is still ending counts as held, as a job does.
    rig.downloads.going.send_modify(|n| *n += 1);
    assert!(rig.downloads.holds_jobs());
    rig.confirm();
    assert_eq!(rig.error().await.title, "Finish or cancel the queue first");
}

/// A record file nobody can read. `false` when this user reads it anyway (root).
fn unreadable_records() -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let path = gogo::state::State::path();
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
    std::fs::write(&path, "{}").expect("a records file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("a mode");
    let unreadable = std::fs::read(&path).is_err();
    if !unreadable {
        eprintln!("SKIPPED: this user reads a mode 000 file (root)");
    }
    unreadable
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_made_while_the_records_cannot_be_read_says_so_and_asks_for_no_file() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    let mut rig = Rig::new(&server);
    // The first plan makes the download context, with records that read.
    assert_eq!(rig.ask(1), Outcome::Accepted);
    rig.card().await;
    rig.model.dismiss();

    let ctx = rig.downloads.context().await.expect("a context");
    ctx.state
        .lock()
        .expect("state lock")
        .installs
        .push(record());
    if !unreadable_records() {
        return;
    }
    assert_eq!(rig.ask(1), Outcome::Accepted);
    let error = rig.error().await;
    assert_eq!(&*error.title, "The download records could not be read");
    assert_eq!(
        error.retry.as_deref(),
        Some(&gogo_gui_model::Retry::new("library.refresh"))
    );
    assert!(!rig.scratch.downloads().exists(), "and creates nothing");
    assert_eq!(downloads_asked(&server).await, 0);
    assert_eq!(
        ctx.state.lock().expect("state lock").installs.len(),
        1,
        "a plan keeps the records held"
    );
}

fn record() -> gogo::state::records::InstallRecord {
    gogo::state::records::InstallRecord {
        product_id: 7,
        dlc_id: None,
        product_title: None,
        file_id: "f".into(),
        entry_id: "f".into(),
        kind: "installer".into(),
        version: None,
        build_id: None,
        checksum_ts: None,
        size: 1,
        path: "Game 7/f.bin".into(),
        installed_at: "2026-10-09T00:00:00Z".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn forgetting_records_that_cannot_be_read_clears_what_is_held_and_writes_nothing() {
    let server = MockServer::start().await;
    let rig = Rig::new(&server);
    let ctx = rig.downloads.context().await.expect("a context");
    ctx.state
        .lock()
        .expect("state lock")
        .installs
        .push(record());
    if !unreadable_records() {
        return;
    }
    let error = rig.downloads.forget_records().expect_err("it can't read");
    assert_eq!(&*error.title, "The download records could not be read");
    // The purged account's records are not kept to be written back.
    assert!(ctx.state.lock().expect("state lock").installs.is_empty());
    // The file is as it was, never rewritten.
    use std::os::unix::fs::PermissionsExt as _;
    let path = gogo::state::State::path();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("a mode");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "{}");
}

#[tokio::test(flavor = "multi_thread")]
async fn forgetting_records_that_can_be_read_replaces_what_is_held() {
    let server = MockServer::start().await;
    let rig = Rig::new(&server);
    let ctx = rig.downloads.context().await.expect("a context");
    ctx.state
        .lock()
        .expect("state lock")
        .installs
        .push(record());
    rig.downloads.forget_records().expect("it reads");
    assert!(ctx.state.lock().expect("state lock").installs.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repair_plan_made_while_the_records_cannot_be_read_says_so() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa", "bbb"], "1.0").await;
    serve(&server, "aaa", [Duration::ZERO; 3]).await;
    serve(&server, "bbb", [Duration::ZERO; 3]).await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_is(0, JobState::Done).await;
    std::fs::write(rig.scratch.game(1).join("bbb.bin"), vec![0u8; SIZE]).expect("damage");
    rig.invoke(&invocation("game.verify", 1));
    rig.job_is(1, JobState::Failed).await;
    if rig.model.modal().is_some() {
        rig.close();
    }
    let ctx = rig.downloads.context().await.expect("a context");
    let held = ctx.state.lock().expect("state lock").installs.len();
    let path = gogo::state::State::path();
    let before = std::fs::read(&path).expect("the records");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("a mode");
    if std::fs::read(&path).is_ok() {
        eprintln!("SKIPPED: this user reads a mode 000 file (root)");
        return;
    }
    let asked_before = downloads_asked(&server).await;
    rig.invoke(&invocation("game.verify_fix", 1));
    let error = rig.error().await;
    assert_eq!(&*error.title, "The download records could not be read");
    assert_eq!(downloads_asked(&server).await, asked_before);
    assert_eq!(ctx.state.lock().expect("state lock").installs.len(), held);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("a mode");
    assert_eq!(std::fs::read(&path).expect("the records"), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_whose_records_cannot_be_saved_is_done_with_a_warning() {
    let server = MockServer::start().await;
    product(&server, 1, &["aaa"], "1.0").await;
    // The last chunk is slow: the records go bad before it arrives.
    serve(
        &server,
        "aaa",
        [Duration::ZERO, Duration::ZERO, Duration::from_millis(1500)],
    )
    .await;
    let mut rig = Rig::new(&server);
    rig.start(1).await;
    rig.job_has(0, 10).await;
    // The records go bad while it runs: nothing may write over them.
    let records = gogo::state::State::path();
    std::fs::create_dir_all(records.parent().unwrap()).unwrap();
    std::fs::write(&records, "{not json").unwrap();
    rig.job_is(0, JobState::Done).await;

    assert_complete(&rig.scratch.game(1), "aaa");
    assert_eq!(std::fs::read_to_string(&records).unwrap(), "{not json");
    let done = rig.status(0);
    let last = done.steps.last().expect("a step");
    assert_eq!(last.state, gogo_gui_model::StepState::Failed);
    assert!(last.name.contains("could not be saved"), "{}", last.name);
}
