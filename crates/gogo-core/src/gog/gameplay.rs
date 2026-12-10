//! GOG's playtime of a game (`docs/24-gog-playtime.md` §2.1; design 25 §7, "As built:
//! GOG's playtime").
//!
//! One read per game: `GET gameplay.gog.com/games/<product>/users/<user>/sessions`,
//! with the account's token, answers `{"time_sum": <minutes>}`. A game never played is
//! `0`, not a 404. gog-warp has no such call, so it lives here.

use serde::Deserialize;

use crate::gog::error::ApiError;
use crate::gog::trust::get_with_bearer;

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
    async fn the_minutes_are_gogs_time_sum() {
        let server = answering(200, r#"{"time_sum": 12180}"#).await;
        assert_eq!(ask(&server).await.unwrap(), 12180);
    }

    #[tokio::test]
    async fn a_game_never_played_is_zero() {
        let server = answering(200, r#"{"time_sum": 0}"#).await;
        assert_eq!(ask(&server).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn fields_gog_may_add_are_ignored() {
        let server = answering(200, r#"{"time_sum": 5, "sessions": []}"#).await;
        assert_eq!(ask(&server).await.unwrap(), 5);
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
}
