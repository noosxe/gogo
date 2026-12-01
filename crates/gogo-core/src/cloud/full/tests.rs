use std::fs;
use std::time::{Duration, UNIX_EPOCH};

use gog_warp::content_system::types::{Build, Manifest as BuildManifest};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::cloud::auth::ManifestSource;
use crate::cloud::record::SyncLock;
use crate::cloud::storage::{gzip, md5_hex};
use crate::cloud::testing::{
    FixedExchange, MainSession, NoManifests, SECRET, USER_ID, keep_manifest,
};

const CLIENT: &str = "11111111111111111";

const CONFIG: &str = r#"{"content":{"Windows":{"cloudStorage":{"enabled":true,
    "locations":[{"name":"saves","location":"<?DOCUMENTS?>/G"}]}}}}"#;

const OFF: &str = r#"{"content":{"Windows":{"cloudStorage":{"enabled":false}},
    "MacOS":{"cloudStorage":{"enabled":false}}}}"#;

const NOW: &str = "2026-12-01T10:15:00Z";
const STAMP: &str = "20261201T101500Z";

struct Fixture {
    _dir: tempfile::TempDir,
    base: PathBuf,
    game: Game,
    records: PathBuf,
    saves: PathBuf,
    server: MockServer,
    exchange: FixedExchange,
    session: MainSession,
    space: Space,
    cancel: CancellationToken,
    max_bytes: Option<u64>,
}

/// What the disk is said to have free; `None`: it can't be read.
struct Space(Option<u64>);

impl FreeSpace for Space {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
        self.0.ok_or_else(|| std::io::ErrorKind::Unsupported.into())
    }
}

async fn fixture() -> Fixture {
    fixture_with(Some(CONFIG)).await
}

/// A built game with one local save; the remote config answers `config`
/// (`None`: HTTP 500).
async fn fixture_with(config: Option<&str>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let root = base.join("games/5");
    let prefix = root.join("prefix");
    let saves = prefix.join("drive_c/users/steamuser/Documents/G");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("local.sav"), b"mine").unwrap();
    fs::create_dir_all(root.join("game")).unwrap();
    keep_manifest(&root, CLIENT);
    let server = MockServer::start().await;
    let answer = match config {
        Some(c) => ResponseTemplate::new(200).set_body_string(c),
        None => ResponseTemplate::new(500),
    };
    Mock::given(method("GET"))
        .and(path(format!("/components/galaxy_client/clients/{CLIENT}")))
        .respond_with(answer)
        .mount(&server)
        .await;
    Fixture {
        game: Game {
            gogid: "5".into(),
            layout: Layout {
                lane: Lane::Linux,
                prefix,
                game_files: root.join("game"),
            },
            root,
        },
        records: base.join("data/cloud-saves"),
        saves,
        server,
        exchange: FixedExchange::default(),
        session: MainSession::new(),
        space: Space(Some(1 << 40)),
        cancel: CancellationToken::new(),
        max_bytes: None,
        base,
        _dir: dir,
    }
}

impl Fixture {
    /// Serve a listing of `objects` (name → stored bytes) and the objects.
    async fn serve(&self, objects: &[(&str, Vec<u8>)]) {
        self.list(objects).await;
        for (n, b) in objects {
            self.object(n, ResponseTemplate::new(200).set_body_bytes(b.clone()))
                .await;
        }
    }

