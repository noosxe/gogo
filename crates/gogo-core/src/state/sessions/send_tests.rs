//! Sending (`send.rs`): every report goes to a mock server, never to GOG.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::auth::TokenProvider;
use crate::gog::error::AuthError;
use crate::gog::gameplay::Posted;
use crate::state::sessions::send::{Alive, Claim, LATE, Target};

const ME: u64 = 42;

/// Hands out its tokens in turn, the last one again and again.
struct Tokens {
    user: Option<u64>,
    tokens: Mutex<Vec<&'static str>>,
}

impl Tokens {
    fn new(tokens: &[&'static str]) -> Self {
        Self {
            user: Some(ME),
            tokens: Mutex::new(tokens.iter().rev().copied().collect()),
        }
    }
}

#[async_trait::async_trait]
impl TokenProvider for Tokens {
    async fn bearer(&self) -> Result<String, AuthError> {
        let mut tokens = self.tokens.lock().unwrap();
        let token = if tokens.len() > 1 {
            tokens.pop()
        } else {
            tokens.last().copied()
        };
        token.map(str::to_string).ok_or(AuthError::Unauthorized)
    }

    fn user_id(&self) -> Option<u64> {
        self.user
    }
}

fn me() -> Holder {
    Holder {
        pid: 100,
        start: "5".into(),
        boot: "b".into(),
    }
}

fn other() -> Holder {
    Holder {
        pid: 200,
        start: "6".into(),
        boot: "b".into(),
    }
}

/// `pid` 100 (this test's sender) is alive, nothing else.
fn only_me(pid: u32, _: &str) -> bool {
    pid == 100
}

fn both(pid: u32, _: &str) -> bool {
    pid == 100 || pid == 200
}

/// A session of game `gogid`, played by 42 from `started`, `secs` long.
fn session(gogid: u64, started: i64, secs: u64, state: State) -> Session {
    Session {
        gogid,
        started,
        secs,
        account: Some(ME),
        account_inferred: false,
        state,
        clock: Some(ClockKind::Mono),
        send: None,
    }
}

impl Fixture {
    /// The store with `sessions` and the carry `carry`.
    fn seed(&self, sessions: &[(&str, Session)], carry: &[(&str, u64)]) {
        self.sessions
            .change(|s| {
                for (key, session) in sessions {
                    s.sessions
                        .insert(key.to_string(), serde_json::to_value(session).unwrap());
                }
                for (key, secs) in carry {
                    s.carry.insert(key.to_string(), *secs);
                }
                Ok(((), true))
            })
            .unwrap();
    }

    fn get(&self, key: &str) -> Session {
        self.sessions.all()[key].clone()
    }

    fn carry(&self, key: &str) -> u64 {
        self.stored()["carry"][key].as_u64().unwrap_or(0)
    }

    async fn send_as(&self, server: &MockServer, tokens: &Tokens, alive: Alive) -> Reported {
        let http = crate::gog::http().unwrap();
        let uri = server.uri();
        let target = Target {
            base: &uri,
            timeout: std::time::Duration::from_secs(5),
            until: None,
        };
        self.sessions
            .send_with(&http, tokens, &target, &me(), NOW, alive)
            .await
    }

