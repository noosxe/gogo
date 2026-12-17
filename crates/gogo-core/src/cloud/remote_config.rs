//! GOG's remote config for a game's client (design 22 §1.4): which cloud-save
//! locations the game declares. Public, no auth.
//!
//! `GET remote-config.gog.com/components/galaxy_client/clients/<clientId>
//! ?component_version=<COMPONENT_VERSION>`. The answer is cached on disk
//! (`<cache>/remote-config/<clientId>.json`, no secrets in it) so a later,
//! offline command can still resolve the locations.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::state::PrivateDir;

/// The `component_version` gogo asks for (design 22 D13). GOG answers per
/// version, so this is a constant; the ignored live test
/// (`live_component_version_still_answers`) fails when GOG stops answering it
/// the way the fixtures say.
pub const COMPONENT_VERSION: &str = "2.0.45";

/// The service's base URL.
pub const BASE: &str = "https://remote-config.gog.com";

/// How long a cached answer counts as fresh.
pub const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, thiserror::Error)]
pub enum RemoteConfigError {
    #[error("not a GOG client id: {0:?}")]
    BadClientId(String),
    #[error("remote config request failed: {0}")]
    Http(String),
    #[error("remote config for client {client_id} answered {status}")]
    Status { client_id: String, status: u16 },
    #[error("remote config isn't the JSON gogo expects: {0}")]
    Parse(String),
}

/// One declared location: the cloud dir's name and the Windows path with
/// `<?VAR?>` variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawLocation {
    pub name: String,
    pub location: String,
}

/// `content.<platform>.cloudStorage`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudStorage {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub locations: Vec<RawLocation>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Platform {
    #[serde(rename = "cloudStorage", default)]
    cloud_storage: Option<CloudStorage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SharedStorage {
    #[serde(default)]
    quota: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Content {
    #[serde(rename = "Windows", default)]
    windows: Option<Platform>,
    #[serde(rename = "MacOS", default)]
    macos: Option<Platform>,
    #[serde(rename = "Linux", default)]
    linux: Option<Platform>,
    #[serde(rename = "cloudStorage", default)]
    cloud_storage: Option<SharedStorage>,
}

/// The parts of a remote config gogo reads. Unknown fields are ignored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteConfig {
    #[serde(default)]
    content: Content,
}

impl RemoteConfig {
    /// Parse an answer. One without a `content` object (`{}`, an error body,
    /// a captive portal's JSON) isn't a remote config: it would read as "no
    /// cloud saves" and be cached as such.
    pub fn parse(bytes: &[u8]) -> Result<Self, RemoteConfigError> {
        let v: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| RemoteConfigError::Parse(e.to_string()))?;
        if !v.get("content").is_some_and(serde_json::Value::is_object) {
            return Err(RemoteConfigError::Parse("no `content` object".into()));
        }
        serde_json::from_value(v).map_err(|e| RemoteConfigError::Parse(e.to_string()))
    }

    /// `content.Windows.cloudStorage`: what both lanes use (they run Windows
    /// builds, design 22 §3.1). `None` when the game has no `Windows` key.
    pub fn windows_storage(&self) -> Option<&CloudStorage> {
        self.content
            .windows
            .as_ref()
            .and_then(|p| p.cloud_storage.as_ref())
    }

    /// Whether any platform has cloud storage switched on.
    pub fn any_cloud_storage(&self) -> bool {
        [
            self.windows_storage(),
            self.macos_storage(),
            self.linux_storage(),
        ]
        .into_iter()
        .flatten()
        .any(|s| s.enabled)
    }

    /// `content.MacOS.cloudStorage`, for the native-build work of §11.
    pub fn macos_storage(&self) -> Option<&CloudStorage> {
        self.content
            .macos
            .as_ref()
            .and_then(|p| p.cloud_storage.as_ref())
    }

    /// `content.Linux.cloudStorage`, for the native-build work of §11.
    pub fn linux_storage(&self) -> Option<&CloudStorage> {
        self.content
            .linux
            .as_ref()
            .and_then(|p| p.cloud_storage.as_ref())
    }

    /// `content.cloudStorage.quota`, bytes.
    pub fn quota(&self) -> Option<u64> {
        self.content.cloud_storage.as_ref().and_then(|s| s.quota)
    }
}

/// A client id goes into a URL and a file name: GOG's are digits, but accept
/// any short alphanumeric run and nothing else.
pub fn check_client_id(client_id: &str) -> Result<(), RemoteConfigError> {
    if !client_id.is_empty()
        && client_id.len() <= 64
        && client_id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        Ok(())
    } else {
        Err(RemoteConfigError::BadClientId(client_id.to_string()))
    }
}

