//! Config schema, defaults < file < env layering merge, validation (`docs/design/05`).
//!
//! Layering is hand-rolled (no figment): three merge steps over one serde struct,
//! fully unit-testable via [`Config::load_from`] (env access injected). CLI flags are
//! applied by the frontend on top (05 §5) — they are not part of this layering.
//!
//! Exit-code contract: any [`ConfigError`] is a usage-class error (exit 2, 03 §5).

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Fully-merged configuration (`docs/design/05` §3 schema).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub auth: AuthConfig,
    pub gog: GogConfig,
    pub network: NetworkConfig,
    pub download: DownloadConfig,
    pub library: LibraryConfig,
    pub state: StateConfig,
    pub mac_app: MacAppConfig,
    pub linux: LinuxConfig,
    pub snapshots: SnapshotsConfig,
    pub cloud_saves: CloudSavesConfig,
    pub gameplay: GameplayConfig,
}

/// No silent fallback (review A6): keyring configured but unavailable fails loudly in
/// the auth layer; this config only records the choice.
/// `Debug` hides `client_secret`: public today, but a secret by name (design 07 §4).
#[derive(Clone, Deserialize)]
#[serde(default)]
pub struct AuthConfig {
    pub token_store: TokenStoreKind,
    /// Optional override of the Galaxy public client id — a public value, not a secret
    /// (review C3). Unset = built-in default (02 §1).
    pub client_id: Option<String>,
    /// Optional override of the Galaxy public client secret (review C3).
    pub client_secret: Option<String>,
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthConfig")
            .field("token_store", &self.token_store)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenStoreKind {
    #[default]
    Keyring,
    File,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GogConfig {
    /// Preferred installer language (fallback chain: 04 §1).
    pub language: String,
    pub platform: Platform,
    /// Products API locale (localized titles).
    pub locale: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    #[default]
    Current,
    Windows,
    Mac,
    Linux,
    All,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    /// Per-request timeout for API JSON calls.
    pub timeout_secs: u64,
    /// No-progress window on CDN streams.
    pub idle_timeout_secs: u64,
    /// Max attempts per retryable request (07 §3; also the re-resolve budget, B3).
    pub retries: u32,
    /// Concurrent catalog/downlink/checksum fetches.
    pub api_parallel: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DownloadConfig {
    /// Download root; `None` = platform default (`<Downloads>/gogo`), resolved at load.
    pub dir: Option<String>,
    /// Parallel chunk connections per file (1..=16).
    pub workers: u32,
    /// Simultaneous files (1..=4).
    pub parallel_files: u32,
    /// Global bytes/sec; 0 = unlimited (05 §3 rate grammar).
    pub limit: u64,
}

/// The game library (05 §3): where `linux-app` and `mac-app` put new games.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LibraryConfig {
    /// `None`: `<data_root>/games/`. Resolved at load; checked when a build
    /// uses it (`macapp::launch::Library`).
    pub dir: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct StateConfig {
    /// Catalog cache freshness (06 §3).
    pub catalog_ttl_hours: u32,
}

/// `[mac_app]`: answers `gogo mac-app` asks for once and keeps (design 16).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MacAppConfig {
    /// Consent to download D3DMetal under Apple's Game Porting Toolkit
    /// licence (#71, docs/19 §3.2). Unset: asked on a terminal the first
    /// time a game needs it; headless builds fall back without it.
    pub d3dmetal: Option<Consent>,
}

/// `[linux]`: answers `gogo linux-app` asks for once and keeps (design 18).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LinuxConfig {
    /// How gogo runs umu-launcher (design 18 §2.1). Unset: the first build
    /// asks on a terminal and stores the answer; headless builds fail
    /// naming the key.
    pub umu: Option<UmuMode>,
    /// Where Comet, the Galaxy service stand-in, comes from (design 23
    /// decision 4): `fetch` (gogo's pinned release; the default when unset),
    /// `system` (the `comet` on `PATH`) or `path:<file>`.
    pub comet: Option<CometMode>,
    /// Whether a game gets Comet beside it when its own `galaxy` setting
    /// says nothing (design 23 decision 3): `off` (the default when unset),
    /// `on` (only games that ship the Galaxy SDK) or `ask` (a terminal asks
    /// once per such game and the answer goes in the game's override file;
    /// headless it acts as `off`).
    pub galaxy_default: Option<GalaxyDefault>,
    /// Where new GE-Proton builds go (design 18 §2.2). Unset: asked once on
    /// a terminal when a Steam install exists; otherwise the store.
    pub proton_dir: Option<ProtonDir>,
    /// The Proton build games use unless `--runtime` says otherwise
    /// (design 18 §1): `ge-proton[/<ver>]` or `path:<dir>`. Unset: the
    /// catalog's GE-Proton.
    pub default_runtime: Option<String>,
}

/// `[snapshots]`: snapshots of built Linux games (design 20 §7, §8).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SnapshotsConfig {
    /// New builds get a subvolume game dir and an `initial` snapshot where the
    /// filesystem has snapshots, and their autosnapshot setting on. `false`:
    /// as `--no-snapshots` on every build.
    pub auto: bool,
    /// The automatic snapshots kept per game, newest first (§7.2). `initial`
    /// and manual ones are never pruned.
    pub keep_auto: usize,
}

