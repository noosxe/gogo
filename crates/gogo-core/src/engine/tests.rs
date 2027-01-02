//! Engine integration tests (wiremock CDN + static-token session) — the `08` §3
//! scenarios: happy path, resume, corrupt-chunk retry, persistent corruption,
//! `available="false"` skip, adoption, disk preflight.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::app::AppContext;
use crate::auth::TokenProvider;
use crate::config::Config;
use crate::engine::task::{FileTask, Kind, Status};
use crate::engine::{FreeSpace, execute};
use crate::gog::error::AuthError;

pub(super) struct StaticToken;
#[async_trait::async_trait]
impl TokenProvider for StaticToken {
    async fn bearer(&self) -> Result<String, AuthError> {
        Ok("test-token".into())
    }
    fn user_id(&self) -> Option<u64> {
        Some(1)
    }
}

pub(super) struct TinySpace(pub(super) u64);
impl FreeSpace for TinySpace {
    fn available_bytes(&self, _path: &std::path::Path) -> std::io::Result<u64> {
        Ok(self.0)
    }
}

pub(super) fn md5_hex(data: &[u8]) -> String {
    use md5::Digest;
    crate::fmt::md5_hex(md5::Md5::new_with_prefix(data))
}

pub(super) async fn test_ctx(root: &std::path::Path) -> Arc<AppContext> {
    let mut cfg = Config::default();
    cfg.download.dir = Some(root.to_string_lossy().into_owned());
    cfg.download.workers = 2;
    cfg.network.retries = 2;
    Arc::new(AppContext {
        cfg,
        http: crate::gog::http().unwrap(),
        session: Some(Arc::new(StaticToken)),
        state: Mutex::new(crate::state::State::default()),
        limiter: Arc::new(crate::engine::limiter::GlobalLimiter::unlimited()),
        events: crate::engine::events::channel().0,
        cancel: tokio_util::sync::CancellationToken::new(),
        disk_check: false,
        free_space: Arc::new(TinySpace(u64::MAX)),
    })
}

pub(super) fn task_for(downlink_url: String, size: u64) -> FileTask {
    let entry_json = format!(
        r#"{{"id":"en1installer0","os":"windows","language":"en","name":"N",
            "version":"1.0","total_size":{size},
            "files":[{{"id":"en1installer0","size":{size},"downlink":"{downlink_url}"}}]}}"#
    );
    let entry: crate::gog::catalog::InstallerEntry = serde_json::from_str(&entry_json).unwrap();
    let file = entry.files[0].clone();
    FileTask {
        id: uuid::Uuid::new_v4(),
        product_id: 1,
        dlc_id: None,
        product_title: Some("Game".into()),
        kind: Kind::Installer,
        entry,
        file,
        dir: PathBuf::new(),
        save_name: None,
        status: Status::New,
        total_size: size,
        url: None,
        checksum: None,
    }
}

