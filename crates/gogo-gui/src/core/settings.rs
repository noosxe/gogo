//! The `settings` source: the configuration keys the app may show, as the app loaded
//! them.
//!
//! It is an allow-list (design 26 §3.7): a row is written key by key below, and nothing
//! of [`Config`] is serialised as it is, so a key added to the configuration is not
//! shown until it is listed here. The window adds its own `gui.*` rows.

use std::path::{Component, Path};

use gogo::config::{Config, ConfigError, Origin, Origins, Platform};
use gogo_contract::Value;
use gogo_gui_model::ErrorView;

use super::engine::{Engine, lock};
use super::errors;
use super::local::is_path;
use super::values::{line, list, map, num, opt, str};

/// What a value that names a file or folder of the user's own is shown as: a path
/// can hold a user or machine name.
const CUSTOM_PATH: &str = "custom path";

const LIMIT: &str = "download.limit";
const REPORT: &str = "gameplay.report_sessions";

/// Whether this build can send play sessions: only Linux has a holder for a send's claim.
/// Without it the `settings` source has no `gameplay.report_sessions` row, so no skin
/// draws its switch, and the app refuses to set it. The config key stays valid.
/// Remove once macOS sends (noosxe/gogo#1200).
pub(crate) const SENDS_SESSIONS: bool = cfg!(target_os = "linux");

struct Setting {
    key: &'static str,
    /// The word of the row's `type`.
    ty: &'static str,
    description: &'static str,
    choices: Option<&'static [&'static str]>,
    value: fn(&Config) -> Value,
    /// The folder as the configuration holds it, for a row whose `value` hides it:
    /// two folders can show alike.
    path: Option<fn(&Config) -> Option<&str>>,
}

impl Setting {
    /// [`Setting::path`] set.
    const fn path(self, path: fn(&Config) -> Option<&str>) -> Setting {
        Setting {
            path: Some(path),
            ..self
        }
    }

    /// Whether `config` and `running` hold another value of it.
    fn differs(&self, config: &Config, running: &Config) -> bool {
        match self.path {
            Some(path) => path(config) != path(running),
            None => (self.value)(config) != (self.value)(running),
        }
    }
}

const fn setting(
    key: &'static str,
    ty: &'static str,
    description: &'static str,
    value: fn(&Config) -> Value,
) -> Setting {
    Setting {
        key,
        ty,
        description,
        choices: None,
        value,
        path: None,
    }
}

const fn choice(
    key: &'static str,
    description: &'static str,
    choices: &'static [&'static str],
    value: fn(&Config) -> Value,
) -> Setting {
    Setting {
        key,
        ty: "text",
        description,
        choices: Some(choices),
        value,
        path: None,
    }
}

fn int(n: u32) -> Value {
    num(u64::from(n))
}

/// A folder under the home folder, from `~`; any other is [`CUSTOM_PATH`].
fn folder(dir: Option<&str>) -> Value {
    let home = errors::home();
    str(dir.map_or_else(String::new, |d| shown_folder(d, home.as_deref())))
}

fn shown_folder(dir: &str, home: Option<&str>) -> String {
    let under = home
        .and_then(|home| Path::new(dir).strip_prefix(home).ok())
        // `..` could lead out of the home folder again.
        .filter(|rest| rest.components().all(|c| matches!(c, Component::Normal(_))));
    match under {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => errors::path(&format!("~/{}", rest.display())),
        None => CUSTOM_PATH.to_string(),
    }
}

/// A word, or [`CUSTOM_PATH`] for one that holds a path.
fn word(text: &str) -> Value {
    if is_path(text) {
        str(CUSTOM_PATH)
    } else {
        line(text)
    }
}

fn platform(p: Platform) -> Value {
    str(match p {
        Platform::Current => "current",
        Platform::Windows => "windows",
        Platform::Mac => "mac",
        Platform::Linux => "linux",
        Platform::All => "all",
    })
}

