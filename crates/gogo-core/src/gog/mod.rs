//! GOG API clients; all serde types live here (`docs/design/01` §1).
//!
//! Endpoints (live-verified 2026-10-08, docs/11):
//! - embed API: `https://embed.gog.com` (Bearer) — games library (`getFilteredProducts`)
//! - catalog:   `https://api.gog.com/products?ids=…` (Bearer) — batch product JSON
//! - checksum:  public CDN XML — no auth (`docs/design/04` §2)
//! - gameplay:  `https://gameplay.gog.com` (Bearer) — a game's playtime (docs/24)

pub mod build_hint;
pub mod build_manifest;
pub mod builds;
pub mod builds_report;
pub mod cache_upgrade;
pub mod catalog;
pub mod checksum;
pub mod content;
pub mod depot;
pub mod dlc;
pub mod dlc_filter;
pub mod downlink;
pub mod endpoints;
pub mod error;
pub mod gameplay;
pub mod lane;
pub mod language;
pub mod lay;
pub mod library;
pub mod materialize;
pub mod overview;
pub mod trust;

pub const EMBED_BASE: &str = "https://embed.gog.com";
pub const API_BASE: &str = "https://api.gog.com";

/// Shared client factory: UA, timeouts, rustls, no gzip (`docs/design/01` §1;
/// retry/timeout policy in `docs/design/07` §3).
pub fn http() -> reqwest::Result<reqwest::Client> {
    http_builder().build()
}

/// A client for token requests made where gog-warp's client is the one at hand:
/// gogo's own, for its redirect rule, with that client's timeouts.
pub(crate) fn http_beside_gog_warp() -> reqwest::Result<reqwest::Client> {
    http_builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .read_timeout(std::time::Duration::from_secs(10))
        .build()
}

fn http_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("gogo/", env!("CARGO_PKG_VERSION")))
        .redirect(trust::redirect_policy())
}
