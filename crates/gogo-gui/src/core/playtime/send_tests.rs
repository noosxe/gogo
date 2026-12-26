//! The play sessions sent from the app, and "Played" with them, over a made-up GOG:
//! every report goes to a mock server, never to GOG.
//!
//! The tests that need a report to go out are Linux-only: a claim's holder is this
//! process's start time and the machine's boot, read from `/proc`, and where that
//! can't be read (macOS) nothing is claimed or sent.

use std::time::SystemTime;

use gogo::state::sessions::{Sessions, Skip, State};
use gogo_gui_model::InputEvent;
#[cfg(target_os = "linux")]
use wiremock::matchers::body_string;
use wiremock::matchers::method;

use super::super::super::engine::lock;
use super::super::super::install::NoPipelines;
use super::*;

/// Game 10's sessions as GOG reports and reads them, for account 1.
#[cfg(target_os = "linux")]
const USER_2: &str = "/games/10/users/2/sessions";

fn now() -> i64 {
    let secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    i64::try_from(secs).unwrap()
}

/// A rig with game 10 (and 11) set up, its settings file saying `report`.
fn rig_reporting(
    server: &MockServer,
    account: Arc<dyn crate::core::account::Account>,
    report: bool,
) -> Rig {
    let mut config = gogo::config::Config::default();
    config.gameplay.report_sessions = report;
    let rig = rig_configured(
        server,
        account,
        Arc::new(Canned),
        Arc::new(NoPipelines),
        Arc::new(NoCloud),
        "config.toml",
        config,
        true,
    );
    for id in [10, 11] {
        let root = rig.dir.path().join("games").join(id.to_string());
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("launch.conf"), "").unwrap();
        std::fs::write(root.join(gogo::state::sessions::INSTALL_ID), "a\n").unwrap();
    }
    rig
}

