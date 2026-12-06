//! Games-only library via `getFilteredProducts` (`docs/design/03` §1; review A1).
//!
//! Decision (2026-10-09): the paged `mediaType=1` query is the canonical library —
//! always live, never cached, games only. DLCs never appear here; they enter via their
//! parent game's `expanded_dlcs` (catalog detail). Hidden games are excluded by the
//! default query (live-checked: no surfacing param exists), so the listing matches the
//! GOG web default view; `isHidden` is parsed purely defensively.

use serde::Deserialize;
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::gog::EMBED_BASE;
use crate::gog::catalog::Os;
use crate::gog::error::ApiError;
use crate::gog::trust::get_with_bearer;

/// One library row from `getFilteredProducts` (camelCase live shape).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryProduct {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub slug: Option<String>,
    /// Hidden metadata ships with every page; v1 shows the default (visible) view.
    #[serde(default)]
    pub is_hidden: bool,
    #[serde(default)]
    pub is_game: bool,
    /// The systems the store lists the game for, from `worksOn`
    /// (`{"Windows": bool, "Mac": bool, "Linux": bool}`). Empty when the row has no
    /// such field or it has another shape: a row is never refused over it.
    #[serde(default, deserialize_with = "works_on")]
    pub works_on: Vec<Os>,
}

/// `worksOn`'s true keys, in the order Windows, Mac, Linux. Anything else is no
/// systems: values that aren't `true` are skipped, however deep, so the row parses.
fn works_on<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Os>, D::Error> {
    d.deserialize_any(WorksOn)
}

/// The systems of a `worksOn` object; any other value is none.
struct WorksOn;

/// Whether a value is `true`; any other value is skipped.
struct IsTrue(bool);

/// Skips what a sequence or a map holds, without building it.
fn skip_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn skip_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

/// The visitor methods of a value that is not the one wanted: each gives `$none`.
macro_rules! anything_else {
    ($none:expr) => {
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok($none)
        }
        fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            IgnoredAny::deserialize(d)?;
            Ok($none)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            skip_seq(seq)?;
            Ok($none)
        }
    };
}

impl<'de> Visitor<'de> for WorksOn {
    type Value = Vec<Os>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any value")
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Vec<Os>, E> {
        Ok(Vec::new())
    }

    anything_else!(Vec::new());

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<Os>, A::Error> {
        let mut on = [false; 3];
        while let Some(key) = map.next_key::<String>()? {
            let slot = ["Windows", "Mac", "Linux"].iter().position(|k| *k == key);
            let yes = map.next_value::<IsTrue>()?.0;
            if let Some(slot) = slot {
                on[slot] |= yes;
            }
        }
        Ok([Os::Windows, Os::Mac, Os::Linux]
            .into_iter()
            .zip(on)
            .filter_map(|(os, yes)| yes.then_some(os))
            .collect())
    }
}

impl<'de> Deserialize<'de> for IsTrue {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(IsTrueVisitor)
    }
}

struct IsTrueVisitor;

impl<'de> Visitor<'de> for IsTrueVisitor {
    type Value = IsTrue;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("any value")
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<IsTrue, E> {
        Ok(IsTrue(b))
    }