impl Default for SnapshotsConfig {
    fn default() -> Self {
        Self {
            auto: true,
            keep_auto: 5,
        }
    }
}

/// `[cloud_saves]`: GOG cloud saves of built games (design 22).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CloudSavesConfig {
    /// The backup dirs kept per game under `cloud-saves/backups/<gogid>/`,
    /// newest first (design 22 §7.1, D7). 0 counts as 1: the run's own
    /// backup always stays.
    pub keep_backups: usize,
}

impl Default for CloudSavesConfig {
    fn default() -> Self {
        Self { keep_backups: 20 }
    }
}

/// `[gameplay]`: GOG's playtime of each game (`docs/24-gog-playtime.md` §8.8).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GameplayConfig {
    /// Read GOG's playtime of a game to show it (D1: on by default). It tells GOG
    /// nothing it doesn't know.
    pub read_playtime: bool,
    /// Report the play sessions the launchers record to GOG (D1: opt-in). Sessions
    /// played while this is off are never sent (D2).
    pub report_sessions: bool,
}

impl Default for GameplayConfig {
    fn default() -> Self {
        Self {
            read_playtime: true,
            report_sessions: false,
        }
    }
}

/// `[linux] proton_dir`: gogo's store, or a Steam's `compatibilitytools.d`
/// (`steam`: the native Steam, else the only one there is; `steam-flatpak`:
/// Flatpak's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProtonDir {
    Store,
    Steam,
    SteamFlatpak,
}

impl ProtonDir {
    pub fn as_str(self) -> &'static str {
        match self {
            ProtonDir::Store => "store",
            ProtonDir::Steam => "steam",
            ProtonDir::SteamFlatpak => "steam-flatpak",
        }
    }

    pub fn parse(s: &str) -> Option<ProtonDir> {
        [ProtonDir::Store, ProtonDir::Steam, ProtonDir::SteamFlatpak]
            .into_iter()
            .find(|d| d.as_str() == s)
    }
}

/// `[linux] umu`: gogo's pinned zipapp, or the `umu-run` on `PATH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UmuMode {
    Zipapp,
    System,
}

impl UmuMode {
    pub fn as_str(self) -> &'static str {
        match self {
            UmuMode::Zipapp => "zipapp",
            UmuMode::System => "system",
        }
    }
}

/// `[linux] comet`: gogo's pinned release (or the flake's build, through
/// `GOGO_COMET`), the `comet` on `PATH`, or one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CometMode {
    Fetch,
    System,
    Path(std::path::PathBuf),
}

impl CometMode {
    /// The config spelling: `fetch`, `system` or `path:<file>`.
    pub fn to_config(&self) -> String {
        match self {
            CometMode::Fetch => "fetch".into(),
            CometMode::System => "system".into(),
            CometMode::Path(p) => format!("path:{}", p.display()),
        }
    }
}

impl std::str::FromStr for CometMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "fetch" => Ok(CometMode::Fetch),
            "system" => Ok(CometMode::System),
            _ => match s.strip_prefix("path:") {
                Some(p) if !p.is_empty() => Ok(CometMode::Path(p.into())),
                _ => Err(format!(
                    "unknown comet mode '{s}': use \"fetch\", \"system\" or \"path:<file>\""
                )),
            },
        }
    }
}

impl<'de> Deserialize<'de> for CometMode {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// `[linux] galaxy_default` (design 23 decision 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GalaxyDefault {
    #[default]
    Off,
    On,
    Ask,
}

impl GalaxyDefault {
    pub fn as_str(self) -> &'static str {
        match self {
            GalaxyDefault::Off => "off",
            GalaxyDefault::On => "on",
            GalaxyDefault::Ask => "ask",
        }
    }
}

/// A stored yes/no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Consent {
    Yes,
    No,
}

impl Consent {
    pub fn as_str(self) -> &'static str {
        match self {
            Consent::Yes => "yes",
            Consent::No => "no",
        }
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            token_store: TokenStoreKind::Keyring,
            client_id: None,
            client_secret: None,
        }
    }
}

impl Default for GogConfig {
    fn default() -> Self {
        Self {
            language: "en".into(),
            platform: Platform::Current,
            locale: "en-US".into(),
        }
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            timeout_secs: 30,
            idle_timeout_secs: 30,
            retries: 5,
            api_parallel: 4,
        }
    }
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            dir: None,
            workers: 3,
            parallel_files: 1,
            limit: 0,
        }
    }
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            catalog_ttl_hours: 24,
        }
    }
}

/// Where a key takes its value from, as [`Config::load_from`] layers them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Default,
    File,
    Env,
}

/// Which keys a config file and the environment set.
#[derive(Debug, Clone, Default)]
pub struct Origins {
    /// The keys the file sets, as `section.name`. No value is kept: the file can hold
    /// a secret.
    file: std::collections::BTreeSet<String>,
    env: Vec<&'static str>,
}