/// One pass of the engine's own, after any going: what was asked for has all ended.
async fn pass(rig: &Rig) {
    let (before, _) = rig.engine.passes_ended();
    rig.engine.sync_sessions().await;
    let started = Instant::now();
    loop {
        let (ended, busy) = rig.engine.passes_ended();
        if ended > before && !busy {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the pass never ended"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A pass the app starts, as after a game exits: the game pages are read again after
/// it.
#[cfg(target_os = "linux")]
async fn app_pass(rig: &mut Rig) {
    let (before, _) = rig.engine.passes_ended();
    rig.model.backend_mut().shared.sync_sessions();
    let started = Instant::now();
    loop {
        let (ended, busy) = rig.engine.passes_ended();
        if ended > before && !busy {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the pass never ended"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Game `id`'s launcher recorded run `n` by account 1: `secs` long, an hour ago,
/// started with reporting on.
fn played(rig: &Rig, id: u64, n: u32, secs: u64) -> i64 {
    let dir = rig.dir.path().join("logs").join(id.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let wall = now() - 3600 - i64::from(n);
    let run = format!("a-{n}-1");
    let text = format!(
        "S {run} {wall} 4242 99 1 mono:1000 on\nE {run} mono:{}\n",
        1000 + secs
    );
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("sessions"))
        .unwrap();
    file.write_all(text.as_bytes()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir.join("sessions"), std::fs::Permissions::from_mode(0o600)).unwrap();
    wall
}

/// GOG takes every report of game `id`, after `delay`.
async fn taking(server: &MockServer, id: u64, delay: Duration, times: u64) {
    Mock::given(method("POST"))
        .and(path(format!("/games/{id}/users/1/sessions")))
        .and(header("authorization", format!("Bearer {ACCESS}").as_str()))
        .respond_with(ResponseTemplate::new(201).set_delay(delay))
        .expect(times)
        .mount(server)
        .await;
}

/// GOG answers game 10's figure with `minutes`, `times` times at most.
async fn figure(server: &MockServer, minutes: u64, times: u64) {
    Mock::given(method("GET"))
        .and(path(SESSIONS))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(format!(r#"{{"time_sum": {minutes}}}"#)),
        )
        .up_to_n_times(times)
        .mount(server)
        .await;
}

/// Takes every report with a 201 after `delay`, noting when each arrived.
#[cfg(target_os = "linux")]
struct Noted {
    delay: Duration,
    at: Arc<std::sync::Mutex<Vec<Instant>>>,
}

#[cfg(target_os = "linux")]
impl wiremock::Respond for Noted {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        self.at.lock().unwrap().push(Instant::now());
        ResponseTemplate::new(201).set_delay(self.delay)
    }
}

/// What reached game 10's sessions address, by method, in order.
async fn sessions_asked(server: &MockServer) -> Vec<String> {
    let got = server.received_requests().await.expect("recorded");
    got.iter()
        .filter(|r| r.url.path() == SESSIONS)
        .map(|r| r.method.to_string())
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_game_that_exits_is_reported_and_played_counts_it_once() {
    let server = gog().await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    // GOG's figure, read a moment before the game was played.
    file(&rig)
        .keep(
            1,
            10,
            Known {
                minutes: 60,
                fetched: u64::try_from(now() - 10).unwrap(),
                asked_ms: u64::try_from((now() - 10) * 1000).unwrap(),
            },
        )
        .unwrap();
    let mut rig = rig;
    shows(&mut rig, &Value::Num(3600.0)).await;
    // The first read with reporting on marks where the file ends.
    pass(&rig).await;
    let wall = played(&rig, 10, 1, 900);
    Mock::given(method("POST"))
        .and(path(SESSIONS))
        .and(body_string(format!(
            r#"{{"session_date":{wall},"time":15}}"#
        )))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    // GOG holds it at once: the figure read again right after the report is 15
    // minutes more. Then 5 minutes come from elsewhere.
    figure(&server, 75, 1).await;
    figure(&server, 80, 10).await;
    app_pass(&mut rig).await;
    assert_eq!(
        sessions_asked(&server).await,
        ["POST", "GET"],
        "sent, then the figure read again"
    );
    // That figure was asked for once the report ended: it confirms it, shown once.
    shows(&mut rig, &Value::Num(4500.0)).await;
    rig.engine.refetch_playtime(10).await;
    assert_eq!(rig.engine.playtime(10), Some(80 * 60));
}

#[tokio::test(flavor = "multi_thread")]
async fn with_reporting_off_played_still_counts_local_sessions_and_nothing_is_sent() {
    let server = gog().await;
    figure(&server, 60, 10).await;
    let mut rig = rig_reporting(&server, Arc::new(SignedIn(true)), false);
    played(&rig, 10, 1, 600);
    pass(&rig).await;
    shows(&mut rig, &Value::Num(4200.0)).await;
    assert!(!sessions_asked(&server).await.contains(&"POST".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_build_that_cannot_send_lists_no_switch_and_keeps_the_key() {
    let server = MockServer::start().await;
    let mut rig = rig_configured(
        &server,
        Arc::new(SignedIn(true)),
        Arc::new(Canned),
        Arc::new(NoPipelines),
        Arc::new(NoCloud),
        "config.toml",
        gogo::config::Config::default(),
        false,
    );
    let path = rig.dir.path().join("config.toml");
    let file = "[gameplay]\nreport_sessions = true\n";
    std::fs::write(&path, file).unwrap();
    rig.engine.reload_settings(false, |_| {});
    let Value::List(rows) = value(&mut rig.model, "settings", &[]).await else {
        panic!("no settings")
    };
    let listed = |key: &str| rows.iter().any(|r| field(r, "key") == &Value::str(key));
    assert!(listed("gameplay.read_playtime"));
    assert!(!listed("gameplay.report_sessions"));
    for on in [true, false] {
        assert!(
            !rig.model
                .set_app_setting("gameplay.report_sessions", on, InputEvent(1))
        );
        assert!(rig.model.modal().is_none(), "no question");
        assert!(
            rig.model
                .backend_mut()
                .set_app_setting("gameplay.report_sessions", on)
                .is_err()
        );
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), file);
}

#[tokio::test(flavor = "multi_thread")]
async fn turning_reporting_on_writes_the_file_and_marks_what_came_before() {
    let server = MockServer::start().await;
    taking(&server, 10, Duration::ZERO, 0).await;
    let mut rig = rig_reporting(&server, Arc::new(SignedIn(true)), false);
    pass(&rig).await;
    // Played while it was off.
    played(&rig, 10, 1, 600);
    assert!(
        rig.model
            .set_app_setting("gameplay.report_sessions", true, InputEvent(1))
    );
    // The app's question first: nothing is written until its yes.
    let ticket = rig.model.modal().expect("the question").ticket();
    assert!(
        !std::fs::read_to_string(rig.dir.path().join("config.toml"))
            .unwrap_or_default()
            .contains("report_sessions = true")
    );
    rig.model.presented(ticket, InputEvent(1), Duration::ZERO);
    let press = gogo_gui_model::Press {
        event: InputEvent(2),
        at: gogo_gui_model::DWELL,
        repeat: false,
    };
    assert_eq!(
        rig.model
            .answer(ticket, gogo_gui_model::PromptAnswer::Yes, press),
        gogo_gui_model::Outcome::Accepted
    );
    let config = std::fs::read_to_string(rig.dir.path().join("config.toml")).unwrap();
    assert!(config.contains("report_sessions = true"), "{config}");
    // The sessions were read at once, with it on: marked, and the old one never sent.
    let store = rig.dir.path().join("sessions.json");
    let sessions = Sessions::at(
        &store,
        rig.dir.path().join("logs"),
        rig.dir.path().join("games"),
    );
    let started = Instant::now();
    loop {
        let raw = std::fs::read_to_string(&store).unwrap_or_default();
        if raw.contains(r#""marks":{"10""#) {
            let seen = sessions.snapshot().sessions;
            assert_eq!(seen["10/a-1-1"].state, State::Skipped(Skip::ReportingOff));
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "never marked: {raw}"
        );
        rig.model.pump();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    pass(&rig).await;
    // And the switch shows it on.
    let settings = value(&mut rig.model, "settings", &[]).await;
    let Value::List(rows) = settings else {
        panic!("no settings")
    };
    let row = rows
        .iter()
        .find(|r| field(r, "key") == &Value::str("gameplay.report_sessions"))
        .expect("the row");
    assert_eq!(field(row, "value"), &Value::Bool(true));
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_asked_for_while_one_goes_runs_after_it_not_beside_it() {
    let server = MockServer::start().await;
    let at = Arc::new(std::sync::Mutex::new(Vec::new()));
    for id in [10, 11] {
        let delay = Duration::from_millis(if id == 10 { 600 } else { 0 });
        Mock::given(method("POST"))
            .and(path(format!("/games/{id}/users/1/sessions")))
            .respond_with(Noted {
                delay,
                at: Arc::clone(&at),
            })
            .expect(1)
            .mount(&server)
            .await;
    }
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    pass(&rig).await;
    played(&rig, 10, 1, 600);
    let first = {
        let engine = Arc::clone(&rig.engine);
        tokio::spawn(async move { engine.sync_sessions().await })
    };
    // Game 10's report is under way when game 11 ends.
    let started = Instant::now();
    while at.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "never sent");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    played(&rig, 11, 2, 600);
    pass(&rig).await;
    first.await.unwrap();
    let at = at.lock().unwrap().clone();
    assert_eq!(at.len(), 2, "both sent");
    // The second pass began after the first: game 11's report after game 10's ended.
    assert!(
        at[1] - at[0] >= Duration::from_millis(550),
        "the reports overlapped: {:?} apart",
        at[1] - at[0]
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_is_cut_off_when_gog_takes_too_long() {
    let server = MockServer::start().await;
    taking(&server, 10, Duration::from_secs(4), 1).await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    pass(&rig).await;
    rig.engine.set_pass_limits(None, Duration::from_millis(300));
    played(&rig, 10, 1, 600);
    let started = Instant::now();
    pass(&rig).await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the pass waited {:?}",
        started.elapsed()
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_during_a_pass_asks_nothing_for_the_next_account() {
    let server = MockServer::start().await;
    taking(&server, 10, Duration::from_millis(400), 1).await;
    Mock::given(path(USER_2))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"time_sum": 5}"#))
        .expect(0)
        .mount(&server)
        .await;
    let account = Arc::new(Switching {
        user: std::sync::atomic::AtomicU64::new(1),
    });
    let rig = rig_reporting(&server, account, true);
    pass(&rig).await;
    played(&rig, 10, 1, 600);
    let going = {
        let engine = Arc::clone(&rig.engine);
        tokio::spawn(async move { engine.sync_sessions().await })
    };
    let started = Instant::now();
    while server
        .received_requests()
        .await
        .expect("recorded")
        .is_empty()
    {
        assert!(started.elapsed() < Duration::from_secs(20), "never sent");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    rig.engine
        .sign_in(zeroize::Zeroizing::new("code".to_string()))
        .await
        .expect("signed in");
    going.await.unwrap();
    pass(&rig).await;
}

/// Games 10 and 11 played, 10 first: GOG takes 10's report slowly, and `stop` is done
/// while it goes. 11's report must never start (`expect(0)`, checked as the server goes).
#[cfg(target_os = "linux")]
async fn stopped_during_a_report(stop: impl FnOnce(&Rig)) {
    let server = MockServer::start().await;
    let at = Arc::new(std::sync::Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/games/10/users/1/sessions"))
        .respond_with(Noted {
            delay: Duration::from_millis(400),
            at: Arc::clone(&at),
        })
        .expect(1)
        .mount(&server)
        .await;
    taking(&server, 11, Duration::ZERO, 0).await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    pass(&rig).await;
    played(&rig, 10, 2, 600);
    played(&rig, 11, 1, 600);
    let going = {
        let engine = Arc::clone(&rig.engine);
        tokio::spawn(async move { engine.sync_sessions().await })
    };
    let started = Instant::now();
    while at.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(20), "never sent");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    stop(&rig);
    going.await.unwrap();
    server.verify().await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn turning_reporting_off_during_a_pass_sends_nothing_more() {
    stopped_during_a_report(|rig| rig.engine.set_reporting(false)).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_sign_out_during_a_pass_sends_nothing_more() {
    stopped_during_a_report(|rig| assert!(rig.engine.start_sign_out())).await;
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_report_cut_off_is_never_sent_again() {
    let server = MockServer::start().await;
    taking(&server, 10, Duration::from_secs(4), 1).await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    // GOG's figure, read before the game was played.
    let before = u64::try_from(now() - 10).unwrap();
    file(&rig)
        .keep(
            1,
            10,
            Known {
                minutes: 60,
                fetched: before,
                asked_ms: before * 1000,
            },
        )
        .unwrap();
    pass(&rig).await;
    rig.engine.set_pass_limits(None, Duration::from_millis(300));
    played(&rig, 10, 1, 600);
    pass(&rig).await;
    // This process's claim, cut off: it may have reached GOG.
    let sessions = Sessions::at(
        rig.dir.path().join("sessions.json"),
        rig.dir.path().join("logs"),
        rig.dir.path().join("games"),
    );
    let seen = sessions.snapshot().sessions;
    let cut = &seen["10/a-1-1"];
    assert_eq!(cut.state, State::MaybeSent);
    assert!(cut.send.as_ref().is_some_and(|s| s.holder.is_none()));
    // And it still counts toward Played while GOG's figure doesn't hold it.
    figure(&server, 60, 10).await;
    rig.engine.refetch_playtime(10).await;
    assert_eq!(rig.engine.playtime(10), Some(60 * 60 + 10 * 60));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_base_kept_here_survives_a_read_of_the_store_that_missed_it() {
    use gogo::state::sessions::Base;
    let server = MockServer::start().await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    let base = Base {
        minutes: 60,
        asked_ms: (now() - 100) * 1000,
    };
    // Written, but the store read next was taken before the write landed: here, a
    // store that never got it.
    lock(&rig.engine.passes.unwritten).insert((1, 10), (Some(base), true));
    lock(&rig.engine.passes.seen)
        .bases
        .insert("1/10".to_owned(), base);
    rig.engine.read_seen().await;
    assert_eq!(lock(&rig.engine.passes.seen).bases.get("1/10"), Some(&base));
    // Not written yet: written by the next read, and read back from the store.
    lock(&rig.engine.passes.unwritten).insert((1, 10), (Some(base), false));
    rig.engine.read_seen().await;
    rig.engine.read_seen().await;
    assert_eq!(lock(&rig.engine.passes.seen).bases.get("1/10"), Some(&base));
    assert!(lock(&rig.engine.passes.unwritten).is_empty(), "read back");
    let sessions = Sessions::at(
        rig.dir.path().join("sessions.json"),
        rig.dir.path().join("logs"),
        rig.dir.path().join("games"),
    );
    assert_eq!(sessions.snapshot().bases.get("1/10"), Some(&base));
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_off_pass_still_asks_again_for_the_games_it_sent() {
    let server = MockServer::start().await;
    taking(&server, 10, Duration::ZERO, 1).await;
    taking(&server, 11, Duration::from_secs(4), 1).await;
    figure(&server, 60, 10).await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    pass(&rig).await;
    rig.engine.set_pass_limits(None, Duration::from_millis(500));
    played(&rig, 10, 2, 600);
    played(&rig, 11, 1, 600);
    pass(&rig).await;
    assert_eq!(
        sessions_asked(&server).await,
        ["POST", "GET"],
        "game 10 sent, then its figure asked for after the cut-off"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_cut_off_pass_gives_up_its_claim_once_the_store_is_free() {
    let server = MockServer::start().await;
    taking(&server, 10, Duration::from_secs(4), 1).await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    pass(&rig).await;
    rig.engine.set_pass_limits(None, Duration::from_millis(300));
    played(&rig, 10, 1, 600);
    let going = {
        let engine = Arc::clone(&rig.engine);
        tokio::spawn(async move { engine.sync_sessions().await })
    };
    let started = Instant::now();
    while server
        .received_requests()
        .await
        .expect("recorded")
        .is_empty()
    {
        assert!(started.elapsed() < Duration::from_secs(20), "never sent");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Another is changing the store as the pass is cut off.
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(rig.dir.path().join("sessions.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(lock);
    going.await.unwrap();
    let sessions = Sessions::at(
        rig.dir.path().join("sessions.json"),
        rig.dir.path().join("logs"),
        rig.dir.path().join("games"),
    );
    assert_eq!(
        sessions.snapshot().sessions["10/a-1-1"].state,
        State::MaybeSent
    );
}

/// Answers game 10's figure: the first ask slowly with 7 minutes, the next at once
/// with 9.
struct OldThenNew(std::sync::atomic::AtomicUsize);

impl wiremock::Respond for OldThenNew {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            ResponseTemplate::new(200)
                .set_body_string(r#"{"time_sum": 7}"#)
                .set_delay(Duration::from_millis(2500))
        } else {
            ResponseTemplate::new(200).set_body_string(r#"{"time_sum": 9}"#)
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_ask_answered_last_does_not_replace_a_newer_figure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(SESSIONS))
        .respond_with(OldThenNew(std::sync::atomic::AtomicUsize::new(0)))
        .mount(&server)
        .await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), false);
    let first = {
        let engine = Arc::clone(&rig.engine);
        tokio::spawn(async move { engine.refetch_playtime(10).await })
    };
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
    // The next ask is later, so that its time is later too.
    tokio::time::sleep(Duration::from_millis(20)).await;
    rig.engine.refetch_playtime(10).await;
    assert_eq!(rig.engine.playtime(10), Some(9 * 60));
    first.await.unwrap();
    assert_eq!(
        rig.engine.playtime(10),
        Some(9 * 60),
        "the newer figure stays"
    );
}

/// Wait until `server` got a request of `method` to game 10's sessions.
#[cfg(target_os = "linux")]
async fn until_asked(server: &MockServer, method: &str) {
    let started = Instant::now();
    while !sessions_asked(server).await.iter().any(|m| m == method) {
        assert!(started.elapsed() < Duration::from_secs(20), "never asked");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_figure_asked_for_while_a_report_went_is_no_base() {
    let server = MockServer::start().await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    let long_ago = now() - 10;
    file(&rig)
        .keep(
            1,
            10,
            Known {
                minutes: 60,
                fetched: u64::try_from(long_ago).unwrap(),
                asked_ms: u64::try_from(long_ago * 1000).unwrap(),
            },
        )
        .unwrap();
    pass(&rig).await;
    played(&rig, 10, 1, 900);
    // A slow answer to the report; GOG holds it as soon as it arrives.
    taking(&server, 10, Duration::from_millis(2500), 1).await;
    figure(&server, 75, 10).await;
    let going = {
        let engine = Arc::clone(&rig.engine);
        tokio::spawn(async move { engine.sync_sessions().await })
    };
    until_asked(&server, "POST").await;
    // A game page asks for the figure while the report is under way.
    rig.engine.refetch_playtime(10).await;
    going.await.unwrap();
    assert_eq!(
        sessions_asked(&server).await,
        ["POST", "GET", "GET"],
        "asked for during the report, then again after it"
    );
    // The figure asked for during it may hold it or not: no base. The one asked for
    // after it holds it: shown once.
    assert_eq!(lock(&rig.engine.passes.seen).bases.get("1/10"), None);
    assert_eq!(rig.engine.playtime(10), Some(75 * 60));
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_left_by_a_cut_off_pass_is_given_up_by_the_next() {
    let server = MockServer::start().await;
    // Never answered in time: the report below is dropped while it goes.
    taking(&server, 10, Duration::from_secs(30), 1).await;
    let rig = rig_reporting(&server, Arc::new(SignedIn(true)), true);
    pass(&rig).await;
    played(&rig, 10, 1, 600);
    let sessions = Sessions::at(
        rig.dir.path().join("sessions.json"),
        rig.dir.path().join("logs"),
        rig.dir.path().join("games"),
    );
    // What a claim that landed after its pass gave up leaves: this process's claim,
    // with nothing going.
    sessions
        .ingest(gogo::state::sessions::Signed::In(1), true)
        .unwrap();
    let provider = rig.engine.session().await.unwrap().expect("signed in");
    let report = sessions.send_pending_via(
        &rig.engine.parts.http,
        &*provider,
        &rig.engine.parts.endpoints,
        None,
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(500), report)
            .await
            .is_err()
    );
    assert_eq!(
        sessions.snapshot().sessions["10/a-1-1"].state,
        State::Sending
    );
    // The next pass settles it as maybe sent, and sends it never again (`expect(1)`).
    pass(&rig).await;
    assert_eq!(
        sessions.snapshot().sessions["10/a-1-1"].state,
        State::MaybeSent
    );
}