    anything_else!(IsTrue(false));

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<IsTrue, A::Error> {
        skip_map(map)?;
        Ok(IsTrue(false))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LibraryPage {
    page: u32,
    total_pages: u32,
    #[serde(default)]
    total_products: u32,
    #[serde(default)]
    products: Vec<LibraryProduct>,
}

/// Walk every page of the games library (`mediaType=1`, sorted by title).
///
/// `bearer` is used per request (review B2): the caller (gog-warp-backed auth) supplies
/// the current access token; the 401 path lives upstream as a safety net.
pub async fn list_games(
    http: &reqwest::Client,
    bearer: &str,
) -> Result<Vec<LibraryProduct>, ApiError> {
    list_games_at(http, bearer, EMBED_BASE).await
}

/// Base-parameterized variant (wiremock tests point it at a local server).
pub(crate) async fn list_games_at(
    http: &reqwest::Client,
    bearer: &str,
    base: &str,
) -> Result<Vec<LibraryProduct>, ApiError> {
    let mut all = Vec::new();
    let mut page: u32 = 1;
    loop {
        let url =
            format!("{base}/account/getFilteredProducts?mediaType=1&sortBy=title&page={page}");
        let request = get_with_bearer(http, &url, bearer)?;
        let resp = ApiError::check(request.send().await?).await?;
        let parsed: LibraryPage = resp.json().await.map_err(ApiError::decode)?;

        // Default query excludes hidden games; filter defensively anyway (A1 decision).
        all.extend(parsed.products.into_iter().filter(|p| !p.is_hidden));

        if page >= parsed.total_pages.max(1) {
            break;
        }
        page += 1;
    }
    Ok(all)
}

/// `/user/data/games` — every owned product id (games, DLC, packs, goodie products).
#[derive(Debug, Deserialize)]
struct OwnedIds {
    #[serde(default)]
    owned: Vec<u64>,
}

/// Every product id the account owns (design 17 §6). Always live, never cached.
pub async fn owned_ids(http: &reqwest::Client, bearer: &str) -> Result<Vec<u64>, ApiError> {
    owned_ids_at(http, bearer, EMBED_BASE).await
}

pub(crate) async fn owned_ids_at(
    http: &reqwest::Client,
    bearer: &str,
    base: &str,
) -> Result<Vec<u64>, ApiError> {
    let url = format!("{base}/user/data/games");
    let request = get_with_bearer(http, &url, bearer)?;
    let resp = ApiError::check(request.send().await?).await?;
    let parsed: OwnedIds = resp.json().await.map_err(ApiError::decode)?;
    Ok(parsed.owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page_json(page: u32, total_pages: u32, ids: &[(&str, bool)]) -> String {
        let products: Vec<String> = ids
            .iter()
            .map(|(id, hidden)| {
                format!(
                    r#"{{"id": {id}, "title": "Game {id}", "slug": "game_{id}",
                        "isHidden": {hidden}, "isGame": true}}"#
                )
            })
            .collect();
        format!(
            r#"{{"page": {page}, "totalPages": {total_pages}, "totalProducts": 4,
                "products": [{}]}}"#,
            products.join(",")
        )
    }

    #[tokio::test]
    async fn walks_all_pages_and_filters_hidden() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::query_param("page", "1"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_string(page_json(
                    1,
                    2,
                    &[("10", false), ("11", true)],
                )),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::query_param("page", "2"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_string(page_json(
                    2,
                    2,
                    &[("12", false)],
                )),
            )
            .mount(&server)
            .await;

        let http = crate::gog::http().unwrap();
        let all = list_games_at(&http, "t", &server.uri()).await.unwrap();
        assert_eq!(all.iter().map(|p| p.id).collect::<Vec<_>>(), [10, 12]);
    }

    #[test]
    fn library_page_parses_live_shape() {
        let raw = r#"{"page":1,"totalPages":1,"totalProducts":83,"productsPerPage":100,
            "hasHiddenProducts":true,
            "products":[{"id":1790237640,"title":"60 Minutes","slug":"60_minutes",
            "isHidden":false,"isHidingDisabled":false,"isGame":true,"isMovie":false}]}"#;
        let parsed: LibraryPage = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.total_pages, 1);
        assert_eq!(parsed.products.len(), 1);
        assert_eq!(parsed.products[0].title, "60 Minutes");
        assert!(!parsed.products[0].is_hidden);
        assert!(parsed.products[0].works_on.is_empty());
    }

    #[test]
    fn works_on_names_the_systems_and_never_refuses_a_row() {
        let row = |works_on: &str| {
            let raw = format!(r#"{{"id":1,"title":"A","worksOn":{works_on}}}"#);
            serde_json::from_str::<LibraryProduct>(&raw)
                .expect("the row parses")
                .works_on
        };
        assert_eq!(
            row(r#"{"Windows":true,"Mac":false,"Linux":true}"#),
            [Os::Windows, Os::Linux]
        );
        assert_eq!(row(r#"{"Mac":true}"#), [Os::Mac]);
        for odd in [
            "null",
            "[]",
            "\"Windows\"",
            "1",
            r#"{"Windows":"yes"}"#,
            r#"{"Windows":{"a":[1,{"b":null}]},"Mac":[true]}"#,
        ] {
            assert!(row(odd).is_empty(), "{odd}");
        }
        // Deeper than serde_json's recursion limit: skipped, and the row still parses.
        let deep = format!("{}{}", "[".repeat(1000), "]".repeat(1000));
        assert!(row(&deep).is_empty());
        let deep = format!(r#"{{"Windows":{deep},"Linux":true}}"#);
        assert_eq!(row(&deep), [Os::Linux]);
    }

    #[tokio::test]
    async fn owned_ids_parse() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/user/data/games"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_string(include_str!("../../tests/fixtures/search/owned.json")),
            )
            .mount(&server)
            .await;
        let http = crate::gog::http().unwrap();
        let owned = owned_ids_at(&http, "t", &server.uri()).await.unwrap();
        assert!(owned.contains(&1000000001));
    }
}
