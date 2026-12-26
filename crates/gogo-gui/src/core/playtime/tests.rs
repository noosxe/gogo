//! GOG's playtime on the game page, over a made-up GOG.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gogo::state::playtime::{Known, PlaytimeStore};
use gogo_contract::Value;
use gogo_gui_model::{Backend, SourceKey};
use wiremock::matchers::{header, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::tests::{
    ACCESS, Canned, NoCloud, Rig, SignedIn, field, gog, rig, rig_configured, value,
};
use super::in_turn;

const SESSIONS: &str = "/games/10/users/1/sessions";

/// GOG answers the playtime of game 10 with `status` and `body`, `times` times.
async fn answering(server: &MockServer, status: u16, body: &str, times: u64) {
    Mock::given(path(SESSIONS))
        .and(header("authorization", format!("Bearer {ACCESS}").as_str()))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .expect(times)
        .mount(server)
        .await;
}

fn file(rig: &Rig) -> PlaytimeStore {
    PlaytimeStore::at(rig.dir.path().join("playtime.json"))
}

/// Pumps until game 10's page shows `want` as its playtime.
async fn shows(rig: &mut Rig, want: &Value) {
    let key = SourceKey::new("game", &["10"]).expect("a source");
    value(&mut rig.model, "game", &["10"]).await;
    let started = Instant::now();
    loop {
        rig.model.pump();
        let game = rig.model.value(&key).expect("the game");
        if field(game, "playtime") == want {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the playtime never became {want:?}: {:?}",
            field(game, "playtime")
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Lets what was asked arrive, then gives the page time to read again.
async fn settle(rig: &mut Rig) {
    for _ in 0..40 {
        rig.model.pump();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_game_page_shows_gogs_minutes_as_seconds_and_keeps_them() {
    let server = gog().await;
    answering(&server, 200, r#"{"time_sum": 185}"#, 1).await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    shows(&mut rig, &Value::Num(185.0 * 60.0)).await;
    // Kept just after it shows.
    let started = Instant::now();
    while file(&rig).load(1).get(&10).map(|k| k.minutes) != Some(185) {
        assert!(started.elapsed() < Duration::from_secs(20), "never kept");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Fresh now: opening the page again asks nothing more (`expect(1)`).
    rig.model.backend_mut().opened("game");
    settle(&mut rig).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_game_never_played_shows_nothing() {
    let server = gog().await;
    answering(&server, 200, r#"{"time_sum": 0}"#, 1).await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    value(&mut rig.model, "game", &["10"]).await;
    let started = Instant::now();
    while !file(&rig).load(1).contains_key(&10) {
        assert!(started.elapsed() < Duration::from_secs(20), "never asked");
        rig.model.pump();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    settle(&mut rig).await;
    shows(&mut rig, &Value::Null).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_figure_kept_shows_without_asking_gog() {
    let server = gog().await;
    answering(&server, 200, r#"{"time_sum": 999}"#, 0).await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    file(&rig).keep(1, 10, Known::now(30)).unwrap();
    shows(&mut rig, &Value::Num(1800.0)).await;
    settle(&mut rig).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn when_gog_fails_the_old_figure_stays_and_no_error_shows() {
    let server = gog().await;
    answering(&server, 503, "", 1).await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    let old = Known {
        minutes: 30,
        fetched: 1_000,
        asked_ms: 1_000_000,
    };
    file(&rig).keep(1, 10, old).unwrap();
    shows(&mut rig, &Value::Num(1800.0)).await;
    // The failure rests: opening the page again asks nothing more (`expect(1)`).
    rig.model.backend_mut().opened("game");
    settle(&mut rig).await;
    shows(&mut rig, &Value::Num(1800.0)).await;
    assert!(rig.model.modal().is_none(), "{:?}", rig.model.modal());
    assert_eq!(file(&rig).load(1).get(&10), Some(&old));
}

#[tokio::test(flavor = "multi_thread")]
async fn another_accounts_figure_is_not_shown() {
    let server = gog().await;
    answering(&server, 200, r#"{"time_sum": 7}"#, 1).await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    file(&rig).keep(2, 10, Known::now(30)).unwrap();
    shows(&mut rig, &Value::Num(420.0)).await;
    // Kept just after it shows, in place of the other account's.
    let started = Instant::now();
    while file(&rig).load_any().map(|(user, _)| user) != Some(1) {
        assert!(started.elapsed() < Duration::from_secs(20), "never kept");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(file(&rig).load(2).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_out_gog_is_not_asked() {
    let server = gog().await;
    answering(&server, 200, r#"{"time_sum": 7}"#, 0).await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    value(&mut rig.model, "game", &["10"]).await;
    settle(&mut rig).await;
    shows(&mut rig, &Value::Null).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn turned_off_gog_is_not_asked_and_nothing_kept_shows() {
    let server = gog().await;
    answering(&server, 200, r#"{"time_sum": 7}"#, 0).await;
    let mut config = gogo::config::Config::default();
    config.gameplay.read_playtime = false;
    let mut rig = rig_configured(
        &server,
        Arc::new(SignedIn(true)),
        Arc::new(Canned),
        Arc::new(crate::core::install::NoPipelines),
        Arc::new(NoCloud),
        "config.toml",
        config,
        true,
    );
    file(&rig).keep(1, 10, Known::now(30)).unwrap();
    value(&mut rig.model, "game", &["10"]).await;
    settle(&mut rig).await;
    shows(&mut rig, &Value::Null).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn forgetting_drops_the_figures_and_the_file() {
    let server = gog().await;
    answering(&server, 200, r#"{"time_sum": 7}"#, 1).await;
    let mut rig = rig(&server, Arc::new(SignedIn(true)));
    shows(&mut rig, &Value::Num(420.0)).await;
    let started = Instant::now();
    while file(&rig).load_any().is_none() {
        assert!(started.elapsed() < Duration::from_secs(20), "never kept");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    rig.engine.forget_playtime().await;
    assert_eq!(rig.engine.playtime(10), None);
    assert!(file(&rig).load_any().is_none());
}

/// A sign-in that switches to the account `2`.
struct Switching {
    user: std::sync::atomic::AtomicU64,
}

struct As(u64);

#[async_trait::async_trait]
impl gogo::auth::TokenProvider for As {
    async fn bearer(&self) -> Result<String, gogo::gog::error::AuthError> {
        Ok(ACCESS.to_string())
    }

    fn user_id(&self) -> Option<u64> {
        Some(self.0)
    }
}

#[async_trait::async_trait]
impl crate::core::account::Account for Switching {
    async fn session(
        &self,
    ) -> Result<Option<Arc<dyn gogo::auth::TokenProvider>>, gogo::gog::error::AuthError> {
        let user = self.user.load(std::sync::atomic::Ordering::Acquire);
        Ok(Some(
            Arc::new(As(user)) as Arc<dyn gogo::auth::TokenProvider>
        ))
    }

    async fn username(
        &self,
        _: &dyn gogo::auth::TokenProvider,
    ) -> Result<Option<String>, gogo::gog::error::AuthError> {
        Ok(None)
    }

    async fn login(
        &self,
        _: zeroize::Zeroizing<String>,
    ) -> Result<(), gogo::gog::error::AuthError> {
        self.user.store(2, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    async fn sign_out(&self) -> Result<(), gogo::gog::error::AuthError> {
        unreachable!("it only signs in")
    }
}

/// GOG answers game 10's playtime after a while.
async fn slowly(server: &MockServer, status: u16, body: &str) {
    Mock::given(path(SESSIONS))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_string(body)
                .set_delay(Duration::from_millis(400)),
        )
        .mount(server)
        .await;
}

/// Starts an ask of game 10 and waits until GOG has it.
async fn asking(rig: &Rig, server: &MockServer) -> tokio::task::JoinHandle<bool> {
    let ticket = rig.engine.playtime_due(10).expect("due");
    let engine = Arc::clone(&rig.engine);
    let task = tokio::spawn(async move { engine.fetch_playtime(10, ticket).await });
    let started = Instant::now();
    while server
        .received_requests()
        .await
        .expect("recorded")
        .is_empty()
    {
        assert!(started.elapsed() < Duration::from_secs(20), "never asked");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    task
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_out_during_an_ask_keeps_nothing_it_read() {
    let server = MockServer::start().await;
    slowly(&server, 200, r#"{"time_sum": 7}"#).await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let task = asking(&rig, &server).await;
    rig.engine.forget_playtime().await;
    task.await.expect("the ask");
    assert_eq!(rig.engine.playtime(10), None);
    assert!(file(&rig).load_any().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_during_an_ask_keeps_nothing_of_the_last_account() {
    let server = MockServer::start().await;
    slowly(&server, 200, r#"{"time_sum": 7}"#).await;
    let account = Arc::new(Switching {
        user: std::sync::atomic::AtomicU64::new(1),
    });
    let rig = rig(&server, account);
    let task = asking(&rig, &server).await;
    rig.engine
        .sign_in(zeroize::Zeroizing::new("code".to_string()))
        .await
        .expect("signed in");
    task.await.expect("the ask");
    assert_eq!(rig.engine.playtime(10), None);
    assert!(file(&rig).load_any().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_of_the_last_account_does_not_hold_the_next_back() {
    let server = MockServer::start().await;
    slowly(&server, 503, "").await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let task = asking(&rig, &server).await;
    rig.engine.forget_playtime().await;
    task.await.expect("the ask");
    assert!(rig.engine.playtime_due(10).is_some(), "the game rests");
}

#[test]
fn a_write_after_a_deletion_is_not_made() {
    let turn = std::sync::Mutex::new(0);
    let mut wrote = 0;
    assert!(
        in_turn::<()>(&turn, 0, || {
            wrote += 1;
            Ok(())
        })
        .unwrap()
    );
    *turn.lock().unwrap() += 1;
    assert!(
        !in_turn::<()>(&turn, 0, || {
            wrote += 1;
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(wrote, 1);
}

#[test]
fn the_file_read_by_a_later_ask_does_not_replace_what_an_earlier_added() {
    let mut kept = super::Playtimes::default();
    kept.adopt(1, BTreeMap::new());
    kept.known.insert(10, Known::now(5));
    // A second ask that read the file before the first added game 10.
    kept.adopt(1, BTreeMap::new());
    assert_eq!(kept.known.get(&10).map(|k| k.minutes), Some(5));
    // Another account's file replaces it all.
    kept.adopt(2, BTreeMap::from([(11, Known::now(3))]));
    assert_eq!(kept.known.keys().copied().collect::<Vec<_>>(), [11]);
}

#[test]
fn an_ask_that_ends_leaves_a_later_ask_of_the_game_marked() {
    let mut kept = super::Playtimes::default();
    kept.asking.insert(10, 2);
    // The ask 1 began before a sign-out; the ask 2 after it.
    kept.done(10, 1);
    assert_eq!(kept.asking.get(&10), Some(&2));
    kept.done(10, 2);
    assert!(kept.asking.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_session_is_kept_as_not_sent_for_the_signed_in_account() {
    let server = gog().await;
    let rig = rig(&server, Arc::new(SignedIn(true)));
    let logs = rig.dir.path().join("logs").join("10");
    std::fs::create_dir_all(&logs).unwrap();
    // Game 10 set up, with install id `a`.
    let game = rig.dir.path().join("games").join("10");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("launch.conf"), "").unwrap();
    std::fs::write(game.join(gogo::state::sessions::INSTALL_ID), "a\n").unwrap();
    // No account in the start record, and a launcher long gone (pid 0).
    // In the last hour.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (a, b) = (now - 3600, now - 3000);
    std::fs::write(
        logs.join("sessions"),
        format!("S a-1-1 {a} 0 1 - mono:100\nE a-1-1 mono:400\nS a-1-2 {b} 0 1 - mono:500\n"),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        logs.join("sessions"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    rig.engine.ingest_sessions().await;
    let all = gogo::state::sessions::Sessions::at(
        rig.dir.path().join("sessions.json"),
        rig.dir.path().join("logs"),
        &game,
    )
    .all();
    assert_eq!(all.len(), 1, "{all:?}");
    let kept = &all["10/a-1-1"];
    assert_eq!((kept.gogid, kept.secs, kept.account), (10, 300, Some(1)));
    assert_eq!(
        kept.state,
        gogo::state::sessions::State::Skipped(gogo::state::sessions::Skip::ReportingOff)
    );
}

#[path = "send_tests.rs"]
mod send;