    async fn list(&self, objects: &[(&str, Vec<u8>)]) {
        let listing: Vec<serde_json::Value> = objects
            .iter()
            .map(|(n, b)| {
                serde_json::json!({
                    "name": n, "bytes": b.len(), "hash": md5_hex(b),
                    "last_modified": "2026-11-13T09:00:00.000000+00:00",
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(format!("/v1/{USER_ID}/{CLIENT}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(listing))
            .mount(&self.server)
            .await;
    }

    async fn object(&self, name: &str, answer: ResponseTemplate) {
        let p: String = name
            .split('/')
            .map(|s| s.replace(' ', "%20"))
            .collect::<Vec<_>>()
            .join("/");
        Mock::given(method("GET"))
            .and(path(format!("/v1/{USER_ID}/{CLIENT}/{p}")))
            .respond_with(answer)
            .mount(&self.server)
            .await;
    }

    async fn run_with<M: ManifestSource>(
        &self,
        game: &Game,
        manifests: M,
        dry_run: bool,
    ) -> Result<Report, CloudError> {
        let auth = CloudAuth::with_parts(&self.session, || Ok(()), manifests, &self.exchange);
        let storage =
            StorageClient::with_base(format!("{}/v1/", self.server.uri()).parse().unwrap())
                .unwrap();
        run(
            &Inputs {
                game,
                auth: &auth,
                storage: &storage,
                http: &reqwest::Client::new(),
                config_base: &self.server.uri(),
                cache_dir: &self.base.join("cache"),
                record_dir: &self.records,
                space: &self.space,
            },
            &Options {
                dry_run,
                now: NOW.parse().unwrap(),
                cancel: self.cancel.clone(),
                max_bytes: self.max_bytes,
            },
            &mut |_| {},
        )
        .await
    }

    async fn run(&self) -> Report {
        self.run_with(&self.game, NoManifests, false).await.unwrap()
    }

    fn backups(&self) -> PathBuf {
        self.records.join("full/5")
    }

    /// Nothing but GETs reached the server, and the game is as it was.
    async fn only_read(&self) {
        for r in self.server.received_requests().await.unwrap() {
            assert_eq!(r.method.as_str(), "GET", "{}", r.url);
        }
        let names: Vec<_> = fs::read_dir(&self.saves)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["local.sav"]);
        assert_eq!(fs::read(self.saves.join("local.sav")).unwrap(), b"mine");
        assert!(!self.records.join("5.toml").exists(), "no sync record");
    }
}

fn manifest(dir: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(dir.join(MANIFEST)).unwrap()).unwrap()
}

fn states(dir: &Path) -> Vec<(String, String)> {
    manifest(dir)["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["name"].as_str().unwrap().to_string(),
                f["state"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[tokio::test]
async fn saves_every_file_and_only_reads() {
    let f = fixture().await;
    let slot = gzip(b"slot one");
    let objects = [
        ("other/o.dat", gzip(b"other")),
        ("saves/Slot 1/sav.dat", slot.clone()),
        ("saves/gone.sav", gzip(b"")),
    ];
    f.list(&objects).await;
    f.object(
        "other/o.dat",
        ResponseTemplate::new(200).set_body_bytes(objects[0].1.clone()),
    )
    .await;
    f.object(
        "saves/Slot 1/sav.dat",
        ResponseTemplate::new(200)
            .insert_header(
                "x-object-meta-locallastmodified",
                "2024-02-11T03:49:20+00:00",
            )
            .set_body_bytes(slot),
    )
    .await;
    let r = f.run().await;
    assert_eq!(r.exit_code(), 0, "{r:?}");
    assert!(r.complete);
    assert_eq!((r.files, r.saved, r.deleted), (2, 2, 1));
    let dir = r.dir.clone().unwrap();
    assert_eq!(dir, f.backups().join(STAMP));
    assert_eq!(
        fs::read(dir.join("files/saves/Slot 1/sav.dat")).unwrap(),
        b"slot one"
    );
    // A location the config doesn't name is saved too.
    assert_eq!(fs::read(dir.join("files/other/o.dat")).unwrap(), b"other");
    assert!(!dir.join("files/saves/gone.sav").exists());
    let mtime = fs::metadata(dir.join("files/saves/Slot 1/sav.dat"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(mtime, UNIX_EPOCH + Duration::from_secs(1_707_623_360));
    assert_eq!(
        states(&dir),
        pairs(&[
            ("other/o.dat", "saved"),
            ("saves/Slot 1/sav.dat", "saved"),
            ("saves/gone.sav", "deleted"),
        ])
    );
    let m = manifest(&dir);
    assert_eq!(m["complete"], true);
    assert_eq!(m["files"][1]["modified"], "2024-02-11T03:49:20Z");
    assert_eq!(m["files"][1]["size"], 8);
    let text = fs::read_to_string(dir.join(MANIFEST)).unwrap();
    for secret in [SECRET, "made-up-game-token", CLIENT] {
        assert!(!text.contains(secret), "{text}");
    }
    f.only_read().await;

    // Another run in the same second keeps the first.
    let again = f.run().await;
    assert_eq!(again.dir.unwrap(), f.backups().join(format!("{STAMP}-2")));
    assert!(dir.join(MANIFEST).is_file());
}

#[tokio::test]
async fn a_dry_run_lists_and_writes_nothing() {
    let f = fixture().await;
    let body = gzip(b"one");
    f.serve(&[("saves/a", body.clone()), ("saves/b", gzip(b""))])
        .await;
    let r = f.run_with(&f.game, NoManifests, true).await.unwrap();
    assert_eq!((r.files, r.bytes, r.deleted), (1, body.len() as u64, 1));
    assert!(r.dir.is_none() && !r.complete);
    assert!(!f.records.exists(), "not even a lock");
    assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn an_empty_cloud_makes_no_folder() {
    // A container never uploaded to answers 404.
    let f = fixture().await;
    let r = f.run().await;
    assert_eq!((r.exit_code(), r.files, r.deleted), (0, 0, 0));
    assert!(r.complete && r.dir.is_none() && r.is_empty());
    assert!(!f.backups().exists());
}

#[tokio::test]
async fn deletion_markers_alone_are_still_recorded() {
    let f = fixture().await;
    f.serve(&[("saves/gone", gzip(b""))]).await;
    let r = f.run().await;
    assert_eq!((r.exit_code(), r.files, r.deleted), (0, 0, 1));
    assert!(r.complete && !r.is_empty());
    let dir = r.dir.unwrap();
    assert_eq!(dir, f.backups().join(STAMP));
    assert_eq!(states(&dir), pairs(&[("saves/gone", "deleted")]));
    assert!(!dir.join(FILES).exists());
}

#[tokio::test]
async fn a_config_without_cloud_saves_skips_the_listing() {
    let f = fixture_with(Some(OFF)).await;
    let r = f.run().await;
    assert!(r.no_cloud_saves && r.complete);
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_unavailable_config_still_lists() {
    let f = fixture_with(None).await;
    f.serve(&[("saves/a", gzip(b"one"))]).await;
    let r = f.run().await;
    assert_eq!((r.exit_code(), r.saved), (0, 1));
    assert!(
        r.warnings[0].contains("listing the cloud saves anyway"),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_bad_file_is_skipped_and_the_folder_stays_partial() {
    let f = fixture().await;
    let objects = [
        ("saves/bad", gzip(b"listed")),
        ("saves/gone", gzip(b"x")),
        ("saves/good", gzip(b"good")),
    ];
    f.list(&objects).await;
    // Other bytes than the listed MD5's, and no longer than them.
    let mut other = objects[0].1.clone();
    *other.last_mut().unwrap() ^= 1;
    f.object(
        "saves/bad",
        ResponseTemplate::new(200).set_body_bytes(other),
    )
    .await;
    f.object("saves/gone", ResponseTemplate::new(404)).await;
    f.object(
        "saves/good",
        ResponseTemplate::new(200).set_body_bytes(objects[2].1.clone()),
    )
    .await;
    let r = f.run().await;
    assert_eq!(r.exit_code(), 5, "{r:?}");
    assert!(!r.complete && r.stopped.is_none());
    assert_eq!((r.saved, r.failed.len()), (1, 2));
    let dir = r.dir.unwrap();
    assert_eq!(dir, f.backups().join(format!("{STAMP}{PARTIAL}")));
    assert_eq!(fs::read(dir.join("files/saves/good")).unwrap(), b"good");
    assert!(!dir.join("files/saves/bad").exists());
    assert_eq!(
        states(&dir),
        pairs(&[
            ("saves/bad", "failed"),
            ("saves/gone", "failed"),
            ("saves/good", "saved"),
        ])
    );
    f.only_read().await;

    // The unfinished folder keeps its name from the next run.
    let again = f.run().await;
    assert_eq!(
        again.dir.unwrap(),
        f.backups().join(format!("{STAMP}-2{PARTIAL}"))
    );
}

#[tokio::test]
async fn a_server_error_stops_the_run() {
    let f = fixture().await;
    let names: Vec<String> = (0..6).map(|i| format!("saves/{i}")).collect();
    let objects: Vec<(&str, Vec<u8>)> = names
        .iter()
        .map(|n| (n.as_str(), gzip(n.as_bytes())))
        .collect();
    f.list(&objects).await;
    for (n, b) in &objects {
        let answer = if *n == "saves/1" {
            ResponseTemplate::new(503)
        } else {
            ResponseTemplate::new(200).set_body_bytes(b.clone())
        };
        f.object(n, answer).await;
    }
    let r = f.run().await;
    assert_eq!(r.exit_code(), 4, "{r:?}");
    assert!(!r.complete && r.stopped.is_some());
    // The first batch of four is kept; the second is never asked for.
    assert_eq!(r.saved, 3);
    let dir = r.dir.unwrap();
    assert!(dir.to_str().unwrap().ends_with(PARTIAL));
    let missing = states(&dir)
        .into_iter()
        .filter(|(_, s)| s == "missing")
        .count();
    assert_eq!(missing, 3);
}

#[tokio::test]
async fn names_that_cannot_be_files_are_failures() {
    let f = fixture().await;
    let long = format!("saves/{}", "n".repeat(300));
    let deep = format!("saves/{}/x", "d".repeat(300));
    let objects = [
        (long.as_str(), gzip(b"long")),
        (deep.as_str(), gzip(b"long")),
        ("saves/a", gzip(b"a")),
        ("saves/a/b", gzip(b"b")),
        ("saves\\win\\c", gzip(b"c")),
    ];
    f.list(&objects).await;
    for (n, b) in &objects[2..4] {
        f.object(n, ResponseTemplate::new(200).set_body_bytes(b.clone()))
            .await;
    }
    for name in [&long, &deep] {
        f.object(
            name,
            ResponseTemplate::new(200).set_body_bytes(gzip(b"long")),
        )
        .await;
    }
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(gzip(b"c")))
        .with_priority(10)
        .mount(&f.server)
        .await;
    let r = f.run().await;
    assert_eq!(r.exit_code(), 1, "{r:?}");
    let failed: Vec<&str> = r.failed.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(failed, ["saves/a/b", deep.as_str(), long.as_str()]);
    let dir = r.dir.unwrap();
    assert_eq!(fs::read(dir.join("files/saves/a")).unwrap(), b"a");
    // Backslashes separate, as in the per-run backups.
    assert_eq!(fs::read(dir.join("files/saves/win/c")).unwrap(), b"c");
    assert_eq!(parts("saves/../x"), None);
    assert_eq!(parts("a\\..\\x"), None);
    assert_eq!(parts("/"), None);
}

#[tokio::test]
async fn a_held_sync_lock_does_not_stop_a_backup() {
    let f = fixture().await;
    f.serve(&[("saves/a", gzip(b"one"))]).await;
    let _held = SyncLock::acquire(&f.records, 5).unwrap();
    let r = f.run().await;
    assert_eq!((r.exit_code(), r.saved), (0, 1), "{r:?}");
}

#[tokio::test]
async fn a_skipped_file_alone_exits_1() {
    let f = fixture().await;
    f.list(&[("saves/gone", gzip(b"x"))]).await;
    f.object("saves/gone", ResponseTemplate::new(404)).await;
    let r = f.run().await;
    assert_eq!(r.exit_code(), 1, "{r:?}");
    assert!(!r.complete);
    assert!(r.dir.unwrap().to_str().unwrap().ends_with(PARTIAL));
}

#[tokio::test]
async fn an_object_changed_during_the_run_is_not_called_damaged() {
    let f = fixture().await;
    let (old, new) = (gzip(b"old save"), gzip(b"new save"));
    let entry =
        |b: &[u8]| serde_json::json!([{"name": "saves/a", "bytes": b.len(), "hash": md5_hex(b)}]);
    // The first listing, then what a later one says.
    Mock::given(method("GET"))
        .and(path(format!("/v1/{USER_ID}/{CLIENT}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry(&old)))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&f.server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/{USER_ID}/{CLIENT}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry(&new)))
        .mount(&f.server)
        .await;
    f.object("saves/a", ResponseTemplate::new(200).set_body_bytes(new))
        .await;
    let r = f.run().await;
    assert_eq!(r.exit_code(), 1, "{r:?}");
    assert_eq!(r.failed[0].reason, "changed during the backup");
}

#[tokio::test]
async fn a_disk_getting_full_stops_the_run() {
    let mut f = fixture().await;
    // Room for 100,000 bytes beyond what is to stay free.
    f.space = Space(Some(KEEP_FREE + 100_000));
    f.serve(&[
        ("saves/a", gzip(b"small")),
        ("saves/b", gzip(&vec![0; 1_000_000])),
    ])
    .await;
    let r = f.run().await;
    assert_eq!(r.exit_code(), 6, "{r:?}");
    assert!(!r.complete);
    assert_eq!(r.saved, 1);
    let dir = r.dir.unwrap();
    let said = r.stopped.unwrap();
    assert!(said.contains(dir.to_str().unwrap()), "{said}");
    assert!(dir.to_str().unwrap().ends_with(PARTIAL));
    assert!(said.contains("holds 5 B"), "{said}");
    assert!(!dir.join("files/saves/b").exists());
    let left: Vec<_> = fs::read_dir(dir.join("files/saves"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["a"], "no temp file");

    // Not even room for the download: nothing is made.
    f.space = Space(Some(KEEP_FREE));
    let before = fs::read_dir(f.backups()).unwrap().count();
    let e = f.run_with(&f.game, NoManifests, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 6, "{e}");
    assert_eq!(fs::read_dir(f.backups()).unwrap().count(), before);
}

#[tokio::test]
async fn an_unreadable_free_space_is_said() {
    let mut f = fixture().await;
    f.space = Space(None);
    f.serve(&[("saves/a", gzip(b"one"))]).await;
    let r = f.run().await;
    assert_eq!((r.exit_code(), r.saved), (0, 1));
    assert!(r.warnings[0].contains("free space"), "{r:?}");
}

#[tokio::test]
async fn a_cancelled_run_stops_before_the_next_batch() {
    let f = fixture().await;
    let names: Vec<String> = (0..6).map(|i| format!("saves/{i}")).collect();
    let objects: Vec<(&str, Vec<u8>)> = names
        .iter()
        .map(|n| (n.as_str(), gzip(n.as_bytes())))
        .collect();
    f.serve(&objects).await;
    let auth = CloudAuth::with_parts(&f.session, || Ok(()), NoManifests, &f.exchange);
    let storage =
        StorageClient::with_base(format!("{}/v1/", f.server.uri()).parse().unwrap()).unwrap();
    let cancel = f.cancel.clone();
    let r = run(
        &Inputs {
            game: &f.game,
            auth: &auth,
            storage: &storage,
            http: &reqwest::Client::new(),
            config_base: &f.server.uri(),
            cache_dir: &f.base.join("cache"),
            record_dir: &f.records,
            space: &f.space,
        },
        &Options {
            dry_run: false,
            now: NOW.parse().unwrap(),
            cancel: f.cancel.clone(),
            max_bytes: None,
        },
        &mut |event| {
            if matches!(event, ProgressEvent::WorkProgress { .. }) {
                cancel.cancel();
            }
        },
    )
    .await
    .unwrap();
    assert!(r.cancelled && !r.complete, "{r:?}");
    assert_eq!((r.exit_code(), r.saved), (130, 4));
    let dir = r.dir.unwrap();
    assert!(dir.to_str().unwrap().ends_with(PARTIAL));
    assert_eq!(manifest(&dir)["complete"], false);
}

#[tokio::test]
async fn more_than_was_agreed_is_not_downloaded() {
    let mut f = fixture().await;
    let body = gzip(b"one");
    f.serve(&[("saves/a", body.clone())]).await;
    f.max_bytes = Some(body.len() as u64 - 1);
    let e = f.run_with(&f.game, NoManifests, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 7, "{e}");
    assert!(!f.backups().exists());
    f.max_bytes = Some(body.len() as u64);
    assert_eq!(f.run().await.saved, 1);
}

#[tokio::test]
async fn the_folders_and_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture().await;
    f.serve(&[("saves/sub/a", gzip(b"one"))]).await;
    let dir = f.run().await.dir.unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    for d in [
        f.records.join("full"),
        f.backups(),
        dir.clone(),
        dir.join("files"),
        dir.join("files/saves/sub"),
    ] {
        assert_eq!(mode(&d), 0o700, "{}", d.display());
    }
    for file in [dir.join(MANIFEST), dir.join("files/saves/sub/a")] {
        assert_eq!(mode(&file), 0o600, "{}", file.display());
    }
}

#[tokio::test]
async fn a_linked_game_folder_is_not_followed() {
    let f = fixture().await;
    f.serve(&[("saves/a", gzip(b"one"))]).await;
    let outside = f.base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(f.records.join("full")).unwrap();
    std::os::unix::fs::symlink(&outside, f.backups()).unwrap();
    let e = f.run_with(&f.game, NoManifests, false).await.unwrap_err();
    assert_eq!(e.exit_code(), 6, "{e}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn a_save_follows_no_link_and_never_replaces_a_file() {
    let t = tempfile::tempdir().unwrap();
    let base = t.path().canonicalize().unwrap();
    let outside = base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let dirs = Dirs::new(base.clone(), NOW.parse().unwrap()).unwrap();
    let object = Object {
        gzip: gzip(b"new"),
        local_last_modified: None,
        bad_local_last_modified: None,
    };
    let mut room = Room {
        written: 0,
        budget: None,
        keep: 0,
    };

    std::os::unix::fs::symlink(&outside, dirs.partial.join(FILES)).unwrap();
    let r = save(&dirs, "saves/a", &object, &mut room);
    assert!(matches!(r, Err(Problem::Skip { corrupt: false, .. })));
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

    fs::remove_file(dirs.partial.join(FILES)).unwrap();
    fs::create_dir_all(dirs.partial.join("files/saves")).unwrap();
    fs::write(dirs.partial.join("files/saves/a"), b"there").unwrap();
    let r = save(&dirs, "saves/a", &object, &mut room);
    assert!(matches!(r, Err(Problem::Skip { corrupt: false, .. })));
    assert_eq!(
        fs::read(dirs.partial.join("files/saves/a")).unwrap(),
        b"there"
    );

    // Nor does the final name replace one.
    fs::create_dir(&dirs.complete).unwrap();
    assert!(rename_new(&dirs.partial, &dirs.complete).is_err());
    assert!(dirs.partial.is_dir());
}

/// A content system with one generation-2 build whose manifest names the
/// made-up client.
struct OneBuild;

#[async_trait::async_trait]
impl ManifestSource for OneBuild {
    async fn builds(&self, _: u64) -> Result<Vec<Build>, CloudError> {
        let build = serde_json::from_value(serde_json::json!({
            "build_id": "9", "product_id": "5", "os": "windows", "branch": null,
            "version_name": "1.0", "tags": [], "public": true,
            "date_published": "2026-01-01T00:00:00+0000", "generation": 2,
            "urls": []
        }))
        .expect("a build");
        Ok(vec![build])
    }
    async fn manifest(&self, _: u64, _: &Build) -> Result<BuildManifest, CloudError> {
        Ok(serde_json::from_value(serde_json::json!({
            "baseProductId": "5", "depots": [], "installDirectory": "Game",
            "platform": "windows", "products": [],
            "clientId": CLIENT, "clientSecret": SECRET,
        }))
        .expect("a manifest"))
    }
}

#[tokio::test]
async fn a_game_that_is_not_set_up_uses_a_fetched_manifest() {
    let f = fixture().await;
    f.serve(&[("saves/a", gzip(b"one"))]).await;
    let root = f.base.join("games/6");
    let game = Game {
        gogid: "5".into(),
        layout: Layout {
            lane: Lane::Linux,
            prefix: root.join("prefix"),
            game_files: root.join("game"),
        },
        root: root.clone(),
    };
    let r = f.run_with(&game, OneBuild, false).await.unwrap();
    assert_eq!((r.exit_code(), r.saved), (0, 1), "{r:?}");
    assert!(!root.exists(), "nothing is made for the game");

    // No generation-2 build to read credentials from.
    let e = f.run_with(&game, NoManifests, false).await.unwrap_err();
    assert!(matches!(e, CloudError::NoCredentials { .. }), "{e}");
}