/// The keys an environment variable can set ([`apply_env`]).
const ENV_KEYS: &[(&str, &str)] = &[
    ("download.dir", "GOGO_DOWNLOAD_DIR"),
    ("library.dir", "GOGO_LIBRARY_DIR"),
    ("download.workers", "GOGO_WORKERS"),
    ("download.parallel_files", "GOGO_PARALLEL_FILES"),
    ("download.limit", "GOGO_LIMIT"),
    ("auth.token_store", "GOGO_TOKEN_STORE"),
    ("gog.language", "GOGO_LANGUAGE"),
    ("gog.platform", "GOGO_PLATFORM"),
    ("gog.locale", "GOGO_LOCALE"),
    ("network.retries", "GOGO_RETRIES"),
];

impl Origins {
    /// The origins behind what [`Config::load_from`] returns for the same arguments.
    /// A file that cannot be read or parsed sets nothing here: loading reports it.
    pub fn read(path: &Path, env: impl Fn(&str) -> Option<String>) -> Self {
        let table: toml::Table = std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| raw.parse().ok())
            .unwrap_or_default();
        let file = table
            .iter()
            .filter_map(|(section, keys)| Some((section, keys.as_table()?)))
            .flat_map(|(section, keys)| keys.keys().map(move |k| format!("{section}.{k}")))
            .collect();
        let env = ENV_KEYS
            .iter()
            .filter(|(_, var)| env(var).is_some())
            .map(|&(key, _)| key)
            .collect();
        Self { file, env }
    }

    /// Where `key` (`section.name`) comes from.
    pub fn of(&self, key: &str) -> Origin {
        if self.env.contains(&key) {
            return Origin::Env;
        }
        if self.file.contains(key) {
            Origin::File
        } else {
            Origin::Default
        }
    }
}