    async fn send(&self, server: &MockServer) -> Reported {
        self.send_as(server, &Tokens::new(&["t"]), only_me).await
    }
}

/// Answers every report to game `gogid` with `status`, `times` times.
async fn answer(server: &MockServer, gogid: u64, status: u16, times: u64) {
    Mock::given(method("POST"))
        .and(path(format!("/games/{gogid}/users/{ME}/sessions")))
        .respond_with(ResponseTemplate::new(status))
        .expect(times)
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_session_goes_out_once_with_its_start_and_minutes() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 3600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/games/7/users/42/sessions"))
        .and(header("authorization", "Bearer t"))
        .and(body_json(
            serde_json::json!({"session_date": NOW - 3600, "time": 60}),
        ))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let got = f.send(&server).await;
    assert_eq!(got.sent, vec![7]);
    assert!(!got.stopped);
    let s = f.get("7/r1");
    assert_eq!(s.state, State::Sent);
    let send = s.send.unwrap();
    assert_eq!((send.minutes, send.at, send.holder), (60, NOW, None));
    // Sent once: a second pass has nothing to send.
    assert_eq!(f.send(&server).await, Reported::default());
}

#[tokio::test]
async fn the_claim_is_on_disk_before_the_report_goes_out() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let store = f.store().to_path_buf();
    let seen = std::sync::Arc::new(AtomicBool::new(false));
    let saw = std::sync::Arc::clone(&seen);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(move |_: &Request| {
            let raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&store).unwrap()).unwrap();
            let state = &raw["sessions"]["7/r1"]["state"]["state"];
            saw.store(state == "sending", Ordering::SeqCst);
            ResponseTemplate::new(201)
        })
        .expect(1)
        .mount(&server)
        .await;
    f.send(&server).await;
    assert!(seen.load(Ordering::SeqCst), "the report went out unclaimed");
}

#[tokio::test]
async fn every_outcome_settles_as_the_table_says() {
    let rows: &[(u16, State, bool)] = &[
        (201, State::Sent, false),
        (429, State::Pending, true),
        // The product waits; with no other product left, the pass just ends.
        (408, State::Pending, false),
        (403, State::Pending, false),
        (400, State::Skipped(Skip::Rejected), false),
        (404, State::Skipped(Skip::Rejected), false),
        (500, State::MaybeSent, true),
        (503, State::MaybeSent, true),
        (204, State::MaybeSent, true),
    ];
    for &(status, want, stopped) in rows {
        let f = fixture();
        f.seed(
            &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
            &[],
        );
        let server = MockServer::start().await;
        answer(&server, 7, status, 1).await;
        let got = f.send(&server).await;
        let s = f.get("7/r1");
        assert_eq!(s.state, want, "{status}");
        assert_eq!(got.stopped, stopped, "{status}");
        if want == State::Pending {
            assert_eq!(s.send, None, "{status}");
        }
        if want == State::Skipped(Skip::Rejected) {
            assert_eq!(s.send.unwrap().status, Some(status));
        }
    }
}

#[tokio::test]
async fn gog_not_reached_leaves_the_session_waiting() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let http = crate::gog::http().unwrap();
    let target = Target {
        base: &base,
        timeout: std::time::Duration::from_secs(5),
        until: None,
    };
    let got = f
        .sessions
        .send_with(&http, &Tokens::new(&["t"]), &target, &me(), NOW, only_me)
        .await;
    assert!(got.stopped);
    assert_eq!(f.get("7/r1").state, State::Pending);
}

#[tokio::test]
async fn a_slow_answer_is_maybe_sent_and_never_sent_again() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_delay(std::time::Duration::from_secs(3)))
        .expect(1)
        .mount(&server)
        .await;
    let http = crate::gog::http().unwrap();
    let uri = server.uri();
    let target = Target {
        base: &uri,
        timeout: std::time::Duration::from_millis(200),
        until: None,
    };
    let tokens = Tokens::new(&["t"]);
    let got = f
        .sessions
        .send_with(&http, &tokens, &target, &me(), NOW, only_me)
        .await;
    assert_eq!(got.maybe_sent, 1);
    assert_eq!(f.get("7/r1").state, State::MaybeSent);
    // A later pass sends nothing (the mock expects one report in all).
    f.sessions
        .send_with(&http, &tokens, &target, &me(), NOW, only_me)
        .await;
}

#[tokio::test]
async fn a_refused_token_is_tried_once_more_only_with_another() {
    // Another token after the 401: a second report, taken.
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer old"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(header("authorization", "Bearer new"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    let got = f
        .send_as(&server, &Tokens::new(&["old", "old", "new"]), only_me)
        .await;
    assert_eq!(got.sent, vec![7]);

    // The same token again: no second report; the session waits.
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 401, 1).await;
    let got = f.send(&server).await;
    assert!(got.stopped);
    assert_eq!(f.get("7/r1").state, State::Pending);
}

