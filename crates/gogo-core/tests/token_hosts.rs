//! Outside gogo-core's unit tests, a mock server gets the token only once a test has
//! named it.

use gogo::gog::error::ApiError;
use gogo::gog::{downlink, http, trust};

#[tokio::test]
async fn a_loopback_server_gets_the_token_only_once_named() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_string(r#"{"downlink":"d","checksum":"c"}"#),
        )
        .mount(&server)
        .await;
    let http = http().unwrap();
    let address = format!("{}/x", server.uri());

    let refused = downlink::resolve(&http, "t", &address).await;
    assert!(matches!(refused, Err(ApiError::UntrustedUrl(_))));
    assert!(server.received_requests().await.unwrap().is_empty());

    trust::allow_mock_server(&server.uri());
    downlink::resolve(&http, "t", &address).await.unwrap();
}