/// Result of [`Config::load`]: merged config + non-fatal warnings + source path.
#[derive(Debug)]
pub struct Loaded {
    pub config: Config,
    /// Unknown TOML keys (ignored, forward compatibility — 05 §1).
    pub warnings: Vec<String>,
    /// File the config was read from (may not exist).
    pub path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config file unreadable: {0}")]
    Io(#[from] std::io::Error),
    #[error("config parse error: {0}")]
    Parse(String),
    #[error("invalid value for {key}: {reason}")]
    Invalid { key: String, reason: String },
}

/// Rate grammar: `<number>[.<number>]<unit>[/s]`, unit ∈ B|KiB|MiB|GiB (binary,
/// case-insensitive); bare numbers are bytes/sec; 0 = unlimited. Sub-32 KiB/s nonzero
/// values are rejected with a usage error (05 §3).
pub fn parse_rate(input: &str) -> Result<u64, ConfigError> {
    const FLOOR: u64 = 32 * 1024;
    let key = "download.limit";
    let s = input.trim();
    let s = s
        .strip_suffix("/s")
        .or_else(|| s.strip_suffix("/S"))
        .unwrap_or(s);
    let split = s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let unit = unit.to_ascii_lowercase();
    let mult: u64 = match unit.as_str() {
        "b" | "" => 1,
        "kib" => 1024,
        "mib" => 1024 * 1024,
        "gib" => 1024 * 1024 * 1024,
        other => {
            return Err(ConfigError::Invalid {
                key: key.into(),
                reason: format!("`{input}`: unknown unit `{other}` (B, KiB, MiB, GiB)"),
            });
        }
    };
    let value: f64 = num.parse().map_err(|_| ConfigError::Invalid {
        key: key.into(),
        reason: format!("`{input}`: not a number"),
    })?;
    if value < 0.0 {
        return Err(ConfigError::Invalid {
            key: key.into(),
            reason: format!("`{input}`: negative"),
        });
    }
    let bytes = (value * mult as f64).round() as u64;
    if bytes != 0 && bytes < FLOOR {
        return Err(ConfigError::Invalid {
            key: key.into(),
            reason: format!("`{input}`: below the 32 KiB/s floor (pointless, invites stalls)"),
        });
    }
    Ok(bytes)
}

/// `config set`'s edit of the file's text (D7: comments are kept):
/// `[section] field = value`. Integers, floats and booleans stay unquoted,
/// everything else is a string (05 §4 "same parse rules as TOML").
pub fn set_in_text(
    raw: &str,
    section: &str,
    field: &str,
    value: &str,
) -> Result<String, ConfigError> {
    let mut doc: toml_edit::DocumentMut = raw
        .parse()
        .map_err(|e: toml_edit::TomlError| ConfigError::Parse(e.to_string()))?;
    doc[section][field] = toml_edit::value(typed(value));
    Ok(doc.to_string())
}

/// What [`ensure_file`] puts in a settings file that wasn't there.
const NEW_FILE: &str = "# gogo settings. `gogo config set <section.key> <value>` writes them.\n";

/// Create the settings file, holding one comment, unless something is there.
pub fn ensure_file(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    match made {
        Ok(mut file) => std::io::Write::write_all(&mut file, NEW_FILE.as_bytes()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Held over each read and rewrite of the settings file by this process, so that two
/// writers don't undo each other.
pub fn write_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Write `[download] limit`, in bytes per second, into the file at `path`: `rate`
/// is read by [`parse_rate`], as [`store_key`] writes.
pub fn store_download_limit(path: &Path, rate: &str) -> Result<u64, ConfigError> {
    let bytes = parse_rate(rate)?;
    let whole = i64::try_from(bytes).map_err(|_| ConfigError::Invalid {
        key: "download.limit".into(),
        reason: "too large".into(),
    })?;
    store_key(path, "download", "limit", toml_edit::value(whole))?;
    Ok(bytes)
}

/// Write `[gameplay] report_sessions` into the file at `path`, as [`store_key`] writes.
pub fn store_report_sessions(path: &Path, on: bool) -> Result<(), ConfigError> {
    store_key(path, "gameplay", "report_sessions", toml_edit::value(on))
}

/// Write `[section] field = value` into the file at `path`: comments are kept, a
/// symlink is followed and the file is replaced in one step. Nothing is written if the
/// result wouldn't load.
fn store_key(
    path: &Path,
    section: &str,
    field: &str,
    value: toml_edit::Item,
) -> Result<(), ConfigError> {
    let _writing = write_lock();
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let parse = |e: toml_edit::TomlError| ConfigError::Parse(e.to_string());
    let mut doc: toml_edit::DocumentMut = raw.parse().map_err(parse)?;
    if !doc.contains_key(section) {
        doc[section] = toml_edit::table();
    }
    let Some(table) = doc[section].as_table_like_mut() else {
        return Err(ConfigError::Parse(format!("`{section}` is not a table")));
    };
    table.insert(field, value);
    let edited = doc.to_string();
    let table: toml::Table = edited
        .parse()
        .map_err(|e: toml::de::Error| ConfigError::Parse(e.to_string()))?;
    let mut loaded = Config::deserialize(table).map_err(|e| ConfigError::Parse(e.to_string()))?;
    validate(&mut loaded)?;
    replace_file(path, &edited)?;
    Ok(())
}

/// Replace what `path` leads to with `contents`, keeping its permissions. The new
/// file is on disk before it takes the old one's name, and the name before this
/// returns: a power cut leaves one of the two, never an empty file.
fn replace_file(path: &Path, contents: &str) -> std::io::Result<()> {
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(parent)?;
    let mut tmp = target.clone().into_os_string();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    // One a killed run left behind.
    let _ = std::fs::remove_file(&tmp);
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        // Before the contents: they can be private.
        if let Ok(meta) = std::fs::metadata(&target) {
            file.set_permissions(meta.permissions())?;
        }
        std::io::Write::write_all(&mut file, contents.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &target)?;
        std::fs::File::open(parent)?.sync_all()
    };
    let written = write();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn typed(raw: &str) -> toml_edit::Value {
    if let Ok(int) = raw.parse::<i64>() {
        return int.into();
    }
    if let Ok(float) = raw.parse::<f64>() {
        return float.into();
    }
    if let Ok(bool) = raw.parse::<bool>() {
        return bool.into();
    }
    raw.into()
}

impl Config {
    /// defaults < file < env, from the real environment (05 §1, §4).
    pub fn load() -> Result<Loaded, ConfigError> {
        let path = Self::path();
        Self::load_from(&path, |k| std::env::var(k).ok())
    }

    /// Injectable variant (tests): `env` stands in for `std::env::var`.
    pub fn load_from(
        path: &Path,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Loaded, ConfigError> {
        let mut config = Config::default();
        let mut warnings = Vec::new();

        if path.is_file() {
            let raw = std::fs::read_to_string(path)?;
            let table: toml::Table = raw
                .parse()
                .map_err(|e| ConfigError::Parse(format!("{}: {e}", path.display())))?;
            warnings.extend(unknown_keys(&table));
            config = Config::deserialize(table).map_err(|e| ConfigError::Parse(e.to_string()))?;
        }

        apply_env(&mut config, &env)?;
        validate(&mut config)?;
        resolve_dir(&mut config);

        Ok(Loaded {
            config,
            warnings,
            path: path.to_path_buf(),
        })
    }

    /// The config file [`Config::load`] reads: `GOGO_CONFIG`, else the
    /// platform default.
    pub fn path() -> PathBuf {
        Self::env_config_path().unwrap_or_else(Self::default_path)
    }

    /// `GOGO_CONFIG` if set (05 §2).
    fn env_config_path() -> Option<PathBuf> {
        crate::state::path_var("GOGO_CONFIG").map(PathBuf::from)
    }

    /// Platform default config path; `GOGO_HOME` collapses dirs (06 §1).
    pub fn default_path() -> PathBuf {
        if let Some(home) = crate::state::gogo_home() {
            return PathBuf::from(home).join("config.toml");
        }
        match dirs::config_dir() {
            Some(dir) => dir.join("gogo").join("config.toml"),
            None => PathBuf::from("gogo").join("config.toml"),
        }
    }
}

/// Flattened `GOGO_<NAME>` overlay (05 §4 normative table; review C2). Bad values are
/// loud errors naming the variable.
fn apply_env(
    config: &mut Config,
    env: &impl Fn(&str) -> Option<String>,
) -> Result<(), ConfigError> {
    if let Some(v) = env("GOGO_DOWNLOAD_DIR") {
        config.download.dir = Some(v);
    }
    if let Some(v) = env("GOGO_LIBRARY_DIR") {
        config.library.dir = Some(v);
    }
    if let Some(v) = env("GOGO_WORKERS") {
        config.download.workers = v.parse().map_err(|_| bad_env("GOGO_WORKERS", &v))?;
    }
    if let Some(v) = env("GOGO_PARALLEL_FILES") {
        config.download.parallel_files =
            v.parse().map_err(|_| bad_env("GOGO_PARALLEL_FILES", &v))?;
    }
    if let Some(v) = env("GOGO_LIMIT") {
        config.download.limit = parse_rate(&v).map_err(|_| bad_env("GOGO_LIMIT", &v))?;
    }
    if let Some(v) = env("GOGO_TOKEN_STORE") {
        config.auth.token_store = v.parse().map_err(|_| bad_env("GOGO_TOKEN_STORE", &v))?;
    }
    if let Some(v) = env("GOGO_LANGUAGE") {
        config.gog.language = v;
    }
    if let Some(v) = env("GOGO_PLATFORM") {
        config.gog.platform = v.parse().map_err(|_| bad_env("GOGO_PLATFORM", &v))?;
    }
    if let Some(v) = env("GOGO_LOCALE") {
        config.gog.locale = v;
    }
    if let Some(v) = env("GOGO_RETRIES") {
        config.network.retries = v.parse().map_err(|_| bad_env("GOGO_RETRIES", &v))?;
    }
    Ok(())
}

fn bad_env(name: &str, value: &str) -> ConfigError {
    ConfigError::Invalid {
        key: name.into(),
        reason: format!("`{value}` does not parse"),
    }
}

/// Post-merge range checks (05 §6).
fn validate(config: &mut Config) -> Result<(), ConfigError> {
    let checks = [
        ("download.workers", config.download.workers, 1, 16),
        (
            "download.parallel_files",
            config.download.parallel_files,
            1,
            4,
        ),
        ("network.retries", config.network.retries, 0, 20),
        ("network.api_parallel", config.network.api_parallel, 1, 16),
    ];
    for (key, value, min, max) in checks {
        if !(min..=max).contains(&value) {
            return Err(ConfigError::Invalid {
                key: key.into(),
                reason: format!("{value} not in {min}..={max}"),
            });
        }
    }
    Ok(())
}

/// `~` expansion + absolutization; the engine only ever sees the resolved path (05 §6).
fn resolve_dir(config: &mut Config) {
    let raw = config
        .download
        .dir
        .clone()
        .unwrap_or_else(default_download_dir);
    config.download.dir = Some(resolve_path(raw));
    // Unset stays unset: no library is today's `games/`. Empty is unset too.
    config.library.dir = config
        .library
        .dir
        .take()
        .filter(|d| !d.is_empty())
        .map(resolve_path);
}

fn resolve_path(raw: String) -> String {
    let resolved = if let Some(rest) = raw.strip_prefix("~/") {
        dirs::home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| PathBuf::from(raw.clone()))
    } else {
        PathBuf::from(raw)
    };
    std::path::absolute(&resolved)
        .unwrap_or(resolved)
        .to_string_lossy()
        .into_owned()
}

fn default_download_dir() -> String {
    let base = dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("gogo").to_string_lossy().into_owned()
}

impl std::str::FromStr for TokenStoreKind {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "keyring" => Ok(Self::Keyring),
            "file" => Ok(Self::File),
            _ => Err(()),
        }
    }
}

impl std::str::FromStr for Platform {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "current" => Ok(Self::Current),
            "windows" => Ok(Self::Windows),
            "mac" => Ok(Self::Mac),
            "linux" => Ok(Self::Linux),
            "all" => Ok(Self::All),
            _ => Err(()),
        }
    }
}