#[tokio::test]
async fn without_a_token_nothing_is_claimed() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 201, 0).await;
    let got = f.send_as(&server, &Tokens::new(&[]), only_me).await;
    assert!(got.stopped);
    assert_eq!(f.get("7/r1").state, State::Pending);
}

#[tokio::test]
async fn the_first_report_that_may_have_landed_stops_the_pass() {
    let f = fixture();
    f.seed(
        &[
            ("7/r1", session(7, NOW - 7200, 600, State::Pending)),
            ("8/r1", session(8, NOW - 3600, 600, State::Pending)),
        ],
        &[],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 502, 1).await;
    answer(&server, 8, 201, 0).await;
    f.send(&server).await;
    assert_eq!(f.get("7/r1").state, State::MaybeSent);
    assert_eq!(f.get("8/r1").state, State::Pending);
}

#[tokio::test]
async fn a_rejected_session_doesnt_hold_the_rest_back() {
    let f = fixture();
    f.seed(
        &[
            ("7/r1", session(7, NOW - 7200, 600, State::Pending)),
            ("8/r1", session(8, NOW - 3600, 600, State::Pending)),
        ],
        &[],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 400, 1).await;
    answer(&server, 8, 201, 1).await;
    let got = f.send(&server).await;
    assert_eq!((got.rejected, got.sent), (1, vec![8]));
}

#[tokio::test]
async fn another_accounts_sessions_wait_and_late_ones_are_never_sent() {
    let f = fixture();
    let mut theirs = session(7, NOW - 3600, 600, State::Pending);
    theirs.account = Some(43);
    let mut inferred = session(7, NOW - 7200, 600, State::Pending);
    inferred.account_inferred = true;
    let mut none = session(7, NOW - 9000, 600, State::Pending);
    none.account = None;
    let late = session(8, NOW - LATE - 1, 600, State::Pending);
    f.seed(
        &[
            ("7/r1", theirs),
            ("7/r2", inferred),
            ("7/r3", none),
            ("8/r1", late),
        ],
        &[],
    );
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    assert_eq!(f.send(&server).await, Reported::default());
    // Left for when their account is signed in.
    for key in ["7/r1", "7/r2", "7/r3"] {
        assert_eq!(f.get(key).state, State::Pending, "{key}");
    }
    assert_eq!(f.get("8/r1").state, State::Skipped(Skip::TooLate));
    assert!(f.get("8/r1").state.counts());
}

// — the carry —

#[tokio::test]
async fn the_seconds_left_over_go_with_the_next_session() {
    let f = fixture();
    f.seed(
        &[
            ("7/r1", session(7, NOW - 7200, 90, State::Pending)),
            ("7/r2", session(7, NOW - 3600, 90, State::Pending)),
        ],
        &[],
    );
    let server = MockServer::start().await;
    for (date, minutes) in [(NOW - 7200, 1), (NOW - 3600, 2)] {
        Mock::given(method("POST"))
            .and(body_json(
                serde_json::json!({"session_date": date, "time": minutes}),
            ))
            .respond_with(ResponseTemplate::new(201))
            .expect(1)
            .mount(&server)
            .await;
    }
    assert_eq!(f.send(&server).await.sent, vec![7, 7]);
    assert_eq!(f.carry("42/7"), 0);
    assert_eq!(f.get("7/r1").send.unwrap().carry_in, 0);
    assert_eq!(f.get("7/r2").send.unwrap().carry_in, 30);
}

#[tokio::test]
async fn a_report_not_taken_gives_the_carry_back() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 90, State::Pending))],
        &[("42/7", 40)],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 429, 1).await;
    f.send(&server).await;
    assert_eq!(f.get("7/r1").state, State::Pending);
    assert_eq!(f.carry("42/7"), 40);
}

#[tokio::test]
async fn a_report_that_may_have_landed_keeps_the_carry_taken() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 90, State::Pending))],
        &[("42/7", 40)],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 503, 1).await;
    f.send(&server).await;
    assert_eq!(f.get("7/r1").state, State::MaybeSent);
    assert_eq!(f.carry("42/7"), 10);
}

// — claims and crashes —