pub(super) fn checksum_xml(name: &str, chunks: &[(&str, u64, u64)]) -> String {
    let body = chunks
        .iter()
        .map(|(md5, from, to)| {
            format!(
                r#"<chunk id="{0}" from="{from}" to="{to}" method="md5">{md5}</chunk>"#,
                chunks.iter().position(|c| c.0 == *md5).unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join("\n ");
    let total = chunks.last().map(|c| c.2 + 1).unwrap_or(0);
    format!(
        r#"<file name="{name}" available="1" chunks="{}" total_size="{total}">
	{body}
</file>"#,
        chunks.len()
    )
}

/// Isolates GOGO_HOME per test (state.json, caches) under the shared env mutex —
/// engine tests must never touch the user's real state/cache dirs.
pub(super) struct TestEnv {
    _guard: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
}

impl TestEnv {
    pub(super) fn new() -> Self {
        let guard = crate::test_util::env_lock();
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: env mutation under the shared env mutex (see test_util).
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
        Self {
            _guard: guard,
            _dir: dir,
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        // SAFETY: same mutex.
        unsafe { std::env::remove_var("GOGO_HOME") };
    }
}

/// Wiremock responder with per-call bodies (corrupt-then-good, always-corrupt).
struct Sequence {
    bodies: Mutex<Vec<Vec<u8>>>,
}
impl wiremock::Respond for Sequence {
    fn respond(&self, _request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let mut bodies = self.bodies.lock().unwrap();
        let body = bodies
            .first()
            .cloned()
            .unwrap_or_else(|| bodies.last().cloned().unwrap_or_default());
        if bodies.len() > 1 {
            bodies.remove(0);
        }
        wiremock::ResponseTemplate::new(206).set_body_bytes(body)
    }
}

use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn mount_downlink_and_checksum(server: &MockServer, cdn_url: &str, xml: &str) {
    Mock::given(method("GET"))
        .and(path("/downlink"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "downlink": cdn_url,
            "checksum": format!("{}/checksum.xml", server.uri()),
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/checksum.xml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml))
        .mount(server)
        .await;
}

/// Requests that hit the CDN path, optionally filtered by Range header substring.
async fn cdn_hits(server: &wiremock::MockServer, range: Option<&str>) -> usize {
    server
        .received_requests()
        .await
        .map(|reqs| {
            reqs.iter()
                .filter(|r| {
                    r.url.path() == "/cdn"
                        && range.is_none_or(|want| {
                            r.headers
                                .get("range")
                                .and_then(|v| v.to_str().ok())
                                .is_some_and(|v| v.contains(want))
                        })
                })
                .count()
        })
        .unwrap_or(0)
}

#[tokio::test]
async fn happy_path_downloads_verifies_and_records() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;

    let part0 = b"hello".to_vec();
    let part1 = b"world".to_vec();
    let xml = checksum_xml(
        "setup_game_(1).exe",
        &[
            (md5_hex(&part0).as_str(), 0, 4),
            (md5_hex(&part1).as_str(), 5, 9),
        ],
    );
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml).await;

    Mock::given(method("GET"))
        .and(path("/cdn"))
        .and(header("Range", "bytes=0-4"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(part0.clone()))
        .expect(1..)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/cdn"))
        .and(header("Range", "bytes=5-9"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(part1.clone()))
        .expect(1..)
        .mount(&server)
        .await;

    let mut task = task_for(format!("{}/downlink", server.uri()), 10);
    task.dir = root.path().to_path_buf();
    let summary = execute(&ctx, vec![task.clone()]).await;

    assert_eq!(summary.ok, 1);
    assert_eq!(summary.failed, 0);
    let dest = root.path().join("setup_game_(1).exe");
    assert_eq!(std::fs::read(&dest).unwrap(), b"helloworld");
    assert!(!crate::engine::sidecar::part_path(&dest).exists());
    assert!(!crate::engine::sidecar::plan_path(&dest).exists());
    let state = ctx.state.lock().unwrap();
    assert_eq!(state.installs.len(), 1);
    assert_eq!(state.installs[0].file_id, "en1installer0");
    assert_eq!(state.installs[0].build_id.as_deref(), Some("1"));
}

/// A build takes the installer that was downloaded last: an update leaves that as it was,
/// with each file's record, and a download makes it that one.
#[tokio::test]
async fn an_update_keeps_the_time_of_the_download() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;
    let xml = checksum_xml("x.bin", &[(md5_hex(b"hello").as_str(), 0, 4)]);
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml).await;
    Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"hello".to_vec()))
        .mount(&server)
        .await;
    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.dir = root.path().to_path_buf();
    assert_eq!(execute(&ctx, vec![task.clone()]).await.ok, 1);
    let then = "2026-01-01T00:00:00Z";
    let old = |s: &mut crate::state::State| {
        s.installs[0].installed_at = then.into();
        s.installs[0].version = Some("0.9".into());
    };
    ctx.state.lock().unwrap().update(old).unwrap();
    task.status = Status::Outdated;
    assert_eq!(super::update::execute(&ctx, vec![task.clone()]).await.ok, 1);
    let saved = || crate::state::State::load().unwrap().installs[0].clone();
    assert_eq!(saved().installed_at, then);
    assert_eq!(saved().version.as_deref(), Some("1.0"));
    assert_eq!(execute(&ctx, vec![task]).await.ok, 1);
    assert_ne!(saved().installed_at, then);
}

