//! GOG's playtime of a game (`docs/24-gog-playtime.md` §2.1; design 25 §7, "As built:
//! GOG's playtime").
//!
//! One read per game: `GET gameplay.gog.com/games/<product>/users/<user>/sessions`,
//! with the account's token, answers `{"time_sum": <minutes>}`. A game never played is
//! `0`, not a 404. gog-warp has no such call, so it lives here.
//!
//! One report per play session: `POST` to the same address with
//! `{"session_date": <unix start>, "time": <whole minutes>}`, answered `201`
//! (`docs/24-gog-playtime.md` §3, §8.3). It isn't idempotent: [`report`] says whether
//! GOG may have taken a session, and a session it may have taken is never sent again.

use serde::Deserialize;

use crate::gog::error::ApiError;
use crate::gog::trust::{get_with_bearer, post_with_bearer};

pub const GAMEPLAY_BASE: &str = "https://gameplay.gog.com";

/// The answer: the sum of the account's sessions of the game, in minutes.
#[derive(Debug, Deserialize)]
struct Sessions {
    time_sum: u64,
}

/// The minutes the account `user_id` played `product_id`, as GOG counts them: every
/// session any client reported, on any machine.
pub async fn playtime(
    http: &reqwest::Client,
    bearer: &str,
    user_id: u64,
    product_id: u64,
) -> Result<u64, ApiError> {
    playtime_at(http, bearer, user_id, product_id, GAMEPLAY_BASE).await
}

pub(crate) async fn playtime_at(
    http: &reqwest::Client,
    bearer: &str,
    user_id: u64,
    product_id: u64,
    base: &str,
) -> Result<u64, ApiError> {
    let url = format!("{base}/games/{product_id}/users/{user_id}/sessions");
    let request = get_with_bearer(http, &url, bearer)?;
    let resp = ApiError::check(request.send().await?).await?;
    let parsed: Sessions = resp.json().await.map_err(ApiError::decode)?;
    Ok(parsed.time_sum)
}

/// How long a report may take, connecting included: then it may have been taken.
pub const REPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// What became of a report (`docs/24-gog-playtime.md` §8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Posted {
    /// 201: GOG took it.
    Sent,
    /// GOG didn't take it (not reached, or it said to try later): it may be sent again.
    Pending,
    /// GOG didn't take it and said no for now (403, 408): it may be sent again, and
    /// the rest of the product's sessions wait too.
    Held,
    /// The token was refused (401): not taken.
    Unauthorized,
    /// GOG rejected it (400, another 4xx): never sent again.
    Rejected(u16),
    /// It may have been taken (a timeout, a reset after the request went out, a server
    /// error, an answer nobody expects): never sent again (D5).
    MaybeSent,
}

/// Report a session of `product_id` played by `user_id`: started at `session_date`
/// (Unix seconds), `minutes` long.
pub async fn report(
    http: &reqwest::Client,
    bearer: &str,
    user_id: u64,
    product_id: u64,
    session_date: i64,
    minutes: u64,
) -> Posted {
    report_at(
        http,
        bearer,
        user_id,
        product_id,
        (session_date, minutes),
        GAMEPLAY_BASE,
        REPORT_TIMEOUT,
    )
    .await
}

pub(crate) async fn report_at(
    http: &reqwest::Client,
    bearer: &str,
    user_id: u64,
    product_id: u64,
    (session_date, minutes): (i64, u64),
    base: &str,
    timeout: std::time::Duration,
) -> Posted {
    let url = format!("{base}/games/{product_id}/users/{user_id}/sessions");
    // Refused before anything went out.
    let Ok(request) = post_with_bearer(http, &url, bearer) else {
        return Posted::Pending;
    };
    let body = serde_json::json!({ "session_date": session_date, "time": minutes });
    let sent = request.json(&body).timeout(timeout).send().await;
    match sent {
        Ok(resp) => {
            let redirected = resp.url().as_str() != url;
            answered(resp.status().as_u16(), redirected)
        }
        Err(e) => failed(e.is_timeout(), e.is_connect(), e.is_builder()),
    }
}

/// An answer's outcome. A redirect followed means the answer is another address's:
/// only a 201 is taken at its word.
fn answered(status: u16, redirected: bool) -> Posted {
    match status {
        201 => Posted::Sent,
        _ if redirected => Posted::MaybeSent,
        401 => Posted::Unauthorized,
        403 | 408 => Posted::Held,
        429 => Posted::Pending,
        400..=499 => Posted::Rejected(status),
        _ => Posted::MaybeSent,
    }
}