fn claimed_by(holder: Holder, gogid: u64, started: i64) -> Session {
    let mut s = session(gogid, started, 600, State::Sending);
    s.send = Some(Attempt {
        minutes: 10,
        carry_in: 0,
        at: NOW - 60,
        claimed_ms: (NOW - 60) * 1000,
        ended_ms: None,
        holder: Some(holder),
        status: None,
    });
    s
}

#[tokio::test]
async fn a_claim_whose_holder_is_gone_may_have_landed() {
    let f = fixture();
    f.seed(&[("7/r1", claimed_by(other(), 7, NOW - 3600))], &[]);
    let server = MockServer::start().await;
    answer(&server, 7, 201, 0).await;
    // `other()` is dead (or its pid was given to another process: another start).
    f.send_as(&server, &Tokens::new(&["t"]), only_me).await;
    let s = f.get("7/r1");
    assert_eq!(s.state, State::MaybeSent);
    assert_eq!(s.send.unwrap().holder, None);
}

#[tokio::test]
async fn a_live_holders_claim_is_left_alone_and_its_product_waits() {
    let f = fixture();
    f.seed(
        &[
            ("7/r1", claimed_by(other(), 7, NOW - 7200)),
            ("7/r2", session(7, NOW - 3600, 600, State::Pending)),
            ("8/r1", session(8, NOW - 3600, 600, State::Pending)),
        ],
        &[("42/7", 30)],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 201, 0).await;
    answer(&server, 8, 201, 1).await;
    let got = f.send_as(&server, &Tokens::new(&["t"]), both).await;
    assert_eq!(got.sent, vec![8]);
    assert_eq!(f.get("7/r1").state, State::Sending);
    assert_eq!(f.get("7/r2").state, State::Pending);
    // The busy product's carry wasn't touched.
    assert_eq!(f.carry("42/7"), 30);
}

#[test]
fn an_outcome_for_a_claim_no_longer_ours_changes_nothing() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 90, State::Pending))],
        &[("42/7", 40)],
    );
    let claim = f
        .sessions
        .claim(ME, &me(), NOW, only_me, &BTreeSet::new())
        .unwrap();
    assert_eq!(
        claim,
        Some(Claim {
            key: "7/r1".into(),
            gogid: 7,
            started: NOW - 3600,
            minutes: 2,
        })
    );
    // Taken for gone meanwhile (another sender settled it), then the next session of
    // the product claimed by another: the late `pending` outcome gives nothing back.
    let mut settled = f.get("7/r1");
    settled.state = State::MaybeSent;
    f.seed(&[("7/r1", settled)], &[("42/7", 7)]);
    f.sessions
        .settle("7/r1", &me(), Posted::Pending, NOW)
        .unwrap();
    assert_eq!(f.get("7/r1").state, State::MaybeSent);
    assert_eq!(f.carry("42/7"), 7);
    // GOG took it after all: that is known better than "maybe".
    f.sessions.settle("7/r1", &me(), Posted::Sent, NOW).unwrap();
    assert_eq!(f.get("7/r1").state, State::Sent);
}

#[test]
fn another_holders_claim_isnt_settled_by_us() {
    let f = fixture();
    f.seed(&[("7/r1", claimed_by(other(), 7, NOW - 3600))], &[]);
    f.sessions.settle("7/r1", &me(), Posted::Sent, NOW).unwrap();
    assert_eq!(f.get("7/r1").state, State::Sending);
}

#[test]
fn two_senders_at_once_claim_each_session_once() {
    let f = fixture();
    let sessions: Vec<(String, Session)> = (0..40)
        .map(|n| {
            (
                format!("{n}/r"),
                session(n, NOW - 3600 - n as i64, 600, State::Pending),
            )
        })
        .collect();
    let refs: Vec<(&str, Session)> = sessions
        .iter()
        .map(|(k, s)| (k.as_str(), s.clone()))
        .collect();
    f.seed(&refs, &[]);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let run = |s: Sessions, b: std::sync::Arc<std::sync::Barrier>, h: Holder| {
        std::thread::spawn(move || {
            b.wait();
            let mut keys = Vec::new();
            loop {
                // A store the other is changing is tried again.
                match s.claim(ME, &h, NOW, both, &BTreeSet::new()) {
                    Ok(Some(c)) => keys.push(c.key),
                    Ok(None) => break,
                    Err(e) if e.is::<Busy>() => std::thread::yield_now(),
                    Err(e) => panic!("{e:#}"),
                }
            }
            keys
        })
    };
    let a = run(f.sessions.clone(), barrier.clone(), me());
    let b = run(f.sessions.clone(), barrier, other());
    let mut all = a.join().unwrap();
    all.extend(b.join().unwrap());
    all.sort();
    let mut want: Vec<String> = sessions.into_iter().map(|(k, _)| k).collect();
    want.sort();
    assert_eq!(all, want);
}