#[tokio::test]
async fn resume_skips_completed_chunks() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;

    let part0 = b"hello".to_vec();
    let part1 = b"world".to_vec();
    let xml = checksum_xml(
        "setup_game_(1).exe",
        &[
            (md5_hex(&part0).as_str(), 0, 4),
            (md5_hex(&part1).as_str(), 5, 9),
        ],
    );
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml).await;

    // Chunk 0 already on disk (bitmap + bytes) — must never be re-fetched.
    Mock::given(method("GET"))
        .and(path("/cdn"))
        .and(header("Range", "bytes=0-4"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(part0.clone()))
        .expect(0)
        .mount(&server)
        .await;
    let _cdn1 = Mock::given(method("GET"))
        .and(path("/cdn"))
        .and(header("Range", "bytes=5-9"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(part1.clone()))
        .named("chunk1")
        .mount_as_scoped(&server)
        .await;

    // Seed the sidecar state exactly as the worker would have left it.
    let dest = root.path().join("setup_game_(1).exe");
    let doc = crate::gog::checksum::parse(&xml).unwrap();
    let plan = crate::engine::sidecar::PlanDoc::from_checksum(1, None, "en1installer0", &doc);
    crate::engine::sidecar::save_plan(&dest, &plan).unwrap();
    let mut bits = crate::engine::sidecar::load_bitmap(&dest, 2);
    crate::engine::sidecar::mark_done(&mut bits, 0);
    crate::engine::sidecar::save_bitmap(&dest, &bits).unwrap();
    let mut part_file = std::fs::File::create(crate::engine::sidecar::part_path(&dest)).unwrap();
    use std::io::Write;
    part_file.write_all(b"hello").unwrap();
    part_file.set_len(10).unwrap(); // sized before any chunk is marked done
    drop(part_file);

    let mut task = task_for(format!("{}/downlink", server.uri()), 10);
    task.dir = root.path().to_path_buf();
    task.status = Status::Resumable;
    let summary = execute(&ctx, vec![task]).await;

    assert_eq!(summary.ok, 1);
    assert_eq!(std::fs::read(&dest).unwrap(), b"helloworld");
    assert_eq!(
        cdn_hits(&server, Some("0-4")).await,
        0,
        "completed chunk never refetched"
    );
    assert!(cdn_hits(&server, Some("5-9")).await >= 1);
}

#[tokio::test]
async fn corrupt_chunk_retries_then_succeeds() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;

    let good0 = b"hello".to_vec();
    let xml = checksum_xml("x.bin", &[(md5_hex(&good0).as_str(), 0, 4)]);
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml).await;

    // First GET corrupt, second GET good — one retry, fresh Range each time (04 §4).
    Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(Sequence {
            bodies: Mutex::new(vec![b"XXXXX".to_vec(), good0.clone()]),
        })
        .expect(2)
        .mount(&server)
        .await;

    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.dir = root.path().to_path_buf();
    let summary = execute(&ctx, vec![task]).await;
    assert_eq!(summary.ok, 1);
    assert_eq!(std::fs::read(root.path().join("x.bin")).unwrap(), b"hello");
}

/// B3/C5: a CDN link that stops working mid-file (403 expired, 404 revoked) is
/// re-resolved, and the download goes on from the fresh link.
///
/// With one worker, chunk 0 is done before chunk 1 meets the dead link. With two,
/// chunk 0 is still in flight then, so its worker is stopped by the failing one.
async fn link_dies_mid_file_then_reresolves(status: u16, workers: u32) {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let mut ctx = test_ctx(root.path()).await;
    Arc::get_mut(&mut ctx).unwrap().cfg.download.workers = workers;
    let server = MockServer::start().await;
    let xml = checksum_xml(
        "x.bin",
        &[
            (md5_hex(b"hello").as_str(), 0, 4),
            (md5_hex(b"world").as_str(), 5, 9),
        ],
    );

    // First resolve → the link that will die; every later one → a fresh link.
    for (cdn, times) in [("old", 1), ("new", u64::MAX)] {
        Mock::given(method("GET"))
            .and(path("/downlink"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "downlink": format!("{}/{cdn}", server.uri()),
                "checksum": format!("{}/checksum.xml", server.uri()),
            })))
            .up_to_n_times(times)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/checksum.xml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/old"))
        .and(header("Range", "bytes=0-4"))
        .respond_with(
            ResponseTemplate::new(206)
                .set_body_bytes(b"hello".to_vec())
                // Two workers: still unanswered when the other chunk fails, on a
                // slow runner too.
                .set_delay(std::time::Duration::from_secs(if workers > 1 {
                    2
                } else {
                    0
                })),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/old"))
        .and(header("Range", "bytes=5-9"))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    // Only asked for when the dead link stopped chunk 0 before it was done.
    Mock::given(method("GET"))
        .and(path("/new"))
        .and(header("Range", "bytes=0-4"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"hello".to_vec()))
        .expect(u64::from(workers > 1))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/new"))
        .and(header("Range", "bytes=5-9"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"world".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let mut task = task_for(format!("{}/downlink", server.uri()), 10);
    task.dir = root.path().to_path_buf();
    let summary = execute(&ctx, vec![task]).await;

    assert_eq!((summary.ok, summary.failed), (1, 0), "{summary:?}");
    assert_eq!(
        std::fs::read(root.path().join("x.bin")).unwrap(),
        b"helloworld"
    );
}

#[tokio::test]
async fn expired_link_mid_file_reresolves_and_finishes() {
    link_dies_mid_file_then_reresolves(403, 1).await;
}

#[tokio::test]
async fn gone_link_mid_file_reresolves_and_finishes() {
    link_dies_mid_file_then_reresolves(404, 1).await;
}

#[tokio::test]
async fn expired_link_with_a_sibling_chunk_in_flight_reresolves() {
    link_dies_mid_file_then_reresolves(403, 2).await;
}

#[tokio::test]
async fn gone_link_with_a_sibling_chunk_in_flight_reresolves() {
    link_dies_mid_file_then_reresolves(404, 2).await;
}

#[tokio::test]
async fn persistent_corruption_fails_class_5_and_keeps_sidecars() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;

    let good0 = b"hello".to_vec();
    let xml = checksum_xml("x.bin", &[(md5_hex(&good0).as_str(), 0, 4)]);
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml).await;

    Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"XXXXX".to_vec()))
        .mount(&server)
        .await;

    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.dir = root.path().to_path_buf();
    let summary = execute(&ctx, vec![task]).await;

    assert_eq!(summary.failed, 1);
    assert_eq!(summary.worst_exit_class, Some(5));
    let dest = root.path().join("x.bin");
    assert!(!dest.exists(), "final name never appears on failure");
    assert!(
        crate::engine::sidecar::part_path(&dest).exists(),
        ".part remains for resume"
    );
    assert!(crate::engine::sidecar::plan_path(&dest).exists());
    // No chunk ever verified → the bitmap was never written; that is correct
    // (done-bits record *verified* chunks only).
}