/// A failure's outcome. Every timeout may have been after the request went out: HTTP
/// clients don't tell the kinds apart reliably. A connect error, or a request never
/// built, sent nothing.
fn failed(timeout: bool, connect: bool, builder: bool) -> Posted {
    if timeout {
        Posted::MaybeSent
    } else if connect || builder {
        Posted::Pending
    } else {
        Posted::MaybeSent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn answering(status: u16, body: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/games/7/users/42/sessions"))
            .and(header("authorization", "Bearer t"))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    async fn ask(server: &MockServer) -> Result<u64, ApiError> {
        let http = crate::gog::http().unwrap();
        playtime_at(&http, "t", 42, 7, &server.uri()).await
    }

    #[tokio::test]
    async fn the_sum_is_read_from_gogs_answer() {
        for (case, body, want) in [
            (
                "the minutes are gogs time sum",
                r#"{"time_sum": 12180}"#,
                12180,
            ),
            ("a game never played is zero", r#"{"time_sum": 0}"#, 0),
            (
                "fields gog may add are ignored",
                r#"{"time_sum": 5, "sessions": []}"#,
                5,
            ),
        ] {
            let server = answering(200, body).await;
            assert_eq!(ask(&server).await.unwrap(), want, "{case}");
        }
    }

    #[tokio::test]
    async fn a_refused_token_is_unauthorized() {
        let server = answering(401, "").await;
        assert!(matches!(ask(&server).await, Err(ApiError::Unauthorized)));
    }

    #[tokio::test]
    async fn a_server_error_is_its_status() {
        let server = answering(503, "").await;
        assert!(matches!(
            ask(&server).await,
            Err(ApiError::Status { status: 503, .. })
        ));
    }

    #[tokio::test]
    async fn an_answer_without_the_sum_is_an_error() {
        for body in [r#"{}"#, r#"{"time_sum": -1}"#, "not json"] {
            let server = answering(200, body).await;
            assert!(ask(&server).await.is_err(), "{body}");
        }
    }

    #[tokio::test]
    async fn the_real_host_gets_the_token() {
        // Built, not sent: the address passes the token rule.
        let http = crate::gog::http().unwrap();
        let url = format!("{GAMEPLAY_BASE}/games/7/users/42/sessions");
        assert!(get_with_bearer(&http, &url, "t").is_ok());
    }
    async fn post_answering(template: ResponseTemplate) -> MockServer {
        use wiremock::matchers::body_json;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/games/7/users/42/sessions"))
            .and(header("authorization", "Bearer t"))
            .and(header("content-type", "application/json"))
            .and(body_json(
                serde_json::json!({"session_date": 1_765_000_000, "time": 61}),
            ))
            .respond_with(template)
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    async fn post_to(base: &str, timeout: std::time::Duration) -> Posted {
        let http = crate::gog::http().unwrap();
        report_at(&http, "t", 42, 7, (1_765_000_000, 61), base, timeout).await
    }

    async fn post(server: &MockServer) -> Posted {
        post_to(&server.uri(), REPORT_TIMEOUT).await
    }

    #[tokio::test]
    async fn every_answer_has_its_outcome() {
        let rows: &[(u16, Posted)] = &[
            (201, Posted::Sent),
            (429, Posted::Pending),
            (408, Posted::Held),
            (403, Posted::Held),
            (401, Posted::Unauthorized),
            (400, Posted::Rejected(400)),
            (404, Posted::Rejected(404)),
            (422, Posted::Rejected(422)),
            (500, Posted::MaybeSent),
            (502, Posted::MaybeSent),
            (503, Posted::MaybeSent),
            (504, Posted::MaybeSent),
            (200, Posted::MaybeSent),
            (204, Posted::MaybeSent),
            (304, Posted::MaybeSent),
            (599, Posted::MaybeSent),
        ];
        for &(status, want) in rows {
            let server = post_answering(ResponseTemplate::new(status)).await;
            assert_eq!(post(&server).await, want, "{status}");
        }
    }

    #[tokio::test]
    async fn a_slow_answer_may_have_been_taken() {
        let server =
            post_answering(ResponseTemplate::new(201).set_delay(std::time::Duration::from_secs(5)))
                .await;
        let got = post_to(&server.uri(), std::time::Duration::from_millis(200)).await;
        assert_eq!(got, Posted::MaybeSent);
    }

    #[tokio::test]
    async fn nothing_listening_sent_nothing() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert_eq!(post_to(&base, REPORT_TIMEOUT).await, Posted::Pending);
    }

    #[tokio::test]
    async fn a_reset_after_the_request_went_out_may_have_been_taken() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            // The whole request, then the connection dropped unanswered.
            let mut buf = vec![0; 4096];
            let mut seen = Vec::new();
            while !String::from_utf8_lossy(&seen).contains("\"time\"") {
                let n = conn.read(&mut buf).await.unwrap();
                assert!(n > 0, "the request ended early");
                seen.extend_from_slice(&buf[..n]);
            }
        });
        assert_eq!(post_to(&base, REPORT_TIMEOUT).await, Posted::MaybeSent);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn an_answer_after_a_redirect_is_not_taken_at_its_word() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/games/7/users/42/sessions"))
            .respond_with(ResponseTemplate::new(307).insert_header("location", "/elsewhere"))
            .mount(&server)
            .await;
        Mock::given(path("/elsewhere"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        assert_eq!(post(&server).await, Posted::MaybeSent);
    }

    #[test]
    fn failures_before_the_request_went_out_are_pending_and_every_timeout_is_not() {
        assert_eq!(failed(true, true, false), Posted::MaybeSent);
        assert_eq!(failed(true, false, false), Posted::MaybeSent);
        assert_eq!(failed(false, true, false), Posted::Pending);
        assert_eq!(failed(false, false, true), Posted::Pending);
        assert_eq!(failed(false, false, false), Posted::MaybeSent);
    }

    #[test]
    fn a_201_after_a_redirect_is_sent() {
        assert_eq!(answered(201, true), Posted::Sent);
        assert_eq!(answered(401, true), Posted::MaybeSent);
    }

    #[tokio::test]
    async fn a_report_to_another_host_is_never_made() {
        let http = crate::gog::http().unwrap();
        let got = report_at(
            &http,
            "t",
            42,
            7,
            (1, 1),
            "https://example.com",
            REPORT_TIMEOUT,
        )
        .await;
        assert_eq!(got, Posted::Pending);
        // Refused by the host rule before any connection, not by a failed one.
        let refused = post_with_bearer(&http, "https://example.com/games/7/users/42/sessions", "t");
        assert!(matches!(refused, Err(ApiError::UntrustedUrl(_))));
    }
}