const SETTINGS: &[Setting] = &[
    setting("download.dir", "text", "Where downloads go", |c| {
        folder(c.download.dir.as_deref())
    })
    .path(|c| c.download.dir.as_deref()),
    setting("download.workers", "number", "Connections per file", |c| {
        int(c.download.workers)
    }),
    setting("download.parallel_files", "number", "Files at once", |c| {
        int(c.download.parallel_files)
    }),
    setting(
        LIMIT,
        "bytes",
        "Download rate limit in bytes per second; 0 is unlimited",
        |c| num(c.download.limit),
    ),
    setting("library.dir", "text", "Where new games are built", |c| {
        folder(c.library.dir.as_deref())
    })
    .path(|c| c.library.dir.as_deref()),
    setting("gog.language", "text", "Installer language", |c| {
        line(&c.gog.language)
    }),
    choice(
        "gog.platform",
        "Installer system",
        &["current", "windows", "mac", "linux", "all"],
        |c| platform(c.gog.platform),
    ),
    setting("gog.locale", "text", "Language of titles", |c| {
        line(&c.gog.locale)
    }),
    setting("network.retries", "number", "Attempts per request", |c| {
        int(c.network.retries)
    }),
    setting(
        "network.timeout_secs",
        "number",
        "Seconds an API call may take",
        |c| num(c.network.timeout_secs),
    ),
    setting(
        "network.idle_timeout_secs",
        "number",
        "Seconds a download may stall",
        |c| num(c.network.idle_timeout_secs),
    ),
    setting("network.api_parallel", "number", "API calls at once", |c| {
        int(c.network.api_parallel)
    }),
    setting(
        "state.catalog_ttl_hours",
        "number",
        "Hours the catalog cache is fresh",
        |c| int(c.state.catalog_ttl_hours),
    ),
    setting("snapshots.auto", "bool", "Snapshot built games", |c| {
        Value::Bool(c.snapshots.auto)
    }),
    setting(
        "snapshots.keep_auto",
        "number",
        "Automatic snapshots kept per game",
        |c| num(c.snapshots.keep_auto as u64),
    ),
    setting(
        "cloud_saves.keep_backups",
        "number",
        "Save backups kept per game",
        |c| num(c.cloud_saves.keep_backups as u64),
    ),
    setting(
        "gameplay.read_playtime",
        "bool",
        "Show GOG's playtime of each game",
        |c| Value::Bool(c.gameplay.read_playtime),
    ),
    setting(
        "gameplay.report_sessions",
        "bool",
        "Report play sessions to GOG",
        |c| Value::Bool(c.gameplay.report_sessions),
    ),
];

const LINUX: &[Setting] = &[
    choice(
        "linux.umu",
        "How games are launched",
        &["zipapp", "system"],
        |c| str(c.linux.umu.map_or("", |m| m.as_str())),
    ),
    setting("linux.comet", "text", "Where Comet comes from", |c| {
        word(
            &c.linux
                .comet
                .as_ref()
                .map_or_else(|| "fetch".to_string(), gogo::config::CometMode::to_config),
        )
    }),
    choice(
        "linux.galaxy_default",
        "Galaxy service for games",
        &["off", "on", "ask"],
        |c| str(c.linux.galaxy_default.unwrap_or_default().as_str()),
    ),
    choice(
        "linux.proton_dir",
        "Where Proton builds go",
        &["store", "steam", "steam-flatpak"],
        |c| str(c.linux.proton_dir.map_or("", |d| d.as_str())),
    ),
    setting("linux.default_runtime", "text", "Default runtime", |c| {
        word(c.linux.default_runtime.as_deref().unwrap_or_default())
    }),
];

/// Whether a change of `key` in the settings file applies without a restart: the
/// queue takes `download.limit` at once, the play sessions are sent as
/// `gameplay.report_sessions` says at the next pass, and core reads the `linux.*` keys
/// from the file each time it needs them. The rest is what the engine was made with.
fn live(key: &str) -> bool {
    key == LIMIT || key == REPORT || key.starts_with("linux.")
}