#[tokio::test]
async fn unavailable_doc_skips_with_reason() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;

    mount_downlink_and_checksum(
        &server,
        &format!("{}/cdn", server.uri()),
        r#"<file name="x.bin" available="false" notavailablemsg="Region blocked"/>"#,
    )
    .await;
    let _cdn = Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(ResponseTemplate::new(206))
        .expect(0)
        .mount_as_scoped(&server)
        .await;

    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.dir = root.path().to_path_buf();
    let summary = execute(&ctx, vec![task]).await;
    assert_eq!(summary.skipped, 1);
    assert_eq!(summary.ok, 0);
    assert_eq!(cdn_hits(&server, None).await, 0, "CDN never touched");
}

#[tokio::test]
async fn unrecorded_matching_file_is_adopted() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;

    let good0 = b"hello".to_vec();
    let xml = checksum_xml("x.bin", &[(md5_hex(&good0).as_str(), 0, 4)]);
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml).await;
    let _cdn = Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(ResponseTemplate::new(206))
        .expect(0)
        .mount_as_scoped(&server)
        .await;

    // A pre-existing, unrecorded, verifiable file (B4 adoption).
    std::fs::write(root.path().join("x.bin"), &good0).unwrap();

    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.dir = root.path().to_path_buf();
    task.status = Status::PendingAdoption;
    let summary = execute(&ctx, vec![task]).await;

    assert_eq!(summary.skipped, 1);
    assert_eq!(summary.ok, 0);
    assert_eq!(
        ctx.state.lock().unwrap().installs.len(),
        1,
        "adoption writes the record"
    );
    assert_eq!(cdn_hits(&server, None).await, 0, "CDN never touched");
}

#[tokio::test]
async fn a_record_that_cannot_be_saved_is_kept_in_memory_and_said_once() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;
    let good0 = b"hello".to_vec();
    let xml = checksum_xml("x.bin", &[(md5_hex(&good0).as_str(), 0, 4)]);
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml).await;
    std::fs::write(root.path().join("x.bin"), &good0).unwrap();

    // The records file is there and is not JSON: nothing may write over it.
    std::fs::create_dir_all(crate::state::State::path().parent().unwrap()).unwrap();
    std::fs::write(crate::state::State::path(), "{not json").unwrap();
    let mut events = ctx.events.subscribe();

    // Two files of one run are refused: still said once.
    let tasks: Vec<_> = [1, 2]
        .into_iter()
        .map(|product_id| {
            let mut task = task_for(format!("{}/downlink", server.uri()), 5);
            task.product_id = product_id;
            task.dir = root.path().to_path_buf();
            task.status = Status::PendingAdoption;
            task
        })
        .collect();
    let summary = execute(&ctx, tasks).await;

    assert!(summary.records_unsaved);
    assert_eq!(summary.failed, 0, "the file is kept, the run did not fail");
    assert_eq!(ctx.state.lock().unwrap().installs.len(), 2);
    assert_eq!(
        std::fs::read_to_string(crate::state::State::path()).unwrap(),
        "{not json"
    );
    let warned = |events: &mut tokio::sync::broadcast::Receiver<_>| {
        let mut warns = 0;
        while let Ok(event) = events.try_recv() {
            if matches!(event, crate::engine::events::ProgressEvent::Warn { ref message } if message.contains("could not be recorded"))
            {
                warns += 1;
            }
        }
        warns
    };
    assert_eq!(warned(&mut events), 1);

    // Another job, once the file is fixed: it saves, and says nothing.
    std::fs::remove_file(crate::state::State::path()).unwrap();
    let mut events = ctx.events.subscribe();
    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.product_id = 3;
    task.dir = root.path().to_path_buf();
    task.status = Status::PendingAdoption;
    let summary = execute(&ctx, vec![task]).await;
    assert!(!summary.records_unsaved);
    assert_eq!(warned(&mut events), 0);
    assert_eq!(ctx.state.lock().unwrap().unsaved(), None);
}

