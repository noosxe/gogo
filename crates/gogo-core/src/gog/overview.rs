//! A product's public store page data: `GET /v2/games/{id}` (design 25 §2).
//!
//! The call takes no credential. It is what a frontend shows about a game: names,
//! dates, genre, description and the links to its pictures. Every field is optional
//! in what is read, so a product missing one still shows the rest.

use std::collections::HashSet;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::gog::error::ApiError;

/// The most of a page's body that is read. A real page is at most a few hundred KB of
/// JSON, so this is several times what any needs and bounds what a hostile answer costs.
const BODY_MAX: usize = 1024 * 1024;

// What is kept of a page is cached for as long as the program runs, so each part of it
// has a bound of its own.

/// The most of a description that is kept, in bytes.
pub const DESCRIPTION_MAX_BYTES: usize = 256 * 1024;

/// The most of a name, a title or a date that is kept, in bytes.
const NAME_MAX_BYTES: usize = 256;

/// The longest address that is kept, in bytes.
const LINK_MAX_BYTES: usize = 2048;

/// The most names kept of one list.
const NAMES_MAX: usize = 32;

/// The most languages kept. More than [`NAMES_MAX`], as a few titles have more than 32
/// (at [`NAME_MAX_BYTES`] each, 16 KiB at most).
const LANGUAGES_MAX: usize = 64;

/// The most entries of one list that are looked at. More than [`LANGUAGES_MAX`], as a name
/// may come more than once: a language is listed for its text and again for its audio.
const ENTRIES_MAX: usize = 1024;

/// What the store says about a product. The picture links are the server's text and
/// are not checked here: a caller that fetches them decides which hosts it trusts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overview {
    pub title: Option<String>,
    /// ISO 8601, as the store writes it.
    pub release_date: Option<String>,
    pub developers: Vec<String>,
    pub publishers: Vec<String>,
    /// The store's genre tags, the main one first.
    pub genres: Vec<String>,
    /// HTML.
    pub description: Option<String>,
    /// English language names, without repeats.
    pub languages: Vec<String>,
    /// `windows`, `osx` and `linux`, as the store writes them.
    pub systems: Vec<String>,
    /// The last segment of the store page's address.
    pub slug: Option<String>,
    pub cover: Option<String>,
    pub background: Option<String>,
}

// Read from untyped JSON, one field at a time: a `null`, a missing key or a value of
// another type loses that field only, never the page.

/// A text with something in it.
fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

/// The texts `name` finds in the entries of a list, without repeats, at most
/// `max` of them.
fn names(list: &Value, max: usize, name: impl Fn(&Value) -> &Value) -> Vec<String> {
    // A set beside the list: looking through the list is quadratic in its length.
    let mut seen = HashSet::new();
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| name(entry).as_str())
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .take(max)
        .map(str::to_string)
        .collect()
}

/// Which parts of the page's JSON are kept: what [`read`] uses, each bounded. The rest
/// is skipped as it is parsed, so it takes no memory however much of it there is. A
/// value of another kind than named here is read as `null`.
enum Keep {
    /// A string, cut to this many bytes.
    Text(usize),
    /// An address. A longer one is dropped: a cut one would name something else.
    Link,
    Object(&'static [(&'static str, Keep)]),
    /// A list's first [`ENTRIES_MAX`] entries.
    List(&'static Keep),
}

const NAME: Keep = Keep::Text(NAME_MAX_BYTES);
const NAMED: Keep = Keep::Object(&[("name", NAME)]);
const HREF: Keep = Keep::Object(&[("href", Keep::Link)]);

const PAGE_KEPT: Keep = Keep::Object(&[
    ("description", Keep::Text(DESCRIPTION_MAX_BYTES)),
    (
        "_links",
        Keep::Object(&[
            ("store", HREF),
            ("boxArtImage", HREF),
            ("galaxyBackgroundImage", HREF),
            ("backgroundImage", HREF),
        ]),
    ),
    (
        "_embedded",
        Keep::Object(&[
            (
                "product",
                Keep::Object(&[
                    ("title", NAME),
                    ("globalReleaseDate", NAME),
                    ("gogReleaseDate", NAME),
                ]),
            ),
            ("publishers", Keep::List(&NAMED)),
            ("publisher", NAMED),
            ("developers", Keep::List(&NAMED)),
            ("tags", Keep::List(&NAMED)),
            (
                "localizations",
                Keep::List(&Keep::Object(&[(
                    "_embedded",
                    Keep::Object(&[("language", NAMED)]),
                )])),
            ),
            (
                "supportedOperatingSystems",
                Keep::List(&Keep::Object(&[("operatingSystem", NAMED)])),
            ),
        ]),
    ),
]);