/// The request URL under `base`.
pub fn url(base: &str, client_id: &str) -> Result<String, RemoteConfigError> {
    check_client_id(client_id)?;
    Ok(format!(
        "{}/components/galaxy_client/clients/{client_id}?component_version={COMPONENT_VERSION}",
        base.trim_end_matches('/')
    ))
}

/// Fetch the raw answer (no cache). `base` is [`BASE`] outside tests.
pub async fn fetch_raw(
    http: &reqwest::Client,
    base: &str,
    client_id: &str,
) -> Result<Vec<u8>, RemoteConfigError> {
    let url = url(base, client_id)?;
    let resp = http
        .get(&url)
        .send()
        .await
        .map_err(|e| RemoteConfigError::Http(e.without_url().to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(RemoteConfigError::Status {
            client_id: client_id.to_string(),
            status: status.as_u16(),
        });
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| RemoteConfigError::Http(e.without_url().to_string()))?;
    Ok(bytes.to_vec())
}

/// `<cache>/remote-config/<clientId>.json`.
pub fn cache_path(client_id: &str) -> Result<PathBuf, RemoteConfigError> {
    cache_path_in(&crate::state::cache::cache_dir(), client_id)
}

/// The cache folder's name under the cache dir.
const FOLDER: &str = "remote-config";

fn file_name(client_id: &str) -> Result<String, RemoteConfigError> {
    check_client_id(client_id)?;
    Ok(format!("{client_id}.json"))
}

fn cache_path_in(cache: &Path, client_id: &str) -> Result<PathBuf, RemoteConfigError> {
    Ok(cache.join(FOLDER).join(file_name(client_id)?))
}

/// Where an answer came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The cache, within [`CACHE_TTL`].
    Cache,
    /// Fetched just now (and cached).
    Network,
    /// The network failed; an older cached answer stands in.
    StaleCache,
}

/// The most read of one cached answer: far more than GOG sends.
const MAX_CACHED: usize = 4 * 1024 * 1024;

/// The cache folder `<cache>/remote-config` as a reader opens it (see
/// [`crate::state::cache::folder_to_read`]): one that can't be trusted is a miss.
fn folder_to_read(cache: &Path) -> Option<PrivateDir> {
    crate::state::cache::folder_to_read(&cache.join(FOLDER))
}

/// The cached answer in `dir` and how old it is, `None` without a usable one (a link,
/// or a file another user could have written, is none).
fn read_cache(dir: &PrivateDir, name: &str) -> Option<(RemoteConfig, Duration)> {
    // One open file gives the bytes and their date.
    let (raw, modified) = dir.read_head_dated(name, MAX_CACHED + 1).ok()??;
    if raw.len() > MAX_CACHED {
        return None;
    }
    let cfg = RemoteConfig::parse(&raw).ok()?;
    // A modification time in the future (a clock that was wrong) is no
    // proof of freshness: the entry counts as expired.
    let age = SystemTime::now()
        .duration_since(modified)
        .unwrap_or(Duration::MAX);
    Some((cfg, age))
}

/// The cached answer for `client_id`, whatever its age; `None` without one. No network:
/// what a rollback offline resolves the save roots from (design 22 §7.2).
pub fn load_cached(client_id: &str) -> Option<RemoteConfig> {
    let cache = crate::state::cache::cache_dir();
    let name = file_name(client_id).ok()?;
    read_cache(&folder_to_read(&cache)?, &name).map(|(c, _)| c)
}

/// Write the answer to the cache atomically, through the checked cache folder (a link at
/// the name is replaced, never written through).
fn store(cache: &Path, name: &str, raw: &[u8]) -> anyhow::Result<()> {
    let Some(dir) = crate::state::cache::open_folder(&cache.join(FOLDER), true)? else {
        anyhow::bail!("there is no cache folder to write {name} in");
    };
    dir.write_atomic(name, raw)
        .map_err(|e| anyhow::anyhow!("{name} could not be written ({e})"))
}

/// The remote config for `client_id`: the cache when fresh, else the network
/// (then cached), else a stale cache when the network fails. A cache that
/// can't be written is not an error.
pub async fn get(
    http: &reqwest::Client,
    base: &str,
    client_id: &str,
) -> Result<(RemoteConfig, Source), RemoteConfigError> {
    get_in(&crate::state::cache::cache_dir(), http, base, client_id).await
}