#[tokio::test]
async fn disk_preflight_fails_class_6_nothing_written() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let mut ctx = AppContext {
        cfg: Config::default(),
        http: crate::gog::http().unwrap(),
        session: Some(Arc::new(StaticToken)),
        state: Mutex::new(crate::state::State::default()),
        limiter: Arc::new(crate::engine::limiter::GlobalLimiter::unlimited()),
        events: crate::engine::events::channel().0,
        cancel: tokio_util::sync::CancellationToken::new(),
        disk_check: true,
        free_space: Arc::new(TinySpace(10)),
    };
    ctx.cfg.download.dir = Some(root.path().to_string_lossy().into_owned());
    let ctx = Arc::new(ctx);

    let task = task_for("http://unused".into(), 1000);
    let summary = execute(&ctx, vec![task]).await;
    assert_eq!(summary.worst_exit_class, Some(6));
    assert_eq!(summary.ok + summary.failed + summary.skipped, 0);
    assert!(root.path().read_dir().unwrap().next().is_none());
}

#[tokio::test]
async fn present_task_counts_as_skipped_without_calls() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let mut task = task_for("http://unused".into(), 5);
    task.status = Status::Present;
    let summary = execute(&ctx, vec![task]).await;
    assert_eq!(summary.skipped, 1);
    assert!(root.path().read_dir().unwrap().next().is_none());
}

#[test]
fn strict_outdated_doc_timestamp_primary_then_build() {
    use crate::engine::strict_outdated_doc;
    use crate::gog::checksum::ChecksumDoc;
    use crate::state::records::InstallRecord;

    let rec: InstallRecord = serde_json::from_value(serde_json::json!({
        "product_id": 1, "dlc_id": null, "file_id": "f", "entry_id": "en1installer0",
        "kind": "installer", "version": "1.0", "size": 10, "path": "Game/f",
        "build_id": "7", "checksum_ts": 100, "installed_at": "2026-10-10T00:00:00Z"
    }))
    .unwrap();
    let same = ChecksumDoc {
        timestamp: Some(100),
        name: "setup_g_(7).exe".into(),
        ..Default::default()
    };
    assert!(!strict_outdated_doc(&rec, &same));

    let ts_drift = ChecksumDoc {
        timestamp: Some(101),
        name: "setup_g_(7).exe".into(),
        ..Default::default()
    };
    assert!(strict_outdated_doc(&rec, &ts_drift), "timestamp is primary");

    let build_drift = ChecksumDoc {
        timestamp: Some(100),
        name: "setup_g_(8).exe".into(),
        ..Default::default()
    };
    assert!(strict_outdated_doc(&rec, &build_drift));

    let legacy = ChecksumDoc {
        timestamp: Some(999),
        name: "no_build.exe".into(),
        ..Default::default()
    };
    // ts absent in record: only build compared — unparseable build never flags.
    let mut legacy_rec = rec.clone();
    legacy_rec.checksum_ts = None;
    legacy_rec.build_id = None;
    assert!(!strict_outdated_doc(&legacy_rec, &legacy));
}

#[tokio::test]
async fn force_redownloads_instead_of_present_skip() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let task = task_for("http://unused".into(), 5);

    // Record + on-disk file with matching size → Present without force.
    let dest = root.path().join("Game").join("f");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, vec![0u8; 5]).unwrap();
    {
        let mut state = ctx.state.lock().unwrap();
        state.installs.push(crate::state::records::InstallRecord {
            product_id: task.product_id,
            product_title: Some("Game".into()),
            file_id: task.file.id.clone(),
            entry_id: task.entry.id.clone(),
            kind: "installer".into(),
            version: task.entry.version.clone(),
            size: 5,
            path: "Game/f".into(),
            dlc_id: None,
            build_id: None,
            checksum_ts: None,
            installed_at: "2026-10-10T00:00:00Z".into(),
        });
    }
    let root_path = root.path().to_path_buf();
    assert!(matches!(
        crate::engine::classify(&task, &ctx.state, &root_path, false),
        Status::Present
    ));
    // --force bypasses ONLY the present skip (04 §5): fresh New task, never an
    // adoption of the very file being forced.
    assert!(matches!(
        crate::engine::classify(&task, &ctx.state, &root_path, true),
        Status::New
    ));
}