/// The rows for `config`, whose keys `origins` places. A row's `restart` says that
/// this run still uses `running`'s other value. Without `sends_sessions` there is no row
/// for reporting them ([`SENDS_SESSIONS`]).
pub(crate) fn rows(
    config: &Config,
    origins: &Origins,
    running: &Config,
    sends_sessions: bool,
) -> Value {
    // The defaults as loading resolves them: no file, no environment.
    let defaults = Config::load_from(std::path::Path::new(""), |_| None)
        .map(|l| l.config)
        .unwrap_or_default();
    let linux: &[Setting] = if cfg!(target_os = "linux") {
        LINUX
    } else {
        &[]
    };
    let offered = SETTINGS
        .iter()
        .chain(linux)
        .filter(|s| sends_sessions || s.key != REPORT);
    list(offered.map(|s| {
        let source = match origins.of(s.key) {
            Origin::Default => "default",
            Origin::File => "file",
            Origin::Env => "env",
        };
        let restart = !live(s.key) && s.differs(config, running);
        map([
            ("key", str(s.key)),
            ("type", str(s.ty)),
            ("value", (s.value)(config)),
            ("default", (s.value)(&defaults)),
            ("source", str(source)),
            ("description", str(s.description)),
            (
                "choices",
                opt(s.choices.map(|c| list(c.iter().map(|&w| str(w))))),
            ),
            ("restart", Value::Bool(restart)),
        ])
    }))
}

impl Engine {
    /// `settings.set download.limit`: into the settings file, as `config set`
    /// would, into the `settings` source, and to `apply`. Returns the rate in bytes
    /// per second. Called on the UI thread, so writes land in the order they were
    /// asked for; it waits its turn with reloads (see [`Engine::settings_turn`]).
    pub(super) fn store_download_limit(
        &self,
        value: &str,
        apply: impl FnOnce(u64),
    ) -> Result<u64, ErrorView> {
        let _turn = self.settings_turn();
        let rate = store_limit(&self.parts.config_path, value, env)?;
        self.read_settings(false);
        apply(rate);
        Ok(rate)
    }

    /// `settings.set_app gameplay.report_sessions`, from the app's own switch: into the
    /// settings file, as `config set` would, into the `settings` source, and into what
    /// the next pass of the play sessions reads. On the UI thread, as
    /// [`store_download_limit`](Self::store_download_limit).
    pub(super) fn store_report_sessions(&self, on: bool) -> Result<(), ErrorView> {
        let _turn = self.settings_turn();
        gogo::config::store_report_sessions(&self.parts.config_path, on).map_err(unwritten)?;
        self.read_settings(false);
        self.set_reporting(on);
        Ok(())
    }

    /// Read the settings file into the `settings` source again, and give `apply` the
    /// download rate limit it gives, `GOGO_LIMIT` first, in one turn with the app's
    /// writes. A file that no longer loads leaves the source as it was, and gives no
    /// rate. With `watched`, for a reload the watch started, so does a missing or
    /// empty file, which an editor may leave for a moment while it saves; a reload
    /// the user asked for takes it as it is, defaults and all. Returns the rate given.
    pub(super) fn reload_settings(&self, watched: bool, apply: impl FnOnce(u64)) -> Option<u64> {
        let _turn = self.settings_turn();
        let rate = self.read_settings(watched)?;
        apply(rate);
        Some(rate)
    }

    /// [`Engine::reload_settings`] without the turn and the rate's applying.
    fn read_settings(&self, watched: bool) -> Option<u64> {
        let path = &self.parts.config_path;
        if watched && !std::fs::metadata(path).is_ok_and(|m| m.len() > 0) {
            tracing::info!("the settings file is missing or empty: kept as last read");
            return None;
        }
        match Config::load_from(path, env) {
            Ok(loaded) => {
                let config = &loaded.config;
                *lock(&self.settings) = rows(
                    config,
                    &Origins::read(path, env),
                    &self.parts.config,
                    self.parts.sends_sessions,
                );
                self.set_reporting(config.gameplay.report_sessions);
                Some(config.download.limit)
            }
            Err(_) => {
                tracing::warn!("the settings file no longer loads");
                None
            }
        }
    }

    /// `settings.open_file`, creating the file first if there is none.
    pub(super) fn open_settings_file(&self) -> Result<(), ErrorView> {
        let path = &self.parts.config_path;
        let failed = |why| ErrorView::failed("The settings file could not be opened", why);
        if gogo::config::ensure_file(path).is_err() || !path.is_file() {
            return Err(failed("It could not be created."));
        }
        if self.parts.browser.open_file(path) {
            Ok(())
        } else {
            Err(failed("No program could be started."))
        }
    }
}