#[tokio::test]
async fn no_report_starts_unless_its_whole_timeout_fits() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 201, 0).await;
    let http = crate::gog::http().unwrap();
    let uri = server.uri();
    let target = Target {
        base: &uri,
        timeout: std::time::Duration::from_secs(5),
        until: Some(std::time::Instant::now() + std::time::Duration::from_secs(4)),
    };
    let got = f
        .sessions
        .send_with(&http, &Tokens::new(&["t"]), &target, &me(), NOW, only_me)
        .await;
    assert!(got.stopped);
    assert_eq!(f.get("7/r1").state, State::Pending);
}

#[test]
fn a_report_fits_only_with_all_of_its_time_left() {
    let target = |left: u64| Target {
        base: "",
        timeout: std::time::Duration::from_secs(20),
        until: Some(std::time::Instant::now() + std::time::Duration::from_secs(left)),
    };
    assert!(!target(19).fits());
    assert!(target(25).fits());
    assert!(
        Target {
            base: "",
            timeout: std::time::Duration::from_secs(20),
            until: None
        }
        .fits()
    );
}

// — review round 1 —

#[tokio::test]
async fn a_product_gog_holds_back_waits_and_the_others_go_on() {
    for status in [403, 408] {
        let f = fixture();
        f.seed(
            &[
                ("7/r1", session(7, NOW - 9000, 600, State::Pending)),
                ("7/r2", session(7, NOW - 8000, 600, State::Pending)),
                ("8/r1", session(8, NOW - 3600, 600, State::Pending)),
            ],
            &[("42/7", 30)],
        );
        let server = MockServer::start().await;
        answer(&server, 7, status, 1).await;
        answer(&server, 8, 201, 1).await;
        let got = f.send(&server).await;
        assert_eq!(got.sent, vec![8], "{status}");
        assert_eq!(f.get("7/r1").state, State::Pending, "{status}");
        assert_eq!(f.get("7/r2").state, State::Pending, "{status}");
        assert_eq!(f.carry("42/7"), 30, "{status}");
    }
}

#[tokio::test]
async fn too_many_requests_stops_the_pass() {
    let f = fixture();
    f.seed(
        &[
            ("7/r1", session(7, NOW - 9000, 600, State::Pending)),
            ("8/r1", session(8, NOW - 3600, 600, State::Pending)),
        ],
        &[],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 429, 1).await;
    answer(&server, 8, 201, 0).await;
    assert!(f.send(&server).await.stopped);
}

#[tokio::test]
async fn a_rejected_report_gives_the_carry_back() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 90, State::Pending))],
        &[("42/7", 40)],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 400, 1).await;
    f.send(&server).await;
    assert_eq!(f.get("7/r1").state, State::Skipped(Skip::Rejected));
    assert_eq!(f.carry("42/7"), 40);
}

#[tokio::test]
async fn a_claim_that_cant_be_written_sends_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let dir = f.store().parent().unwrap().to_path_buf();
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
    // The store's folder can't take the new file: the claim isn't on disk.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(&server)
        .await;
    let got = f.send(&server).await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    assert!(got.stopped);
    assert!(got.failed.is_some());
    assert_eq!(f.get("7/r1").state, State::Pending);
}