/// Run one download whose downlink resolves to `cdn` (which fails), with no
/// retries; returns every progress event (for the redaction tests, design 07 §4).
pub(crate) async fn failing_cdn_download(cdn: &str) -> Vec<crate::engine::events::ProgressEvent> {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let mut ctx = test_ctx(root.path()).await;
    Arc::get_mut(&mut ctx).unwrap().cfg.network.retries = 0;
    let server = MockServer::start().await;
    let xml = checksum_xml("x.bin", &[(md5_hex(b"hello").as_str(), 0, 4)]);
    mount_downlink_and_checksum(&server, cdn, &xml).await;
    let mut rx = ctx.events.subscribe();
    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.dir = root.path().to_path_buf();
    let summary = execute(&ctx, vec![task]).await;
    assert_eq!(summary.failed, 1);
    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() {
        events.push(e);
    }
    events
}

/// Serve `parts` as the chunks of one file, replacing whatever was mounted. A
/// `broken` chunk index answers 400, which fails the file at once.
async fn mount_file(server: &MockServer, parts: &[&str], broken: Option<usize>) {
    server.reset().await;
    let digests: Vec<String> = parts.iter().map(|p| md5_hex(p.as_bytes())).collect();
    let mut chunks = Vec::new();
    let mut from = 0;
    for (index, part) in parts.iter().enumerate() {
        let to = from + part.len() as u64 - 1;
        chunks.push((digests[index].as_str(), from, to));
        let response = if broken == Some(index) {
            ResponseTemplate::new(400)
        } else {
            ResponseTemplate::new(206).set_body_bytes(part.as_bytes())
        };
        Mock::given(method("GET"))
            .and(path("/cdn"))
            .and(header("Range", format!("bytes={from}-{to}").as_str()))
            .respond_with(response)
            .mount(server)
            .await;
        from = to + 1;
    }
    let xml = checksum_xml("setup_game_(1).exe", &chunks);
    mount_downlink_and_checksum(server, &format!("{}/cdn", server.uri()), &xml).await;
}

/// The `Range` headers the CDN got, sorted.
async fn cdn_ranges(server: &MockServer) -> Vec<String> {
    let requests = server.received_requests().await.unwrap();
    let mut ranges: Vec<String> = requests
        .iter()
        .filter(|r| r.url.path() == "/cdn")
        .map(|r| r.headers["range"].to_str().unwrap().to_owned())
        .collect();
    ranges.sort();
    ranges
}

struct Resumed {
    content: String,
    ranges: Vec<String>,
    warnings: Vec<String>,
}

/// Download `old` until its second chunk fails, apply `damage` to the leftovers,
/// then download again with `new` on the server.
async fn resume_with(old: &[&str], new: &[&str], damage: impl FnOnce(&std::path::Path)) -> Resumed {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let mut ctx = test_ctx(root.path()).await;
    // One worker: the first chunk is done before the second one fails.
    Arc::get_mut(&mut ctx).unwrap().cfg.download.workers = 1;
    let server = MockServer::start().await;
    let dest = root.path().join("setup_game_(1).exe");
    let run = |parts: &[&str]| {
        let size = parts.concat().len() as u64;
        let mut task = task_for(format!("{}/downlink", server.uri()), size);
        task.dir = root.path().to_path_buf();
        execute(&ctx, vec![task])
    };

    mount_file(&server, old, Some(1)).await;
    assert_eq!(run(old).await.failed, 1);
    let bits = crate::engine::sidecar::load_bitmap(&dest, old.len());
    assert_eq!(bits, [0b1], "a partial download with its first chunk done");
    damage(&dest);

    mount_file(&server, new, None).await;
    let mut events = ctx.events.subscribe();
    assert_eq!(run(new).await.ok, 1);
    let mut warnings = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let crate::engine::events::ProgressEvent::Warn { message } = event {
            warnings.push(message);
        }
    }
    Resumed {
        content: std::fs::read_to_string(&dest).unwrap(),
        ranges: cdn_ranges(&server).await,
        warnings,
    }
}

