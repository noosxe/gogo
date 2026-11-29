//! The `settings` source: the configuration keys the app may show, as the app loaded
//! them.
//!
//! It is an allow-list (design 26 §3.7): a row is written key by key below, and nothing
//! of [`Config`] is serialised as it is, so a key added to the configuration is not
//! shown until it is listed here. The window adds its own `gui.*` rows.

use gogo::config::{Config, Origin, Origins, Platform};
use gogo_contract::Value;

use super::errors;
use super::values::{line, list, map, num, opt, str};

/// What a value that names a file or folder of the user's own is shown as.
const CUSTOM_PATH: &str = "custom path";

struct Setting {
    key: &'static str,
    /// The word of the row's `type`.
    ty: &'static str,
    description: &'static str,
    choices: Option<&'static [&'static str]>,
    value: fn(&Config) -> Value,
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
    }
}

fn int(n: u32) -> Value {
    num(u64::from(n))
}

fn folder(dir: Option<&str>) -> Value {
    str(dir.map(errors::path).unwrap_or_default())
}

/// A word, or [`CUSTOM_PATH`] for one that holds a path.
fn word(text: &str) -> Value {
    if text.starts_with("path:") || text.starts_with('/') || text.starts_with('~') {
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
    }),
    setting("download.workers", "number", "Connections per file", |c| {
        int(c.download.workers)
    }),
    setting("download.parallel_files", "number", "Files at once", |c| {
        int(c.download.parallel_files)
    }),
    setting(
        "download.limit",
        "bytes",
        "Download rate limit; 0 is unlimited",
        |c| num(c.download.limit),
    ),
    setting("library.dir", "text", "Where new games are built", |c| {
        folder(c.library.dir.as_deref())
    }),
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

/// The rows for `config`, whose keys `origins` places.
pub(crate) fn rows(config: &Config, origins: &Origins) -> Value {
    // The defaults as loading resolves them: no file, no environment.
    let defaults = Config::load_from(std::path::Path::new(""), |_| None)
        .map(|l| l.config)
        .unwrap_or_default();
    let linux: &[Setting] = if cfg!(target_os = "linux") {
        LINUX
    } else {
        &[]
    };
    list(SETTINGS.iter().chain(linux).map(|s| {
        let source = match origins.of(s.key) {
            Origin::Default => "default",
            Origin::File => "file",
            Origin::Env => "env",
        };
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
        ])
    }))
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
        let Value::List(rows) = rows(&config, &Origins::read(&path, env)) else {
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