/// [`get`] with an explicit cache dir.
pub async fn get_in(
    cache: &Path,
    http: &reqwest::Client,
    base: &str,
    client_id: &str,
) -> Result<(RemoteConfig, Source), RemoteConfigError> {
    let name = file_name(client_id)?;
    let cached = folder_to_read(cache).and_then(|dir| read_cache(&dir, &name));
    if let Some((cfg, age)) = &cached
        && *age < CACHE_TTL
    {
        return Ok((cfg.clone(), Source::Cache));
    }
    let fetched = fetch_raw(http, base, client_id)
        .await
        .and_then(|raw| RemoteConfig::parse(&raw).map(|cfg| (cfg, raw)));
    match fetched {
        Ok((cfg, raw)) => {
            if let Err(e) = store(cache, &name, &raw) {
                // A folder that is refused fails every write the same way: said once.
                if crate::state::cache::first_report(&e) {
                    tracing::warn!("remote config cache not written: {e:#}");
                }
            }
            Ok((cfg, Source::Network))
        }
        Err(e) => match cached {
            Some((cfg, _)) => Ok((cfg, Source::StaleCache)),
            None => Err(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    pub(crate) const CYBERPUNK_LIKE: &str = r#"{
      "content": {
        "Windows": {"cloudStorage": {"enabled": true, "locations": [
          {"name": "saves", "location": "<?SAVED_GAMES?>/Example Studio/Example Game"}]}},
        "MacOS": {"cloudStorage": {"enabled": false, "locations": []}},
        "cloudStorage": {"quota": 2097152000},
        "somethingElse": {"a": 1}
      }
    }"#;

    #[test]
    fn parses_windows_storage_and_quota() {
        let c = RemoteConfig::parse(CYBERPUNK_LIKE.as_bytes()).unwrap();
        let w = c.windows_storage().unwrap();
        assert!(w.enabled);
        assert_eq!(w.locations.len(), 1);
        assert_eq!(w.locations[0].name, "saves");
        assert_eq!(c.quota(), Some(2_097_152_000));
        assert!(!c.macos_storage().unwrap().enabled);
        assert!(c.linux_storage().is_none());
    }

    #[test]
    fn missing_platform_keys_are_not_errors() {
        let c = RemoteConfig::parse(br#"{"content":{}}"#).unwrap();
        assert!(c.windows_storage().is_none());
        let c = RemoteConfig::parse(br#"{"content":{"Windows":{}}}"#).unwrap();
        assert!(c.windows_storage().is_none());
    }

    #[test]
    fn an_answer_without_a_content_object_is_no_remote_config() {
        for body in [
            "{}",
            r#"{"error":"nope"}"#,
            r#"{"content":null}"#,
            r#"{"content":[]}"#,
            r#"{"content":"x"}"#,
            "[]",
            "null",
            "not json",
            "",
        ] {
            assert!(RemoteConfig::parse(body.as_bytes()).is_err(), "{body:?}");
        }
    }

    #[test]
    fn url_has_the_pinned_component_version() {
        let u = url("https://example.test/", "12345").unwrap();
        assert_eq!(
            u,
            "https://example.test/components/galaxy_client/clients/12345?component_version=2.0.45"
        );
    }

    #[test]
    fn client_ids_that_could_escape_a_url_or_a_path_are_refused() {
        for bad in ["", "../x", "a/b", "a?b", "a b", "a\\b", "é"] {
            assert!(check_client_id(bad).is_err(), "{bad:?}");
            assert!(url(BASE, bad).is_err());
            assert!(cache_path(bad).is_err());
        }
    }

    #[tokio::test]
    async fn fetches_caches_and_falls_back_to_stale() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/components/galaxy_client/clients/777"))
            .and(query_param("component_version", COMPONENT_VERSION))
            .respond_with(ResponseTemplate::new(200).set_body_string(CYBERPUNK_LIKE))
            .expect(1)
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let (cfg, src) = get_in(cache, &http, &server.uri(), "777").await.unwrap();
        assert_eq!(src, Source::Network);
        assert!(cfg.windows_storage().unwrap().enabled);
        assert!(cache_path_in(cache, "777").unwrap().exists());
        // Fresh cache: no second request (expect(1)).
        let (_, src) = get_in(cache, &http, &server.uri(), "777").await.unwrap();
        assert_eq!(src, Source::Cache);
        let dir = folder_to_read(cache).unwrap();
        assert!(read_cache(&dir, "777.json").is_some());
        assert!(read_cache(&dir, "888.json").is_none());

        // Age the cache past the TTL, then fail the network: stale stands in.
        let old = SystemTime::now() - CACHE_TTL - Duration::from_secs(60);
        let f = std::fs::File::options()
            .write(true)
            .open(cache_path_in(cache, "777").unwrap())
            .unwrap();
        f.set_modified(old).unwrap();
        drop(server);
        let (_, src) = get_in(cache, &http, "http://127.0.0.1:1", "777")
            .await
            .unwrap();
        assert_eq!(src, Source::StaleCache);
        // No cache and no network is an error.
        assert!(
            get_in(cache, &http, "http://127.0.0.1:1", "999")
                .await
                .is_err()
        );
    }

    const BODY: &str = CYBERPUNK_LIKE;

    /// A cache dir of the user's, and a victim file outside it.
    fn cache_and_victim() -> (tempfile::TempDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let area = tempfile::tempdir().unwrap();
        let cache = area.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o700)).unwrap();
        let victim = area.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        (area, victim)
    }

    async fn serve(body: &str) -> MockServer {
        mock_serving(200, body).await
    }

    #[tokio::test]
    async fn a_link_at_the_cached_file_is_not_read_and_not_written_through() {
        let (area, victim) = cache_and_victim();
        let cache = area.path().join("cache");
        std::fs::create_dir(cache.join(FOLDER)).unwrap();
        // The link points at a valid answer: still never read.
        std::fs::write(&victim, BODY).unwrap();
        std::os::unix::fs::symlink(&victim, cache_path_in(&cache, "777").unwrap()).unwrap();
        assert!(
            read_cache(&folder_to_read(&cache).unwrap(), "777.json").is_none(),
            "a link is no cache"
        );
        let server = serve(BODY).await;
        let (_, src) = get_in(&cache, &reqwest::Client::new(), &server.uri(), "777")
            .await
            .unwrap();
        assert_eq!(src, Source::Network);
        // The link was replaced by a file; the victim is as it was.
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), BODY);
        let path = cache_path_in(&cache, "777").unwrap();
        assert!(!path.is_symlink());
        assert!(read_cache(&folder_to_read(&cache).unwrap(), "777.json").is_some());
    }

    #[tokio::test]
    async fn a_link_or_a_file_in_the_place_of_the_folder_means_no_read_and_no_write() {
        let (area, victim) = cache_and_victim();
        let cache = area.path().join("cache");
        let elsewhere = area.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, cache.join(FOLDER)).unwrap();
        let server = serve(BODY).await;
        let http = reqwest::Client::new();
        // The answer is served, nothing is written under the link's target.
        let (_, src) = get_in(&cache, &http, &server.uri(), "777").await.unwrap();
        assert_eq!(src, Source::Network);
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert!(folder_to_read(&cache).is_none());
        // A plain file where the folder goes is the same.
        std::fs::remove_file(cache.join(FOLDER)).unwrap();
        std::fs::write(cache.join(FOLDER), "x").unwrap();
        let (_, src) = get_in(&cache, &http, &server.uri(), "777").await.unwrap();
        assert_eq!(src, Source::Network);
        assert_eq!(std::fs::read_to_string(cache.join(FOLDER)).unwrap(), "x");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    }

    #[tokio::test]
    async fn a_missing_cache_is_made_private_and_a_file_others_could_write_is_a_miss() {
        use std::os::unix::fs::PermissionsExt as _;
        let area = tempfile::tempdir().unwrap();
        let cache = area.path().join("fresh").join("cache");
        let server = serve(BODY).await;
        let http = reqwest::Client::new();
        assert!(folder_to_read(&cache).is_none(), "a look makes nothing");
        assert!(!area.path().join("fresh").exists());
        get_in(&cache, &http, &server.uri(), "777").await.unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&cache.join(FOLDER)), 0o700);
        assert_eq!(mode(&cache_path_in(&cache, "777").unwrap()), 0o600);
        // A file in it that others could have written is no cache.
        let file = cache_path_in(&cache, "777").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(read_cache(&folder_to_read(&cache).unwrap(), "777.json").is_none());
    }

    #[tokio::test]
    async fn an_http_error_status_is_an_error() {
        let home = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let err = get_in(home.path(), &reqwest::Client::new(), &server.uri(), "1")
            .await
            .unwrap_err();
        assert!(matches!(err, RemoteConfigError::Status { status: 404, .. }));
    }

    async fn mock_serving(status: u16, body: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn a_bodyless_or_foreign_200_is_neither_used_nor_cached() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path();
        let http = reqwest::Client::new();
        for body in ["{}", r#"{"error":"captive"}"#] {
            let server = mock_serving(200, body).await;
            let err = get_in(cache, &http, &server.uri(), "5").await.unwrap_err();
            assert!(matches!(err, RemoteConfigError::Parse(_)), "{body}");
            assert!(!cache_path_in(cache, "5").unwrap().exists());
        }
        // With a good (stale) cache, that answer falls back to it.
        store(cache, "5.json", CYBERPUNK_LIKE.as_bytes()).unwrap();
        age(cache, "5", CACHE_TTL + Duration::from_secs(60));
        let server = mock_serving(200, "{}").await;
        let (cfg, src) = get_in(cache, &http, &server.uri(), "5").await.unwrap();
        assert_eq!(src, Source::StaleCache);
        assert!(cfg.windows_storage().unwrap().enabled);
    }

    fn age(cache: &Path, id: &str, by: Duration) {
        let f = std::fs::File::options()
            .write(true)
            .open(cache_path_in(cache, id).unwrap())
            .unwrap();
        f.set_modified(SystemTime::now() - by).unwrap();
    }

    #[tokio::test]
    async fn a_cache_stamped_in_the_future_is_expired() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path();
        let path = cache_path_in(cache, "6").unwrap();
        store(cache, "6.json", CYBERPUNK_LIKE.as_bytes()).unwrap();
        let f = std::fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(SystemTime::now() + Duration::from_secs(30 * 24 * 3600))
            .unwrap();
        drop(f);
        let (_, age) = read_cache(&folder_to_read(cache).unwrap(), "6.json").unwrap();
        assert!(age >= CACHE_TTL);
        // So the network is asked, not the entry trusted.
        let server = mock_serving(200, CYBERPUNK_LIKE).await;
        let (_, src) = get_in(cache, &reqwest::Client::new(), &server.uri(), "6")
            .await
            .unwrap();
        assert_eq!(src, Source::Network);
    }

    #[tokio::test]
    async fn a_corrupt_cache_is_a_miss_with_or_without_the_network() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path();
        let http = reqwest::Client::new();
        let path = cache_path_in(cache, "7").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for junk in [&b"\x00\xffgarbage"[..], b"{}", b"", b"{\"content\":"] {
            std::fs::write(&path, junk).unwrap();
            // Offline: an error, not a bogus "no cloud saves".
            assert!(
                get_in(cache, &http, "http://127.0.0.1:1", "7")
                    .await
                    .is_err(),
                "{junk:?}"
            );
            // Online: refetched and the cache repaired.
            std::fs::write(&path, junk).unwrap();
            let server = mock_serving(200, CYBERPUNK_LIKE).await;
            let (_, src) = get_in(cache, &http, &server.uri(), "7").await.unwrap();
            assert_eq!(src, Source::Network);
            assert!(read_cache(&folder_to_read(cache).unwrap(), "7.json").is_some());
        }
    }

    #[test]
    fn stores_leave_no_tmp_files_and_unique_names() {
        let home = tempfile::tempdir().unwrap();
        let path = cache_path_in(home.path(), "8").unwrap();
        store(home.path(), "8.json", b"{\"content\":{}}").unwrap();
        store(home.path(), "8.json", b"{\"content\":{}}").unwrap();
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["8.json"]);
        // A failed write removes its tmp file: the target is a dir.
        let dir_target = home.path().join("remote-config/9.json");
        std::fs::create_dir_all(&dir_target).unwrap();
        assert!(store(home.path(), "9.json", b"x").is_err());
        assert!(
            std::fs::read_dir(home.path().join("remote-config"))
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp"))
        );
    }

    /// Live, read-only check of design 22 D13: GOG still answers
    /// `COMPONENT_VERSION` with the shape the code reads. Opt in with
    /// `GOGO_LIVE_CLIENT_ID=<a game's client id> cargo nextest run
    /// --run-ignored only live_component_version` (from a game's
    /// `goggame-*.info`). Needs no account.
    #[tokio::test]
    #[ignore = "live network"]
    async fn live_component_version_still_answers() {
        let client_id = std::env::var("GOGO_LIVE_CLIENT_ID")
            .expect("set GOGO_LIVE_CLIENT_ID to a game's client id");
        let http = crate::gog::http().unwrap();
        let raw = fetch_raw(&http, BASE, &client_id).await.unwrap();
        let cfg = RemoteConfig::parse(&raw).unwrap();
        let w = cfg
            .windows_storage()
            .expect("Windows cloudStorage is present");
        assert!(
            w.locations.iter().all(|l| l.location.contains("<?")),
            "locations carry <?VAR?> placeholders"
        );
        assert!(cfg.quota().is_some());
    }
}