/// The environment the settings are read with. The tests run without the
/// developer's `GOGO_LIMIT`, which would refuse every change of the limit.
fn env(name: &str) -> Option<String> {
    if cfg!(test) && name == "GOGO_LIMIT" {
        return None;
    }
    std::env::var(name).ok()
}

/// Write the limit to the file at `path`, unless `env` sets it for this run or the
/// file holds it already.
fn store_limit(
    path: &Path,
    value: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<u64, ErrorView> {
    let origins = Origins::read(path, &env);
    if origins.of(LIMIT) == Origin::Env {
        return Err(ErrorView::usage(
            "The limit was not changed",
            "GOGO_LIMIT sets it for this run.",
        ));
    }
    // Already in the file: nothing to write.
    if origins.of(LIMIT) == Origin::File
        && let Ok(rate) = gogo::config::parse_rate(value)
        && Config::load_from(path, &env).is_ok_and(|l| l.config.download.limit == rate)
    {
        return Ok(rate);
    }
    gogo::config::store_download_limit(path, value).map_err(unwritten)
}

/// The settings file would not take the change. The error can quote a line of the
/// file, so neither the screen nor the log gets its text.
fn unwritten(error: ConfigError) -> ErrorView {
    let (kind, message) = match error {
        ConfigError::Io(e) => (
            e.kind().to_string(),
            "The settings file could not be written.",
        ),
        ConfigError::Parse(_) => (
            "parse".to_string(),
            "The settings file has a mistake. `gogo config` shows what is wrong.",
        ),
        ConfigError::Invalid { key, .. } if key == LIMIT => (key, "That value is not allowed."),
        // Another key of the file is what would not load.
        ConfigError::Invalid { key, .. } => (
            key,
            "The settings file has a mistake. `gogo config` shows what is wrong.",
        ),
    };
    tracing::warn!("the settings file was not changed: {kind}");
    ErrorView::failed("The setting was not saved", message)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn load(text: &str, env: &[(&str, &str)]) -> BTreeMap<String, BTreeMap<String, Value>> {
        let dir = crate::core::tests::scratch();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).expect("a config file");
        let env = |k: &str| {
            let found = env.iter().find(|(name, _)| *name == k);
            found.map(|(_, v)| (*v).to_string())
        };
        let config = Config::load_from(&path, env).expect("it loads").config;
        let Value::List(rows) = rows(&config, &Origins::read(&path, env), &config, true) else {
            panic!("not a list");
        };
        rows.into_iter()
            .map(|row| {
                let Value::Map(row) = row else {
                    panic!("not a record: {row:?}");
                };
                let Some(Value::Str(key)) = row.get("key") else {
                    panic!("no key: {row:?}");
                };
                (key.to_string(), row)
            })
            .collect()
    }

    #[test]
    fn the_limit_is_not_written_while_the_environment_sets_it() {
        let dir = crate::core::tests::scratch();
        let path = dir.path().join("config.toml");
        let env = |k: &str| (k == "GOGO_LIMIT").then(|| "1MiB".to_string());
        let refused = store_limit(&path, "0", env).expect_err("refused");
        assert!(
            refused.message.contains("GOGO_LIMIT"),
            "{}",
            refused.message
        );
        assert!(!path.exists());
        assert_eq!(store_limit(&path, "0", |_| None).expect("written"), 0);
    }

    #[test]
    fn a_limit_the_file_holds_already_is_not_written_again() {
        let dir = crate::core::tests::scratch();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[download]\nlimit = 1048576\n").expect("a settings file");
        let before = std::fs::metadata(&path)
            .expect("there")
            .modified()
            .expect("a time");
        std::thread::sleep(std::time::Duration::from_millis(20));
        // The same rate, in other words.
        assert_eq!(store_limit(&path, "1MiB", |_| None).expect("kept"), 1 << 20);
        let after = std::fs::metadata(&path)
            .expect("there")
            .modified()
            .expect("a time");
        assert_eq!(before, after);
        assert_eq!(
            store_limit(&path, "2MiB", |_| None).expect("written"),
            2 << 20
        );
        let text = std::fs::read_to_string(&path).expect("there");
        assert!(text.contains("limit = 2097152"), "{text}");
    }

    #[test]
    fn rows_say_the_value_and_where_it_comes_from() {
        let rows = load(
            "[download]\nworkers = 7\n[linux]\ndefault_runtime = \"path:/made/up\"\n",
            &[("GOGO_LIMIT", "1MiB")],
        );
        let row = |key: &str| &rows[key];
        assert_eq!(row("download.workers")["value"], Value::Num(7.0));
        assert_eq!(row("download.workers")["default"], Value::Num(3.0));
        assert_eq!(row("download.workers")["source"], Value::str("file"));
        assert_eq!(row("download.limit")["value"], Value::Num(1048576.0));
        assert_eq!(row("download.limit")["source"], Value::str("env"));
        assert_eq!(row("snapshots.auto")["source"], Value::str("default"));
        if cfg!(target_os = "linux") {
            let runtime = &row("linux.default_runtime")["value"];
            assert_eq!(runtime, &Value::str("custom path"));
        }
        assert!(!rows.keys().any(|k| k.starts_with("gui.")));
    }

    #[test]
    fn a_row_says_when_its_new_value_waits_for_a_restart() {
        let dir = crate::core::tests::scratch();
        let path = dir.path().join("config.toml");
        let folders = |dir: &str| format!("[library]\ndir = \"/SENTINEL-{dir}/games\"\n");
        std::fs::write(
            &path,
            format!("[download]\nworkers = 2\nlimit = 0\n{}", folders("a")),
        )
        .expect("a file");
        let running = Config::load_from(&path, |_| None).expect("it loads").config;
        std::fs::write(
            &path,
            format!(
                "[download]\nworkers = 5\nlimit = 1048576\n{}[linux]\numu = \"system\"\n",
                folders("b")
            ),
        )
        .expect("a file");
        let config = Config::load_from(&path, |_| None).expect("it loads").config;
        let Value::List(rows) = rows(&config, &Origins::read(&path, |_| None), &running, true)
        else {
            panic!("not a list");
        };
        let restart = |key: &str| {
            let row = rows.iter().find(|r| match r {
                Value::Map(m) => m.get("key") == Some(&Value::str(key)),
                _ => false,
            });
            let Some(Value::Map(row)) = row else {
                panic!("no row {key}");
            };
            row["restart"].clone()
        };
        assert_eq!(restart("download.workers"), Value::Bool(true));
        // Both folders show as "custom path", and still differ.
        assert_eq!(restart("library.dir"), Value::Bool(true));
        assert_eq!(restart("download.dir"), Value::Bool(false));
        // Taken at once, or read when needed.
        assert_eq!(restart("download.limit"), Value::Bool(false));
        assert_eq!(restart("snapshots.auto"), Value::Bool(false));
        if cfg!(target_os = "linux") {
            assert_eq!(restart("linux.umu"), Value::Bool(false));
        }
    }

    /// The whole allow-list, spelled out: a row is added here on purpose or not at all.
    #[test]
    fn the_listed_keys_are_exactly_these() {
        let rows = load("", &[]);
        let mut want = vec![
            "cloud_saves.keep_backups",
            "download.dir",
            "download.limit",
            "download.parallel_files",
            "download.workers",
            "gameplay.read_playtime",
            "gameplay.report_sessions",
            "gog.language",
            "gog.locale",
            "gog.platform",
            "library.dir",
            "network.api_parallel",
            "network.idle_timeout_secs",
            "network.retries",
            "network.timeout_secs",
            "snapshots.auto",
            "snapshots.keep_auto",
            "state.catalog_ttl_hours",
        ];
        if cfg!(target_os = "linux") {
            want.extend([
                "linux.comet",
                "linux.default_runtime",
                "linux.galaxy_default",
                "linux.proton_dir",
                "linux.umu",
            ]);
        }
        want.sort_unstable();
        assert_eq!(rows.keys().collect::<Vec<_>>(), want);
    }

    #[test]
    fn a_folder_outside_home_is_not_shown() {
        let home = errors::home().expect("a home folder");
        // Outside, and a sibling that only begins with the home folder's name.
        for dir in [
            "/SENTINEL-disk/gog".to_string(),
            format!("{home}SENTINEL/gog"),
        ] {
            let rows = load(
                &format!("[download]\ndir = \"{dir}\"\n[library]\ndir = \"{dir}\"\n"),
                &[],
            );
            for key in ["download.dir", "library.dir"] {
                assert_eq!(rows[key]["value"], Value::str("custom path"), "{key} {dir}");
            }
            assert!(!format!("{rows:?}").contains("SENTINEL"), "{rows:?}");
        }
    }

    #[test]
    fn folders_are_shown_only_from_the_home_folder_down() {
        let home = Some("/home/al");
        assert_eq!(shown_folder("/home/al", home), "~");
        assert_eq!(shown_folder("/home/al/a/b", home), "~/a/b");
        for dir in ["/home/alice/x", "/home/al/../bo/x", "/run/media/x"] {
            assert_eq!(shown_folder(dir, home), "custom path", "{dir}");
        }
        assert_eq!(shown_folder("/home/al/a", None), "custom path");
    }

    /// Does not compile once the configuration has a field this does not name: decide
    /// whether [`SETTINGS`] shows it before adding it here.
    #[test]
    fn every_field_of_the_configuration_is_classified() {
        use gogo::config::{
            AuthConfig, CloudSavesConfig, DownloadConfig, GameplayConfig, GogConfig, LibraryConfig,
            LinuxConfig, MacAppConfig, NetworkConfig, SnapshotsConfig, StateConfig,
        };
        let Config {
            // Hidden: all of `auth`.
            auth:
                AuthConfig {
                    token_store: _,
                    client_id: _,
                    client_secret: _,
                },
            // Shown.
            gog:
                GogConfig {
                    language: _,
                    platform: _,
                    locale: _,
                },
            // Shown.
            network:
                NetworkConfig {
                    timeout_secs: _,
                    idle_timeout_secs: _,
                    retries: _,
                    api_parallel: _,
                },
            // Shown; `dir` through [`folder`].
            download:
                DownloadConfig {
                    dir: _,
                    workers: _,
                    parallel_files: _,
                    limit: _,
                },
            // Shown through [`folder`].
            library: LibraryConfig { dir: _ },
            // Shown.
            state: StateConfig {
                catalog_ttl_hours: _,
            },
            // Hidden: consent answers.
            mac_app: MacAppConfig { d3dmetal: _ },
            // Shown on Linux; `comet` and `default_runtime` through [`word`].
            linux:
                LinuxConfig {
                    umu: _,
                    comet: _,
                    galaxy_default: _,
                    proton_dir: _,
                    default_runtime: _,
                },
            // Shown.
            snapshots:
                SnapshotsConfig {
                    auto: _,
                    keep_auto: _,
                },
            // Shown.
            cloud_saves: CloudSavesConfig { keep_backups: _ },
            // Shown.
            gameplay:
                GameplayConfig {
                    read_playtime: _,
                    report_sessions: _,
                },
        } = Config::default();
    }

    #[test]
    fn a_folder_under_home_is_shortened() {
        let rows = load("[download]\ndir = \"~/made-up\"\n", &[]);
        assert_eq!(rows["download.dir"]["value"], Value::str("~/made-up"));
    }

    #[test]
    fn nothing_that_was_not_listed_is_shown() {
        let rows = load(
            r#"
            [auth]
            token_store = "file"
            client_id = "SENTINEL-id"
            client_secret = "SENTINEL-secret"
            [mac_app]
            d3dmetal = "yes"
            [linux]
            comet = "path:/SENTINEL-comet"
            default_runtime = "path:/SENTINEL-runtime"
            [made_up]
            password = "SENTINEL-password"
            [gog]
            token = "SENTINEL-token"
            "#,
            &[
                ("GOGO_TOKEN_STORE", "file"),
                ("GOGO_HOME", "/SENTINEL-home"),
            ],
        );
        let shown = format!("{rows:?}");
        assert!(!shown.contains("SENTINEL"), "{shown}");
        for key in rows.keys() {
            assert!(
                !key.starts_with("auth.") && !key.starts_with("mac_app."),
                "{key}"
            );
        }
    }
}