fn assert_started_over(got: &Resumed, new: &[&str], why: &str) {
    assert_eq!(
        md5_hex(got.content.as_bytes()),
        md5_hex(new.concat().as_bytes()),
        "got {:?}",
        got.content
    );
    assert_eq!(got.ranges.len(), new.len(), "{:?}", got.ranges);
    assert!(
        got.warnings.iter().any(|w| w.contains(why)),
        "{:?}",
        got.warnings
    );
}

#[tokio::test]
async fn resume_of_a_file_with_a_new_layout_starts_over() {
    let new = ["abc", "defghij"];
    let got = resume_with(&["hello", "world"], &new, |_| {}).await;
    assert_started_over(&got, &new, "remote file changed");
}

#[tokio::test]
async fn resume_of_a_file_with_new_chunk_md5s_starts_over() {
    let new = ["HELLO", "WORLD"];
    let got = resume_with(&["hello", "world"], &new, |_| {}).await;
    assert_started_over(&got, &new, "remote file changed");
}

#[tokio::test]
async fn resume_of_a_file_that_got_shorter_starts_over() {
    let new = ["hi", "yo"];
    let got = resume_with(&["hello", "world"], &new, |_| {}).await;
    assert_started_over(&got, &new, "remote file changed");
}

#[tokio::test]
async fn done_bits_without_a_plan_are_dropped() {
    let new = ["HELLO", "WORLD"];
    let got = resume_with(&["hello", "world"], &new, |dest| {
        std::fs::remove_file(crate::engine::sidecar::plan_path(dest)).unwrap();
    })
    .await;
    assert_started_over(&got, &new, "resume plan missing or unreadable");
}

#[tokio::test]
async fn done_bits_with_an_unreadable_plan_are_dropped() {
    let new = ["HELLO", "WORLD"];
    let got = resume_with(&["hello", "world"], &new, |dest| {
        std::fs::write(crate::engine::sidecar::plan_path(dest), "{broken").unwrap();
    })
    .await;
    assert_started_over(&got, &new, "resume plan missing or unreadable");
}

#[tokio::test]
async fn resume_of_an_unchanged_file_fetches_only_what_is_missing() {
    let parts = ["hello", "world"];
    let got = resume_with(&parts, &parts, |_| {}).await;
    assert_eq!(got.content, "helloworld");
    assert_eq!(got.ranges, ["bytes=5-9"]);
    assert!(got.warnings.is_empty(), "{:?}", got.warnings);
}

#[tokio::test]
async fn a_done_bit_of_a_file_without_chunk_rows_is_dropped() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;
    let xml = |content: &str| {
        format!(
            r#"<file name="extra.zip" md5="{}" total_size="{}"/>"#,
            md5_hex(content.as_bytes()),
            content.len()
        )
    };
    mount_downlink_and_checksum(&server, &format!("{}/cdn", server.uri()), &xml("world")).await;
    Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"world"))
        .mount(&server)
        .await;

    // Downloaded in full but not yet renamed, then replaced by one the same size.
    let dest = root.path().join("extra.zip");
    let doc = crate::gog::checksum::parse(&xml("hello")).unwrap();
    let plan = crate::engine::sidecar::PlanDoc::from_checksum(1, None, "en1installer0", &doc);
    crate::engine::sidecar::save_plan(&dest, &plan).unwrap();
    crate::engine::sidecar::save_bitmap(&dest, &[1]).unwrap();
    std::fs::write(crate::engine::sidecar::part_path(&dest), "hello").unwrap();

    let mut task = task_for(format!("{}/downlink", server.uri()), 5);
    task.dir = root.path().to_path_buf();
    assert_eq!(execute(&ctx, vec![task]).await.ok, 1);
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "world");
}

#[test]
fn a_part_renamed_away_is_no_longer_the_locked_file() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("x.part");
    let handle = std::fs::File::create(&part).unwrap();
    assert!(crate::engine::still_at(&handle, &part));
    // Another run finished the file between the open and the lock.
    std::fs::rename(&part, dir.path().join("x")).unwrap();
    assert!(!crate::engine::still_at(&handle, &part));
    // And a third one has started on it again.
    std::fs::File::create(&part).unwrap();
    assert!(!crate::engine::still_at(&handle, &part));
}

#[tokio::test]
async fn done_bits_without_a_part_file_are_dropped() {
    let parts = ["hello", "world"];
    let got = resume_with(&parts, &parts, |dest| {
        crate::engine::sidecar::save_bitmap(dest, &[0b11]).unwrap();
        std::fs::remove_file(crate::engine::sidecar::part_path(dest)).unwrap();
    })
    .await;
    assert_started_over(&got, &parts, "partial download is missing or incomplete");
}