impl<'de> DeserializeSeed<'de> for &Keep {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<Value, D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for &Keep {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_str<E>(self, s: &str) -> Result<Value, E> {
        Ok(match *self {
            Keep::Text(max) => Value::from(&s[..s.floor_char_boundary(max)]),
            Keep::Link if s.len() <= LINK_MAX_BYTES => Value::from(s),
            _ => Value::Null,
        })
    }

    fn visit_bool<E>(self, _: bool) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let fields = match *self {
            Keep::Object(fields) => fields,
            _ => &[],
        };
        let mut kept = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            match fields.iter().find(|(name, _)| *name == key) {
                Some((_, keep)) => {
                    let value = map.next_value_seed(keep)?;
                    kept.insert(key, value);
                }
                None => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(match self {
            Keep::Object(_) => Value::Object(kept),
            _ => Value::Null,
        })
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut kept = Vec::new();
        if let Keep::List(entry) = *self {
            while kept.len() < ENTRIES_MAX
                && let Some(value) = seq.next_element_seed(entry)?
            {
                kept.push(value);
            }
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(match self {
            Keep::List(_) => Value::Array(kept),
            _ => Value::Null,
        })
    }
}

/// The kept parts of the body `json`.
fn kept(json: &[u8]) -> serde_json::Result<Value> {
    let mut from = serde_json::Deserializer::from_slice(json);
    let page = PAGE_KEPT.deserialize(&mut from)?;
    from.end()?;
    Ok(page)
}

fn too_large() -> ApiError {
    ApiError::Other("the store page's data is too large".into())
}

fn read(page: &Value) -> Overview {
    let links = &page["_links"];
    let href = |name: &str| text(&links[name]["href"]);
    let embedded = &page["_embedded"];
    let product = &embedded["product"];
    let mut publishers = names(&embedded["publishers"], NAMES_MAX, |p| &p["name"]);
    if publishers.is_empty() {
        publishers.extend(text(&embedded["publisher"]["name"]));
    }
    let slug = href("store").and_then(|address| {
        let path = address.split(['?', '#']).next()?.trim_end_matches('/');
        Some(path.rsplit('/').next()?.to_string())
    });
    Overview {
        title: text(&product["title"]),
        release_date: text(&product["globalReleaseDate"])
            .or_else(|| text(&product["gogReleaseDate"])),
        developers: names(&embedded["developers"], NAMES_MAX, |d| &d["name"]),
        publishers,
        genres: names(&embedded["tags"], NAMES_MAX, |t| &t["name"]),
        description: text(&page["description"]),
        languages: names(&embedded["localizations"], LANGUAGES_MAX, |l| {
            &l["_embedded"]["language"]["name"]
        }),
        systems: names(&embedded["supportedOperatingSystems"], NAMES_MAX, |s| {
            &s["operatingSystem"]["name"]
        }),
        slug,
        cover: href("boxArtImage"),
        background: href("galaxyBackgroundImage").or_else(|| href("backgroundImage")),
    }
}

/// Fetch a product's public page data. It sets no timeout of its own, so the caller's
/// client has to have one.
pub(crate) async fn overview_at(
    http: &reqwest::Client,
    product_id: u64,
    base: &str,
) -> Result<Overview, ApiError> {
    let url = format!("{base}/v2/games/{product_id}?locale=en-US");
    let mut resp = ApiError::check(http.get(url).send().await?).await?;
    if resp.content_length().is_some_and(|n| n > BODY_MAX as u64) {
        return Err(too_large());
    }
    // All of it at once, so that growing never holds the body twice.
    let named = resp.content_length().unwrap_or(0).min(BODY_MAX as u64);
    let mut body = Vec::with_capacity(named as usize);
    while let Some(chunk) = resp.chunk().await.map_err(ApiError::decode)? {
        if body.len() + chunk.len() > BODY_MAX {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(read(&kept(&body)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header_exists, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A made-up product in the shape the endpoint answers with.
    const PAGE: &str = r#"{
        "description": "<p>A made-up game.</p>",
        "_links": {
            "store": {"href": "https://www.gog.com/en/game/made_up_game"},
            "boxArtImage": {"href": "https://images.gog-statics.com/box.jpg"},
            "backgroundImage": {"href": "https://images.gog-statics.com/back.jpg"}
        },
        "_embedded": {
            "product": {"title": "Made Up", "globalReleaseDate": "2001-02-03T00:00:00+02:00"},
            "developers": [{"name": "Nobody"}],
            "publisher": {"name": "No One"},
            "tags": [{"name": "Puzzle"}, {"name": "Puzzle"}, {"name": "Indie"}],
            "localizations": [
                {"_embedded": {"language": {"name": "English"}}},
                {"_embedded": {"language": {"name": "English"}}}
            ],
            "supportedOperatingSystems": [{"operatingSystem": {"name": "windows"}}]
        }
    }"#;

    #[tokio::test]
    async fn reads_the_page_and_sends_no_credential() {
        let server = MockServer::start().await;
        Mock::given(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(path("/v2/games/7"))
            .respond_with(ResponseTemplate::new(200).set_body_string(PAGE))
            .mount(&server)
            .await;
        let http = crate::gog::http().unwrap();
        let o = overview_at(&http, 7, &server.uri()).await.unwrap();
        assert_eq!(o.title.as_deref(), Some("Made Up"));
        assert_eq!(o.publishers, ["No One"]);
        assert_eq!(o.genres, ["Puzzle", "Indie"]);
        assert_eq!(o.languages, ["English"]);
        assert_eq!(o.systems, ["windows"]);
        assert_eq!(o.slug.as_deref(), Some("made_up_game"));
        assert_eq!(
            o.background.as_deref(),
            Some("https://images.gog-statics.com/back.jpg")
        );
    }

    #[test]
    fn a_bad_field_loses_only_itself() {
        let page = serde_json::json!({
            "description": 7,
            "_links": {
                "store": {"href": null},
                "boxArtImage": {"href": "https://images.gog-statics.com/box.jpg"},
                "backgroundImage": "not a link"
            },
            "_embedded": {
                "product": {"title": "Made Up", "globalReleaseDate": null},
                "developers": [{"name": null}, {"name": "Nobody"}, "x", null],
                "publishers": {"name": "not a list"},
                "publisher": {"name": "No One"},
                "tags": {"name": "an object, not a list"},
                "localizations": "none",
                "supportedOperatingSystems": [{"operatingSystem": null}]
            }
        });
        let o = read(&page);
        assert_eq!(o.title.as_deref(), Some("Made Up"));
        assert_eq!(o.developers, ["Nobody"]);
        assert_eq!(o.publishers, ["No One"]);
        assert!(o.genres.is_empty() && o.languages.is_empty() && o.systems.is_empty());
        assert_eq!((o.description, o.slug, o.background), (None, None, None));
        assert!(o.cover.is_some());
        assert_eq!(read(&serde_json::json!([1])), Overview::default());
    }

    #[tokio::test]
    async fn a_body_past_the_cap_is_refused() {
        let server = MockServer::start().await;
        // JSON of exactly `len` bytes.
        let page = |len: usize| format!("{{}}{}", " ".repeat(len - 2));
        for (id, len) in [(1, BODY_MAX), (2, BODY_MAX + 1)] {
            Mock::given(path(format!("/v2/games/{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_string(page(len)))
                .mount(&server)
                .await;
        }
        let http = crate::gog::http().unwrap();
        let o = overview_at(&http, 1, &server.uri()).await.unwrap();
        assert_eq!(o, Overview::default());
        let e = overview_at(&http, 2, &server.uri()).await.unwrap_err();
        assert!(matches!(e, ApiError::Other(_)), "{e:?}");
    }

    #[test]
    fn only_what_is_read_is_kept_of_a_body() {
        let junk = format!("[{}0]", r#"{"":0},"#.repeat(10_000));
        let body = format!(
            r#"{{"junk":{junk},"description":{junk},"_links":{{"store":{{"href":1,"x":{junk}}}}},
                "_embedded":{{"other":{junk},"product":"x",
                "tags":[{{"name":"Indie","x":{junk}}},7]}}}}"#
        );
        assert_eq!(
            kept(body.as_bytes()).unwrap(),
            serde_json::json!({
                "description": null,
                "_links": {"store": {"href": null}},
                "_embedded": {"product": null, "tags": [{"name": "Indie"}, null]},
            })
        );
        assert!(kept(b"{} {}").is_err());
        assert!(kept(b"{\"junk\":").is_err());
    }

    #[tokio::test]
    async fn what_is_kept_of_a_page_is_bounded() {
        let list = |n: usize, long: &str| -> Vec<Value> {
            (0..n)
                .map(|i| serde_json::json!({ "name": format!("{i}{long}") }))
                .collect()
        };
        // Each language twice, for its text and its audio.
        let languages: Vec<Value> = (0..200)
            .map(|i| {
                let name = format!("l{}", i / 2);
                serde_json::json!({"_embedded": {"language": {"name": name}}})
            })
            .collect();
        let long = "\u{e9}".repeat(NAME_MAX_BYTES);
        let page = serde_json::json!({
            "description": "\u{e9}".repeat(DESCRIPTION_MAX_BYTES),
            "_links": {
                "boxArtImage": {"href": "h".repeat(LINK_MAX_BYTES)},
                "backgroundImage": {"href": "h".repeat(LINK_MAX_BYTES + 1)},
            },
            "_embedded": {
                "product": {"title": long},
                "developers": list(100, &long),
                "publishers": list(100, ""),
                "tags": list(100, ""),
                "localizations": languages,
            },
        });
        let server = MockServer::start().await;
        Mock::given(path("/v2/games/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .mount(&server)
            .await;
        let http = crate::gog::http().unwrap();
        let o = overview_at(&http, 7, &server.uri()).await.unwrap();
        assert_eq!(o.description.unwrap().len(), DESCRIPTION_MAX_BYTES);
        assert!(o.title.unwrap().len() <= NAME_MAX_BYTES);
        for names in [&o.developers, &o.publishers, &o.genres] {
            assert_eq!(names.len(), NAMES_MAX);
            assert!(names.iter().all(|n| n.len() <= NAME_MAX_BYTES));
        }
        // 100 languages, each listed twice: the repeats go before the cut.
        assert_eq!(o.languages.len(), LANGUAGES_MAX);
        assert_eq!(o.languages[LANGUAGES_MAX - 1], "l63");
        assert_eq!(o.languages[NAMES_MAX], "l32");
        assert_eq!(o.cover.unwrap().len(), LINK_MAX_BYTES);
        assert_eq!(o.background, None);
    }

    /// A server that answers one request with `response`, then leaves the connection
    /// open until the client closes it.
    fn answers(response: Vec<u8>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(&response);
            while stream.read(&mut request).is_ok_and(|n| n > 0) {}
        });
        address
    }

    #[tokio::test]
    async fn a_body_past_the_cap_is_refused_however_it_is_sent() {
        let head = "HTTP/1.1 200 OK\r\n";
        let over = BODY_MAX + 1;
        // Only the length is sent: it is refused without waiting for the body.
        let named = format!("{head}content-length: {over}\r\n\r\n").into_bytes();
        // No length named, and no end: it is refused as soon as it passes the cap.
        let mut chunked =
            format!("{head}transfer-encoding: chunked\r\n\r\n{over:x}\r\n").into_bytes();
        chunked.resize(chunked.len() + over, b' ');
        let http = crate::gog::http().unwrap();
        for response in [named, chunked] {
            let server = answers(response);
            let answer = overview_at(&http, 7, &server);
            let e = tokio::time::timeout(std::time::Duration::from_secs(60), answer)
                .await
                .expect("refused without the whole body")
                .unwrap_err();
            assert!(matches!(e, ApiError::Other(_)), "{e:?}");
        }
    }

    #[tokio::test]
    async fn an_empty_page_is_not_an_error() {
        let server = MockServer::start().await;
        Mock::given(path("/v2/games/7"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .mount(&server)
            .await;
        let http = crate::gog::http().unwrap();
        let o = overview_at(&http, 7, &server.uri()).await.unwrap();
        assert_eq!(o, Overview::default());
    }
}