#[tokio::test]
async fn what_was_sent_before_a_store_failure_is_still_told() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    f.seed(
        &[
            ("7/r1", session(7, NOW - 9000, 600, State::Pending)),
            ("8/r1", session(8, NOW - 3600, 600, State::Pending)),
        ],
        &[],
    );
    let dir = f.store().parent().unwrap().to_path_buf();
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
    let server = MockServer::start().await;
    // The first report taken, then the store can't be written any more.
    let locked = dir.clone();
    Mock::given(method("POST"))
        .and(path("/games/7/users/42/sessions"))
        .respond_with(ResponseTemplate::new(201))
        .expect(1)
        .mount(&server)
        .await;
    answer(&server, 8, 201, 0).await;
    let http = crate::gog::http().unwrap();
    let uri = server.uri();
    let target = Target {
        base: &uri,
        timeout: std::time::Duration::from_secs(5),
        until: None,
    };
    // Settle the first, then take the folder away before the next claim.
    let tokens = TokensThen {
        inner: Tokens::new(&["t"]),
        calls: std::sync::atomic::AtomicUsize::new(0),
        on_second: Box::new(move || {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        }),
    };
    let got = f
        .sessions
        .send_with(&http, &tokens, &target, &me(), NOW, only_me)
        .await;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    assert_eq!(got.sent, vec![7]);
    assert!(got.failed.is_some());
    assert_eq!(f.get("8/r1").state, State::Pending);
}

/// [`Tokens`], running `on_second` at the second session's ask for a token: the third
/// ask, after the first session's two (before its claim and before its report).
struct TokensThen {
    inner: Tokens,
    calls: std::sync::atomic::AtomicUsize,
    on_second: Box<dyn Fn() + Send + Sync>,
}

#[async_trait::async_trait]
impl TokenProvider for TokensThen {
    async fn bearer(&self) -> Result<String, AuthError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 2 {
            (self.on_second)();
        }
        self.inner.bearer().await
    }

    fn user_id(&self) -> Option<u64> {
        self.inner.user_id()
    }
}

#[tokio::test]
async fn a_store_another_is_changing_ends_the_pass_with_nothing_sent() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let lock = std::fs::File::options()
        .write(true)
        .open(f.store().with_file_name("sessions.json.lock"))
        .unwrap();
    lock.lock().unwrap();
    let server = MockServer::start().await;
    answer(&server, 7, 201, 0).await;
    let got = f.send(&server).await;
    drop(lock);
    assert!(got.stopped);
    assert_eq!(got.failed, None);
    assert_eq!(f.get("7/r1").state, State::Pending);
}

#[tokio::test]
async fn a_reused_pid_or_another_boot_is_not_the_holder() {
    // pid 200 is alive, but started at "7": not the claim's holder (started at "6").
    fn reused(pid: u32, start: &str) -> bool {
        pid == 100 || (pid == 200 && start == "7")
    }
    let f = fixture();
    f.seed(&[("7/r1", claimed_by(other(), 7, NOW - 3600))], &[]);
    let server = MockServer::start().await;
    answer(&server, 7, 201, 0).await;
    f.send_as(&server, &Tokens::new(&["t"]), reused).await;
    assert_eq!(f.get("7/r1").state, State::MaybeSent);

    // Alive by pid and start time, but of a boot before this one.
    let f = fixture();
    let mut before = other();
    before.boot = "a".into();
    f.seed(&[("7/r1", claimed_by(before, 7, NOW - 3600))], &[]);
    f.send_as(&server, &Tokens::new(&["t"]), both).await;
    assert_eq!(f.get("7/r1").state, State::MaybeSent);
}

/// The read and the pass of a command that loads the account (the CLI's), with
/// reporting on or off.
async fn pass(f: &Fixture, server: &MockServer, report: bool) -> Reported {
    let http = crate::gog::http().unwrap();
    let uri = server.uri();
    let target = Target {
        base: &uri,
        timeout: std::time::Duration::from_secs(5),
        until: None,
    };
    let (read, sent) = f
        .sessions
        .read_and_send_with(
            &http,
            &Tokens::new(&["t"]),
            report,
            &target,
            Some(me()),
            NOW,
            only_me,
        )
        .await;
    read.unwrap();
    sent
}

