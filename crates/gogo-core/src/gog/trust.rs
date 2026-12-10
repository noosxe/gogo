//! Where the GOG sign-in may be sent (design 02 §5).
//!
//! An address can come from catalog data, the on-disk cache of it included, so
//! every request with the account's bearer token is built here, and redirects of
//! such a request are held to the same rule.

use reqwest::{RequestBuilder, Url, redirect};

use crate::gog::error::ApiError;

/// GOG's API hosts, matched whole: no other name under `gog.com` gets the token.
const TOKEN_HOSTS: [&str; 4] = [
    "api.gog.com",
    "embed.gog.com",
    "content-system.gog.com",
    "gameplay.gog.com",
];

/// Whether `url` is https on one of [`TOKEN_HOSTS`], with no user, password or
/// port of its own.
fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some_and(|h| TOKEN_HOSTS.contains(&h))
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

/// `address`, parsed, when the token may go to it. The refusal names the scheme and
/// host only.
fn token_url(address: &str) -> Result<Url, ApiError> {
    let Ok(url) = Url::parse(address) else {
        return Err(ApiError::UntrustedUrl("an unreadable address".into()));
    };
    if allowed(&url) {
        return Ok(url);
    }
    let host = url.host_str().unwrap_or_default();
    Err(ApiError::UntrustedUrl(format!("{}://{host}", url.scheme())))
}

/// A test's mock server: plain http on `127.0.0.1`. gogo-core's own unit tests may
/// use any port; another test names its server with `allow_mock_server`. A release
/// build has neither.
fn mock_server(url: &Url) -> bool {
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port_or_known_default().is_some_and(mock_port)
}

#[cfg(feature = "test-util")]
static MOCK_PORTS: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());

/// Let the token go to the mock server at `base`, for the tests of other crates and
/// integration tests.
#[cfg(feature = "test-util")]
pub fn allow_mock_server(base: &str) {
    if let Some(port) = Url::parse(base)
        .ok()
        .and_then(|url| url.port_or_known_default())
    {
        MOCK_PORTS.lock().expect("mock ports").push(port);
    }
}

#[cfg(feature = "test-util")]
fn mock_port(port: u16) -> bool {
    cfg!(test) || MOCK_PORTS.lock().expect("mock ports").contains(&port)
}

#[cfg(not(feature = "test-util"))]
fn mock_port(_: u16) -> bool {
    cfg!(test)
}

/// A `GET` of `address` with the account's token. The request goes to the parsed
/// address, so the one checked is the one contacted.
pub(crate) fn get_with_bearer(
    http: &reqwest::Client,
    address: &str,
    bearer: &str,
) -> Result<RequestBuilder, ApiError> {
    let url = match Url::parse(address) {
        Ok(url) if mock_server(&url) => url,
        _ => token_url(address)?,
    };
    Ok(http.get(url).bearer_auth(bearer))
}

/// A `POST` to `address` with the account's token, under the same rule as
/// [`get_with_bearer`].
pub(crate) fn post_with_bearer(
    http: &reqwest::Client,
    address: &str,
    bearer: &str,
) -> Result<RequestBuilder, ApiError> {
    let url = match Url::parse(address) {
        Ok(url) if mock_server(&url) => url,
        _ => token_url(address)?,
    };
    Ok(http.post(url).bearer_auth(bearer))
}

/// Whether a redirect to `next` is followed, in a chain that began at `first`.
fn follows(first: &Url, next: &Url) -> bool {
    let trusted = |url: &Url| allowed(url) || mock_server(url);
    !trusted(first) || trusted(next)
}