#[tokio::test]
async fn done_bits_of_a_truncated_part_file_are_dropped() {
    let parts = ["hello", "world"];
    let got = resume_with(&parts, &parts, |dest| {
        let part = crate::engine::sidecar::part_path(dest);
        let file = std::fs::OpenOptions::new().write(true).open(part).unwrap();
        file.set_len(3).unwrap();
    })
    .await;
    assert_started_over(&got, &parts, "partial download is missing or incomplete");
}

#[tokio::test]
async fn sidecars_left_beside_a_finished_file_do_not_stand_in_for_it() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;
    mount_file(&server, &["hello", "world"], None).await;
    let dest = root.path().join("setup_game_(1).exe");
    let run = || {
        let mut task = task_for(format!("{}/downlink", server.uri()), 10);
        task.dir = root.path().to_path_buf();
        execute(&ctx, vec![task])
    };

    // A crash between the final rename and the removal of the sidecars.
    let xml = checksum_xml(
        "setup_game_(1).exe",
        &[(&md5_hex(b"hello"), 0, 4), (&md5_hex(b"world"), 5, 9)],
    );
    let doc = crate::gog::checksum::parse(&xml).unwrap();
    let plan = crate::engine::sidecar::PlanDoc::from_checksum(1, None, "en1installer0", &doc);
    crate::engine::sidecar::save_plan(&dest, &plan).unwrap();
    crate::engine::sidecar::save_bitmap(&dest, &[0b11]).unwrap();
    std::fs::write(&dest, "helloworld").unwrap();

    assert_eq!(run().await.skipped, 1, "the finished file is adopted");
    assert!(cdn_ranges(&server).await.is_empty());

    std::fs::remove_file(&dest).unwrap();
    assert_eq!(run().await.ok, 1);
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "helloworld");
    assert_eq!(cdn_ranges(&server).await, ["bytes=0-4", "bytes=5-9"]);
}

/// Leave `helloworld` half downloaded: the chunk at `done` verified, the other one
/// not yet fetched.
fn seed_half(server_dir: &std::path::Path, done: usize) -> PathBuf {
    let dest = server_dir.join("setup_game_(1).exe");
    let xml = checksum_xml(
        "setup_game_(1).exe",
        &[(&md5_hex(b"hello"), 0, 4), (&md5_hex(b"world"), 5, 9)],
    );
    let doc = crate::gog::checksum::parse(&xml).unwrap();
    let plan = crate::engine::sidecar::PlanDoc::from_checksum(1, None, "en1installer0", &doc);
    crate::engine::sidecar::save_plan(&dest, &plan).unwrap();
    crate::engine::sidecar::save_bitmap(&dest, &[1 << done]).unwrap();
    let mut bytes = [0u8; 10];
    bytes[done * 5..][..5].copy_from_slice(&b"helloworld"[done * 5..][..5]);
    std::fs::write(crate::engine::sidecar::part_path(&dest), bytes).unwrap();
    dest
}

#[tokio::test]
async fn an_overlong_response_does_not_overwrite_a_finished_chunk() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let ctx = test_ctx(root.path()).await;
    let server = MockServer::start().await;
    mount_file(&server, &["hello", "world"], None).await;
    // Ahead of the good answer, once: more than was asked for.
    Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(ResponseTemplate::new(206).set_body_bytes(b"helloXXXXX"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    let dest = seed_half(root.path(), 1);

    let mut task = task_for(format!("{}/downlink", server.uri()), 10);
    task.dir = root.path().to_path_buf();
    assert_eq!(execute(&ctx, vec![task]).await.ok, 1);
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "helloworld");
    assert_eq!(cdn_ranges(&server).await, ["bytes=0-4", "bytes=0-4"]);
}

#[tokio::test]
async fn a_whole_file_answer_is_not_written_into_a_later_chunk() {
    let _env = TestEnv::new();
    let root = tempfile::tempdir().unwrap();
    let mut ctx = test_ctx(root.path()).await;
    Arc::get_mut(&mut ctx).unwrap().cfg.network.retries = 0;
    let server = MockServer::start().await;
    mount_file(&server, &["hello", "world"], None).await;
    Mock::given(method("GET"))
        .and(path("/cdn"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"helloworld"))
        .with_priority(1)
        .mount(&server)
        .await;
    let dest = seed_half(root.path(), 0);

    let mut task = task_for(format!("{}/downlink", server.uri()), 10);
    task.dir = root.path().to_path_buf();
    assert_eq!(execute(&ctx, vec![task]).await.failed, 1);
    assert_eq!(
        std::fs::read(crate::engine::sidecar::part_path(&dest)).unwrap(),
        b"hello\0\0\0\0\0"
    );
}