#[tokio::test]
async fn turning_reporting_off_takes_effect_with_commands_alone() {
    let f = fixture();
    f.write(7, "");
    // On: marked, then a session played, left waiting (GOG said later).
    let server = MockServer::start().await;
    answer(&server, 7, 429, 1).await;
    pass(&f, &server, true).await;
    f.seed(&[], &[("42/7", 30)]);
    f.append(7, &played(1, NOW - 3600, 600));
    let got = pass(&f, &server, true).await;
    assert!(got.stopped);
    let key = "7/a-1-1";
    assert_eq!(f.get(key).state, State::Pending);
    assert_eq!(f.carry("42/7"), 30);
    // Off: a command reads, and what waited is never sent; the carry goes too.
    let quiet = MockServer::start().await;
    answer(&quiet, 7, 201, 0).await;
    assert_eq!(pass(&f, &quiet, false).await, Reported::default());
    assert_eq!(f.get(key).state, State::Skipped(Skip::ReportingOff));
    assert_eq!(f.carry("42/7"), 0);
    // On again: nothing from before goes out.
    let got = pass(&f, &quiet, true).await;
    assert!(got.sent.is_empty());
    assert_eq!(f.get(key).state, State::Skipped(Skip::ReportingOff));
}

/// [`Tokens`] that take `delay` to answer.
struct SlowTokens {
    inner: Tokens,
    delay: std::time::Duration,
}

#[async_trait::async_trait]
impl TokenProvider for SlowTokens {
    async fn bearer(&self) -> Result<String, AuthError> {
        tokio::time::sleep(self.delay).await;
        self.inner.bearer().await
    }

    fn user_id(&self) -> Option<u64> {
        self.inner.user_id()
    }
}

#[tokio::test]
async fn the_time_a_token_takes_counts_before_the_claim() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[("42/7", 30)],
    );
    let server = MockServer::start().await;
    answer(&server, 7, 201, 0).await;
    let http = crate::gog::http().unwrap();
    let uri = server.uri();
    let send = |delay: u64| {
        let (http, uri) = (&http, &uri);
        let f = &f;
        async move {
            let target = Target {
                base: uri,
                timeout: std::time::Duration::from_secs(2),
                until: Some(std::time::Instant::now() + std::time::Duration::from_secs(3)),
            };
            let tokens = SlowTokens {
                inner: Tokens::new(&["t"]),
                delay: std::time::Duration::from_millis(delay),
            };
            f.sessions
                .send_with(http, &tokens, &target, &me(), NOW, only_me)
                .await
        }
    };
    // A token got in time, but too late for a whole report: nothing is claimed.
    assert!(send(1500).await.stopped);
    // A token that doesn't come within what is left: the same.
    assert!(send(5000).await.stopped);
    assert_eq!(f.get("7/r1").state, State::Pending);
    assert_eq!(f.get("7/r1").send, None);
    assert_eq!(f.carry("42/7"), 30);
}

#[tokio::test]
async fn a_report_taken_is_told_even_when_its_outcome_cant_be_written() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    // GOG takes it, and meanwhile another holds the store until the settle gives up.
    let lock_path = f.store().with_file_name("sessions.json.lock");
    let held: std::sync::Arc<Mutex<Option<std::fs::File>>> = Default::default();
    let holding = held.clone();
    Mock::given(method("POST"))
        .and(path("/games/7/users/42/sessions"))
        .respond_with(move |_: &Request| {
            let lock = std::fs::File::options()
                .write(true)
                .open(&lock_path)
                .unwrap();
            lock.lock().unwrap();
            *holding.lock().unwrap() = Some(lock);
            ResponseTemplate::new(201)
        })
        .expect(1)
        .mount(&server)
        .await;
    let got = f.send(&server).await;
    held.lock().unwrap().take();
    assert_eq!(got.sent, vec![7]);
    assert!(got.stopped);
    assert!(got.failed.is_some());
    // Still claimed: it becomes `maybe_sent` once this holder is gone, never resent.
    assert_eq!(f.get("7/r1").state, State::Sending);
}