/// The redirect rule of every client that sends the token: a chain that began at a
/// token address never leaves them, and the 3xx comes back as the answer. Other
/// chains are followed as usual.
///
/// reqwest's own rule is not enough: it drops `Authorization` when a hop changes
/// host, and sends it again on the next hop that stays on that other host.
pub fn redirect_policy() -> redirect::Policy {
    redirect::Policy::custom(|attempt| {
        let leaves = attempt
            .previous()
            .first()
            .is_some_and(|first| !follows(first, attempt.url()));
        if leaves {
            attempt.stop()
        } else {
            redirect::Policy::default().redirect(attempt)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn gogs_api_hosts_get_the_token() {
        for address in [
            "https://api.gog.com/products/7/downlink/installer/en1installer0",
            "https://embed.gog.com/user/data/games",
            "https://content-system.gog.com/products/7/secure_link",
            "https://gameplay.gog.com/games/7/users/42/sessions",
            "https://api.gog.com:443/products/7",
            "HTTPS://API.GOG.COM/products/7",
        ] {
            assert!(token_url(address).is_ok(), "{address}");
        }
    }

    #[test]
    fn nothing_else_gets_the_token() {
        for address in [
            "http://api.gog.com/products/7",
            "https://example.com/products/7",
            "https://gog.com.example.com/",
            "https://api.gog.com.example.com/",
            "https://examplegog.com/",
            "https://exampleapi.gog.com/",
            "https://gog.com/",
            "https://cdn.gog.com/",
            "http://gameplay.gog.com/games/7/users/42/sessions",
            "https://gameplay.gog.com.example.com/",
            "https://api.gog.com./",
            // A Cyrillic `о`.
            "https://api.g\u{43e}g.com/",
            "https://user@api.gog.com/",
            "https://user:secret@api.gog.com/",
            "https://:secret@api.gog.com/",
            "https://api.gog.com@example.com/",
            "https://example.com\\@api.gog.com/",
            "https://api.gog.com:8443/",
            "https://127.0.0.1/",
            "http://192.0.2.1/",
            "https://[::1]/",
            "ftp://api.gog.com/",
            "api.gog.com/products",
        ] {
            assert!(
                matches!(token_url(address), Err(ApiError::UntrustedUrl(_))),
                "{address}"
            );
        }
    }

    #[test]
    fn a_post_takes_the_token_only_where_a_get_does() {
        let http = crate::gog::http().unwrap();
        let built = post_with_bearer(
            &http,
            "https://gameplay.gog.com/games/7/users/42/sessions",
            "t",
        )
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(built.method(), reqwest::Method::POST);
        assert_eq!(built.headers()["authorization"], "Bearer t");
        for address in ["https://example.com/sessions", "http://gameplay.gog.com/x"] {
            assert!(
                matches!(
                    post_with_bearer(&http, address, "t"),
                    Err(ApiError::UntrustedUrl(_))
                ),
                "{address}"
            );
        }
    }

    #[test]
    fn a_refusal_names_no_more_than_the_scheme_and_host() {
        let refused = token_url("http://who:secret@example.com:81/path?token=hidden")
            .unwrap_err()
            .to_string();
        assert!(refused.contains("http://example.com,"), "{refused}");
        assert!(refused.contains("gogo list --refresh"), "{refused}");
        for part in ["who", "secret", "81", "path", "hidden"] {
            assert!(!refused.contains(part), "{part}: {refused}");
        }
    }

    #[test]
    fn only_a_chain_from_a_token_address_is_held_to_them() {
        let api = url("https://api.gog.com/a");
        assert!(follows(&api, &url("https://embed.gog.com/b")));
        assert!(!follows(&api, &url("https://example.com/b")));
        assert!(!follows(&api, &url("http://api.gog.com/b")));
        let cdn = url("https://gog-cdn-fastly.gog.com/a");
        assert!(follows(&cdn, &url("https://example.com/b")));
    }

    async fn redirect_to(server: &MockServer, from: &str, to: &str) {
        Mock::given(path(from))
            .respond_with(ResponseTemplate::new(302).insert_header("location", to))
            .mount(server)
            .await;
    }

    /// The same server under a name the mock exception does not cover.
    fn by_name(server: &MockServer) -> String {
        format!("http://localhost:{}", server.address().port())
    }

    #[tokio::test]
    async fn a_later_hop_to_another_host_is_refused() {
        for http in [crate::gog::http(), crate::gog::http_beside_gog_warp()] {
            let (first, other) = (MockServer::start().await, MockServer::start().await);
            redirect_to(&first, "/a", "/b").await;
            redirect_to(&first, "/b", &format!("{}/c", by_name(&other))).await;

            let address = format!("{}/a", first.uri());
            let request = get_with_bearer(&http.unwrap(), &address, "t").unwrap();
            let got = request.send().await.unwrap();

            assert_eq!(got.status().as_u16(), 302);
            assert_eq!(first.received_requests().await.unwrap().len(), 2);
            assert!(other.received_requests().await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn another_chain_is_followed() {
        let (first, other) = (MockServer::start().await, MockServer::start().await);
        redirect_to(&first, "/a", &format!("{}/b", other.uri())).await;
        Mock::given(path("/b"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&other)
            .await;

        let http = crate::gog::http().unwrap();
        let got = http.get(format!("{}/a", by_name(&first))).send().await;

        assert_eq!(got.unwrap().status().as_u16(), 200);
    }
}