/// Unknown-key detection for forward compatibility (05 §1): top-level sections and
/// their known keys. Anything else in the TOML produces a warning, not an error.
fn unknown_keys(table: &toml::Table) -> Vec<String> {
    const KNOWN: &[(&str, &[&str])] = &[
        ("auth", &["token_store", "client_id", "client_secret"]),
        ("gog", &["language", "platform", "locale"]),
        (
            "network",
            &[
                "timeout_secs",
                "idle_timeout_secs",
                "retries",
                "api_parallel",
            ],
        ),
        ("download", &["dir", "workers", "parallel_files", "limit"]),
        ("library", &["dir"]),
        ("state", &["catalog_ttl_hours"]),
        ("mac_app", &["d3dmetal"]),
        (
            "linux",
            &[
                "umu",
                "comet",
                "galaxy_default",
                "proton_dir",
                "default_runtime",
            ],
        ),
        ("snapshots", &["auto", "keep_auto"]),
        ("gameplay", &["read_playtime", "report_sessions"]),
    ];
    let mut out = Vec::new();
    for (section, value) in table {
        match KNOWN.iter().find(|(name, _)| name == section) {
            Some((_, keys)) => {
                if let Some(sub) = value.as_table() {
                    for (key, _value) in sub {
                        if !keys.contains(&key.as_str()) {
                            out.push(format!("{section}.{key}"));
                        }
                    }
                }
            }
            None => out.push(section.clone()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn envs(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn rate_grammar() {
        assert_eq!(parse_rate("0").unwrap(), 0);
        assert_eq!(parse_rate("10485760").unwrap(), 10_485_760);
        assert_eq!(parse_rate("32768").unwrap(), 32_768);
        assert_eq!(parse_rate("4MiB/s").unwrap(), 4 * 1024 * 1024);
        assert_eq!(parse_rate("500kib").unwrap(), 500 * 1024);
        assert_eq!(parse_rate("0.5MiB").unwrap(), 512 * 1024);
        assert_eq!(parse_rate("1GiB/s").unwrap(), 1024_u64.pow(3));
        assert!(parse_rate("32767").is_err(), "below floor");
        assert!(parse_rate("1KiB/s").is_err(), "below floor with unit");
        assert!(parse_rate("4M").is_err(), "decimal unit rejected");
        assert!(parse_rate("fast").is_err());
        assert!(parse_rate("-1").is_err());
    }

    #[test]
    fn missing_file_yields_defaults() {
        let loaded = Config::load_from(Path::new("/nonexistent/gogo.toml"), no_env).unwrap();
        assert_eq!(loaded.config.download.workers, 3);
        assert_eq!(loaded.config.network.retries, 5);
        assert_eq!(loaded.config.auth.token_store, TokenStoreKind::Keyring);
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn toml_overrides_defaults_per_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[download]\nworkers = 8\n\n[network]\nretries = 9\n").unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert_eq!(loaded.config.download.workers, 8);
        assert_eq!(loaded.config.network.retries, 9);
        // untouched keys keep defaults
        assert_eq!(loaded.config.download.parallel_files, 1);
    }

    #[test]
    fn env_beats_file_flattened_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[download]\nworkers = 8\n").unwrap();
        let loaded = Config::load_from(&path, envs(&[("GOGO_WORKERS", "12")])).unwrap();
        assert_eq!(loaded.config.download.workers, 12);
    }

    #[test]
    fn bad_env_is_loud() {
        let err = Config::load_from(
            Path::new("/nonexistent/gogo.toml"),
            envs(&[("GOGO_WORKERS", "fast")]),
        )
        .unwrap_err();
        assert!(err.to_string().contains("GOGO_WORKERS"), "{err}");
        let err = Config::load_from(
            Path::new("/nonexistent/gogo.toml"),
            envs(&[("GOGO_LIMIT", "4M")]),
        )
        .unwrap_err();
        assert!(err.to_string().contains("GOGO_LIMIT"), "{err}");
    }

    #[test]
    fn unknown_keys_warn_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[download]\nworkers = 4\nfuture_key = true\n\n[future_section]\nx = 1\n",
        )
        .unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert_eq!(loaded.config.download.workers, 4);
        assert!(loaded.warnings.contains(&"download.future_key".to_string()));
        assert!(loaded.warnings.contains(&"future_section".to_string()));
    }

    #[test]
    fn mac_app_d3dmetal_consent_parses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert_eq!(loaded.config.mac_app.d3dmetal, None);
        std::fs::write(&path, "[mac_app]\nd3dmetal = \"yes\"\n").unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert_eq!(loaded.config.mac_app.d3dmetal, Some(Consent::Yes));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        std::fs::write(&path, "[mac_app]\nd3dmetal = \"no\"\n").unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert_eq!(loaded.config.mac_app.d3dmetal, Some(Consent::No));
    }

    #[test]
    fn linux_umu_mode_parses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert_eq!(loaded.config.linux.umu, None);
        for (raw, mode) in [("zipapp", UmuMode::Zipapp), ("system", UmuMode::System)] {
            std::fs::write(&path, format!("[linux]\numu = \"{raw}\"\n")).unwrap();
            let loaded = Config::load_from(&path, no_env).unwrap();
            assert_eq!(loaded.config.linux.umu, Some(mode));
            assert_eq!(mode.as_str(), raw);
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        }
        std::fs::write(&path, "[linux]\numu = \"flatpak\"\n").unwrap();
        assert!(Config::load_from(&path, no_env).is_err());
    }

    #[test]
    fn linux_comet_mode_parses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert_eq!(loaded.config.linux.comet, None);
        for (raw, mode) in [
            ("fetch", CometMode::Fetch),
            ("system", CometMode::System),
            (
                "path:/opt/comet/comet",
                CometMode::Path("/opt/comet/comet".into()),
            ),
        ] {
            std::fs::write(&path, format!("[linux]\ncomet = \"{raw}\"\n")).unwrap();
            let loaded = Config::load_from(&path, no_env).unwrap();
            assert_eq!(loaded.config.linux.comet, Some(mode.clone()));
            assert_eq!(mode.to_config(), raw);
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        }
        for bad in ["flatpak", "path:", "Fetch"] {
            std::fs::write(&path, format!("[linux]\ncomet = \"{bad}\"\n")).unwrap();
            assert!(Config::load_from(&path, no_env).is_err(), "{bad}");
        }
    }

    #[test]
    fn linux_proton_keys_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for raw in ["store", "steam", "steam-flatpak"] {
            std::fs::write(
                &path,
                format!("[linux]\nproton_dir = \"{raw}\"\ndefault_runtime = \"path:/opt/p\"\n"),
            )
            .unwrap();
            let loaded = Config::load_from(&path, no_env).unwrap();
            let d = loaded.config.linux.proton_dir.unwrap();
            assert_eq!((d.as_str(), ProtonDir::parse(raw)), (raw, Some(d)));
            assert_eq!(
                loaded.config.linux.default_runtime.as_deref(),
                Some("path:/opt/p")
            );
            assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        }
        std::fs::write(&path, "[linux]\nproton_dir = \"lutris\"\n").unwrap();
        assert!(Config::load_from(&path, no_env).is_err());
    }

    #[test]
    fn range_violations_name_the_key() {
        let err = Config::load_from(
            Path::new("/nonexistent/gogo.toml"),
            envs(&[("GOGO_PARALLEL_FILES", "9")]),
        )
        .unwrap_err();
        assert!(err.to_string().contains("download.parallel_files"), "{err}");
    }

    #[test]
    fn library_dir_layers_like_download_dir_and_stays_unset_by_default() {
        let no_env = |_: &str| None;
        let missing = Path::new("/nonexistent/gogo.toml");
        let loaded = Config::load_from(missing, no_env).unwrap();
        assert_eq!(loaded.config.library.dir, None);

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "[library]\ndir = \"~/big\"\n").unwrap();
        let home = dirs::home_dir().unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert_eq!(
            PathBuf::from(loaded.config.library.dir.unwrap()),
            home.join("big")
        );
        let loaded = Config::load_from(&path, envs(&[("GOGO_LIBRARY_DIR", "/env/lib")])).unwrap();
        assert_eq!(loaded.config.library.dir.as_deref(), Some("/env/lib"));
        // An empty variable is no library, not the current directory.
        let loaded = Config::load_from(missing, envs(&[("GOGO_LIBRARY_DIR", "")])).unwrap();
        assert_eq!(loaded.config.library.dir, None);
    }

    #[test]
    fn snapshots_are_on_by_default_and_keep_five_automatic() {
        let no_env = |_: &str| None;
        let loaded = Config::load_from(Path::new("/nonexistent/gogo.toml"), no_env).unwrap();
        assert!(loaded.config.snapshots.auto);
        assert_eq!(loaded.config.snapshots.keep_auto, 5);

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "[snapshots]\nauto = false\nkeep_auto = 2\n").unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.snapshots.auto);
        assert_eq!(loaded.config.snapshots.keep_auto, 2);
    }

    #[test]
    fn playtime_is_read_unless_turned_off() {
        let no_env = |_: &str| None;
        let loaded = Config::load_from(Path::new("/nonexistent/gogo.toml"), no_env).unwrap();
        assert!(loaded.config.gameplay.read_playtime);

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "[gameplay]\nread_playtime = false\n").unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(!loaded.config.gameplay.read_playtime);
        assert!(!loaded.config.gameplay.report_sessions);

        std::fs::write(&path, "[gameplay]\nreport_sessions = true\n").unwrap();
        let loaded = Config::load_from(&path, no_env).unwrap();
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        assert!(loaded.config.gameplay.report_sessions);
    }

    #[test]
    fn dir_is_resolved_absolute() {
        let home = dirs::home_dir().unwrap();
        let loaded = Config::load_from(
            Path::new("/nonexistent/gogo.toml"),
            envs(&[("GOGO_DOWNLOAD_DIR", "~/games")]),
        )
        .unwrap();
        assert_eq!(
            PathBuf::from(loaded.config.download.dir.clone().unwrap()),
            home.join("games")
        );
    }

    #[test]
    fn env_keys_are_the_variables_the_environment_layer_reads() {
        let asked = std::cell::RefCell::new(std::collections::BTreeSet::new());
        apply_env(&mut Config::default(), &|name: &str| {
            asked.borrow_mut().insert(name.to_string());
            None
        })
        .unwrap();
        let listed = ENV_KEYS.iter().map(|(_, var)| var.to_string()).collect();
        assert_eq!(asked.into_inner(), listed);
    }

    #[test]
    fn set_in_text_keeps_comments_and_types_the_value() {
        let raw = "# mine\n[download]\nworkers = 2 # few\n";
        let out = set_in_text(raw, "download", "limit", "1048576").unwrap();
        assert!(out.contains("# mine") && out.contains("# few"), "{out}");
        assert!(out.contains("limit = 1048576"), "{out}");
        let out = set_in_text(raw, "download", "dir", "games").unwrap();
        assert!(out.contains("dir = \"games\""), "{out}");
        assert!(set_in_text("[", "a", "b", "1").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_download_limit_is_written_through_a_symlink_keeping_the_rest() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.toml");
        std::fs::write(&real, "# mine\n[download]\nworkers = 2\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(store_download_limit(&link, "5MiB").unwrap(), 5 << 20);
        let text = std::fs::read_to_string(&real).unwrap();
        assert!(
            text.contains("# mine") && text.contains("limit = 5242880"),
            "{text}"
        );
        assert!(link.symlink_metadata().unwrap().is_symlink());
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(
            store_download_limit(&link, "1000").is_err(),
            "below the floor"
        );
        std::fs::write(&real, "[download]\nworkers = 99\n").unwrap();
        assert!(
            store_download_limit(&link, "0").is_err(),
            "it wouldn't load"
        );
        assert_eq!(
            std::fs::read_to_string(&real).unwrap(),
            "[download]\nworkers = 99\n"
        );
    }

    #[test]
    fn reporting_is_written_keeping_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# mine\n[download]\nworkers = 4\n").unwrap();
        store_report_sessions(&path, true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("# mine\n[download]\nworkers = 4\n"),
            "{text}"
        );
        let loaded = Config::load_from(&path, |_| None).unwrap().config;
        assert!(loaded.gameplay.report_sessions);
        store_report_sessions(&path, false).unwrap();
        let loaded = Config::load_from(&path, |_| None).unwrap().config;
        assert!(!loaded.gameplay.report_sessions);
        assert_eq!(loaded.download.workers, 4);
    }

    #[test]
    fn reporting_is_written_into_a_gameplay_table_there_keeping_what_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let before = "[gameplay]\n# read GOG's figure\nread_playtime = false\n\
                      report_sessions = false # off for now\n";
        std::fs::write(&path, before).unwrap();
        store_report_sessions(&path, true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("# read GOG's figure\nread_playtime = false\n"),
            "{text}"
        );
        assert!(text.contains("report_sessions = true"), "{text}");
        assert_eq!(text.matches("[gameplay]").count(), 1, "{text}");
        let loaded = Config::load_from(&path, |_| None).unwrap().config;
        assert!(loaded.gameplay.report_sessions);
        assert!(!loaded.gameplay.read_playtime);
    }

    #[test]
    fn a_leftover_temporary_file_is_no_obstacle_and_none_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let stale = dir
            .path()
            .join(format!("config.toml.{}.tmp", std::process::id()));
        std::fs::write(&stale, "half").unwrap();
        store_download_limit(&path, "0").unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["config.toml"]);
    }

    #[test]
    fn the_settings_writers_take_turns() {
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let answers = crate::linuxapp::preview::Answers {
            proton_dir: Some(ProtonDir::Store),
            ..Default::default()
        };
        let held = write_lock();
        std::thread::scope(|s| {
            let limit = s.spawn(|| store_download_limit(&path, "0").unwrap());
            let stored = s.spawn(|| answers.store(&path).unwrap());
            std::thread::sleep(Duration::from_millis(100));
            assert!(!limit.is_finished() && !stored.is_finished());
            assert!(!path.exists());
            drop(held);
        });
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("limit = 0"), "{text}");
        assert!(text.contains("proton_dir = \"store\""), "{text}");
    }

    #[test]
    fn ensure_file_never_overwrites_and_a_new_file_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/config.toml");
        ensure_file(&path).unwrap();
        assert!(
            Config::load_from(&path, |_| None)
                .unwrap()
                .warnings
                .is_empty()
        );
        std::fs::write(&path, "kept").unwrap();
        ensure_file(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "kept");
        assert_eq!(
            store_download_limit(&dir.path().join("other.toml"), "0").unwrap(),
            0
        );
    }

    #[test]
    fn origins_keep_no_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[auth]\nclient_secret = \"SENTINEL\"\n").unwrap();
        let origins = Origins::read(&path, |_| None);
        assert_eq!(origins.of("auth.client_secret"), Origin::File);
        assert!(!format!("{origins:?}").contains("SENTINEL"), "{origins:?}");
    }

    #[test]
    fn origins_follow_the_layers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[download]\nworkers = 2\nlimit = 0\n").unwrap();
        let origins = Origins::read(&path, |k| (k == "GOGO_LIMIT").then(|| "1MiB".into()));
        assert_eq!(origins.of("download.workers"), Origin::File);
        assert_eq!(origins.of("download.limit"), Origin::Env);
        assert_eq!(origins.of("network.retries"), Origin::Default);
        let none = Origins::read(&dir.path().join("missing"), |_| None);
        assert_eq!(none.of("download.workers"), Origin::Default);
    }
}