#[test]
fn a_report_that_went_out_is_dated_when_it_ended() {
    let f = fixture();
    f.seed(
        &[("7/r1", session(7, NOW - 3600, 120, State::Pending))],
        &[],
    );
    f.sessions
        .claim(ME, &me(), NOW, only_me, &BTreeSet::new())
        .unwrap()
        .expect("a claim");
    let before = unix_now_ms();
    let claimed = f.get("7/r1").send.unwrap();
    assert_eq!((claimed.at, claimed.ended_ms), (NOW, None));
    // Stamped by the wall clock in milliseconds, not the pass's whole seconds.
    assert!(claimed.claimed_ms > 0 && claimed.claimed_ms <= before);
    f.sessions
        .settle("7/r1", &me(), Posted::Sent, NOW + 5)
        .unwrap();
    let send = f.get("7/r1").send.unwrap();
    assert_eq!((send.at, send.claimed_ms), (NOW + 5, claimed.claimed_ms));
    // The end is taken as it is settled, after GOG answered.
    assert!(send.ended_ms.is_some_and(|ended| ended >= before));
}

#[test]
fn the_claims_a_cut_off_pass_left_become_maybe_sent() {
    let f = fixture();
    f.seed(
        &[
            ("7/r1", claimed_by(me(), 7, NOW - 3600)),
            ("8/r1", claimed_by(other(), 8, NOW - 3600)),
            ("9/r1", session(9, NOW - 3600, 120, State::Pending)),
        ],
        &[],
    );
    let before = unix_now_ms();
    assert_eq!(f.sessions.give_up_claims_of(&me(), NOW + 9).unwrap(), 1);
    let ours = f.get("7/r1");
    assert_eq!(ours.state, State::MaybeSent);
    let send = ours.send.unwrap();
    assert_eq!((send.holder, send.at), (None, NOW + 9));
    assert!(send.ended_ms.is_some_and(|ended| ended >= before));
    // Another's claim and a waiting session are not this pass's.
    assert_eq!(f.get("8/r1").state, State::Sending);
    assert_eq!(f.get("9/r1").state, State::Pending);
}

/// What a command that loads the account does while a game has been played for over
/// 10 minutes: the launcher still runs, so its start waits, and the session counts
/// whole once it has ended. Reporting is off: nothing goes to GOG.
#[tokio::test]
async fn a_command_during_play_does_not_settle_the_session() {
    let f = fixture();
    let now = unix_now();
    let (from, pid) = (now - 3600, std::process::id());
    let run = format!("a-{from}-{pid}");
    f.write(
        7,
        &format!("S {run} {from} {pid} {} {ME} mono:100 -\n", my_start()),
    );
    f.touch(7, from);
    let http = crate::gog::http().unwrap();
    let tokens = Tokens::new(&["t"]);
    let read = async || {
        let (read, sent) = f.sessions.read_and_send(&http, &tokens, false, None).await;
        read.unwrap();
        assert!(sent.sent.is_empty());
    };
    read().await;
    assert!(f.sessions.all().is_empty(), "{:?}", f.sessions.all());
    f.append(7, &format!("E {run} mono:3700\n"));
    read().await;
    let kept = f.get(&format!("7/{run}"));
    assert_eq!((kept.secs, kept.state.counts()), (3600, true), "{kept:?}");
}

/// Where a process can't be told apart (macOS), what waits is neither claimed nor sent.
#[tokio::test]
async fn without_a_holder_nothing_is_claimed_or_sent() {
    #[cfg(target_os = "macos")]
    assert_eq!(Holder::this_process(), None);
    let f = fixture();
    f.seed(
        &[("7/a-1-1", session(7, NOW - 3600, 600, State::Pending))],
        &[],
    );
    let server = MockServer::start().await;
    let uri = server.uri();
    let target = Target {
        base: &uri,
        timeout: std::time::Duration::from_secs(5),
        until: None,
    };
    let http = crate::gog::http().unwrap();
    let tokens = Tokens::new(&["t"]);
    let (read, sent) = f
        .sessions
        .read_and_send_with(&http, &tokens, true, &target, None, NOW, launcher_alive)
        .await;
    read.unwrap();
    assert!(sent.sent.is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(f.get("7/a-1-1").state, State::Pending);
}
