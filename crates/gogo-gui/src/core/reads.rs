//! One game as `gogo linux-app` reads it back, from local files only: nothing here
//! writes, takes a lock or asks the network. What a skin may not see (secrets, folders
//! outside home) is taken out here (design 26 §3.7).

use std::collections::BTreeSet;
use std::fmt::Write as _;

use gogo::cloud::error::CloudError;
use gogo::cloud::locations::{self, Game, Lane};
use gogo::cloud::{record, remote_config};
use gogo::linuxapp::envargs::{self, EnvSource, EnvState, Policy};
use gogo::linuxapp::galaxy_switch::{self, Source};
use gogo::linuxapp::game::ConfValues;
use gogo::linuxapp::snapshots::Backends;
use gogo::linuxapp::{exes as play, game, manage, setup};
use gogo::macapp::catalog;
use gogo::macapp::compat::{DisplayMode, Hdr, Layer, Os};
use gogo::macapp::launch::GameDirs;
use gogo::macapp::on_disk;
use gogo::macapp::renderer::Renderer;
use gogo::snapshot::{Kind, Presence, State, Store};

use super::local::{Compat, EnvVar, Exe, Runner, Saves, Snapshot, Snapshots, Unread, is_path};
use super::{errors, text};
use gogo_contract::actions::{MAX_STORED_KEY, stored_key};

/// What a runtime or renderer given by its folder is called: the folder is not shown.
pub(super) const CUSTOM: &str = "custom path";

/// `None` when the game isn't built by `linux-app`.
pub(super) fn runner(id: u64) -> Result<Option<Runner>, Unread> {
    let gogid = id.to_string();
    let report = manage::compat(&gogid).map_err(|_| Unread)?;
    let Some(renderer) = report.renderer else {
        return Ok(None);
    };
    let dirs = GameDirs::for_game(&gogid).map_err(|_| Unread)?;
    let conf = ConfValues::read(&dirs.launch_conf).ok();
    let tree = game::read_launch_toml(&dirs)
        .ok()
        .and_then(|(t, _)| t.tree_name());
    // The scan is for builds that never recorded whether they ship the Galaxy SDK.
    let galaxy = galaxy_switch::view(&gogid, &dirs, tree.as_deref(), true).ok_or(Unread)?;

    let renderer = reference(&renderer.effective).0;
    let renderer_options = with_current(
        Renderer::on(Os::Linux).iter().map(|r| r.id().to_string()),
        &renderer,
    );
    let (runtime_id, runtime_version) = match report.runtime.as_deref() {
        Some(r) => {
            let (id, version) = reference(r);
            let version = version
                .or_else(|| setup::pinned_version(&id).map(str::to_string))
                .unwrap_or_default();
            (id, version)
        }
        None => (String::new(), String::new()),
    };
    let runtime_options = with_current(
        catalog::entries()
            .iter()
            .filter(|e| {
                e.runs_on_os(catalog::Os::Linux) && matches!(e.kind, catalog::Kind::Proton { .. })
            })
            .map(|e| e.id.to_string()),
        &runtime_id,
    );
    let effective = &report.effective;
    let mode = effective.display.as_ref().map(|d| d.value).or_else(|| {
        conf.as_ref()
            .and_then(|c| DisplayMode::from_key(c.get("DISPLAY_MODE")))
    });
    Ok(Some(Runner {
        platform: "linux",
        renderer,
        renderer_options,
        runtime_id,
        runtime_version,
        runtime_options,
        wayland: mode == Some(DisplayMode::Wayland),
        hdr: matches!(
            effective.hdr.as_ref().map(|h| h.value),
            Some(Hdr::On | Hdr::Force)
        ),
        monitor: effective.monitor.as_ref().map(|m| m.value.clone()),
        galaxy_own: (galaxy.source == Source::Own).then_some(galaxy.wanted),
        // A launch never downloads Comet: without one it starts the game alone.
        galaxy_on: galaxy.wanted && galaxy.comet.is_some(),
        comet: galaxy.comet.is_some(),
        wrapper: effective
            .wrapper
            .as_ref()
            .filter(|w| envargs::check_wrapper(&w.value).is_ok())
            .map(|w| text::words(&w.value))
            .unwrap_or_default(),
        args: effective
            .extra_args
            .as_ref()
            .map(|a| text::words(&a.value))
            .unwrap_or_default(),
    }))
}

/// [`runner`] of a game built as a Mac app: its renderer, runtime and arguments, with no
/// other choice than the current one.
pub(super) fn mac_runner(id: u64) -> Result<Option<Runner>, Unread> {
    let Some(runs) = on_disk::runs(&id.to_string()).map_err(|_| Unread)? else {
        return Ok(None);
    };
    let home = errors::home();
    let shown = |name: &str| text::shown(name, home.as_deref());
    let renderer = shown(&reference(&runs.renderer).0);
    let (mut runtime_id, mut version) = reference(&runs.runtime);
    // A portable app made from a Wine outside the store has that one's version alone.
    if version.is_none()
        && runtime_id != CUSTOM
        && !catalog::entries().iter().any(|e| e.id == runtime_id)
    {
        version = Some(std::mem::replace(&mut runtime_id, CUSTOM.to_string()));
    }
    let runtime_id = shown(&runtime_id);
    // A runtime made for a renderer is `<version>+<renderer>-<its version>`.
    let version = version.unwrap_or_default();
    let version = version.split_once('+').map_or(&*version, |(base, _)| base);
    Ok(Some(Runner {
        platform: "mac",
        renderer_options: vec![renderer.clone()],
        renderer,
        runtime_options: vec![runtime_id.clone()],
        runtime_id,
        runtime_version: shown(version),
        args: text::words(&runs.args),
        ..Runner::default()
    }))
}

pub(super) fn env(id: u64) -> Result<Vec<EnvVar>, Unread> {
    // Never revealed: a secret's value is not even read into the app.
    let report = envargs::env_report(&id.to_string(), false).map_err(|_| Unread)?;
    Ok(vars_of(report))
}

/// [`env`] of a game built as a Mac app. Nothing of it can be changed here.
pub(super) fn mac_env(id: u64) -> Result<Option<Vec<EnvVar>>, Unread> {
    let home = errors::home();
    let vars = on_disk::env(&id.to_string()).map_err(|_| Unread)?;
    let row = |var: on_disk::Var| EnvVar {
        value: var
            .value
            .filter(|_| !text::is_secret_name(&var.name))
            .map(|value| text::shown(&value, home.as_deref())),
        source: env_source(&var.source),
        beats: var.beats.iter().map(env_source).collect(),
        locked: true,
        own: false,
        stray: envargs::check_key(&var.name).is_err(),
        stored: String::new(),
        name: shown_name(&var.name),
    };
    Ok(vars.map(|vars| vars.into_iter().map(row).collect()))
}

/// The rows of `report`, one per key.
fn vars_of(report: envargs::EnvReport) -> Vec<EnvVar> {
    // What the user's own layer sets, as the report says: only that can be unset.
    let own: BTreeSet<String> = report.user_lines().map(|l| l.key.clone()).collect();
    let home = errors::home();
    let mut vars: Vec<EnvVar> = Vec::new();
    // By key, the one that applies first, then the ones it beats.
    for entry in report.lines {
        let source = env_source(&entry.source);
        let (name, odd) = (
            shown_name(&entry.key),
            envargs::check_key(&entry.key).is_err(),
        );
        if let EnvState::Overridden { .. } = entry.state {
            if let Some(winner) = vars.last_mut().filter(|v| v.name == name)
                && !winner.beats.contains(&source)
                && winner.source != source
            {
                winner.beats.push(source);
            }
            continue;
        }
        let value =
            (!envargs::is_secret(&entry.key)).then(|| text::shown(&entry.value, home.as_deref()));
        vars.push(EnvVar {
            // The settings and the reveal refuse a name like that, so they are not offered.
            locked: odd || matches!(envargs::policy(&entry.key), Policy::Refuse(_)),
            own: !odd && own.contains(&entry.key),
            stray: odd,
            // A name `env.remove` can't carry (over its cap) gets no Remove.
            stored: if odd && own.contains(&entry.key) && entry.key.len() <= MAX_STORED_KEY {
                stored_key(&entry.key)
            } else {
                String::new()
            },
            name,
            value,
            source,
            beats: Vec::new(),
        });
    }
    vars
}

/// A variable's name as the table shows it. One that [`envargs::check_key`] accepts is
/// shown as it is; in any other, each character outside `[A-Za-z0-9_]` is spelt out as
/// `\u{..}`, so no name reads like another (a Cyrillic `А` for a Latin `A`). Display only:
/// the stored name and what the game gets are not changed.
pub(super) fn shown_name(name: &str) -> String {
    let mut shown = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            shown.push(c);
        } else {
            let _ = write!(shown, "\\u{{{:x}}}", u32::from(c));
        }
    }
    shown
}

/// The contract's word for where an env value comes from.
pub(super) fn env_source(source: &EnvSource) -> &'static str {
    match source {
        EnvSource::GogoDefault => "default",
        EnvSource::Display => "override",
        EnvSource::Renderer { .. } | EnvSource::LastSetup => "renderer",
        EnvSource::Baked => "compat",
        EnvSource::Layer { layer } => match layer {
            Layer::Default => "default",
            Layer::Auto | Layer::Gog | Layer::Db => "compat",
            Layer::User | Layer::Flags => "override",
        },
        EnvSource::DllOverrides | EnvSource::Launcher => "launcher",
        EnvSource::Protonfix { .. } => "protonfix",
    }
}

pub(super) fn compat(id: u64) -> Result<Option<Compat>, Unread> {
    let report = manage::compat(&id.to_string()).map_err(|_| Unread)?;
    let home = errors::home();
    let items = report.effective.items().into_iter();
    let items = items
        .map(|i| compat_item(&i.key, &i.words, i.layer.describe(), home.as_deref()))
        .collect();
    Ok(Some(Compat {
        items,
        protonfix: report
            .summary
            .and_then(|s| s.module)
            .map(|m| text::prose(&m, home.as_deref())),
    }))
}

/// [`compat`] of a game built as a Mac app.
pub(super) fn mac_compat(id: u64) -> Result<Option<Compat>, Unread> {
    let home = errors::home();
    let settings = on_disk::settings(&id.to_string()).map_err(|_| Unread)?;
    Ok(settings.map(|settings| Compat {
        items: settings
            .iter()
            .map(|s| compat_item(&s.key, &s.words, s.source, home.as_deref()))
            .collect(),
        protonfix: None,
    }))
}

/// One compat value as a skin may see it.
fn compat_item(
    key: &str,
    words: &[String],
    source: &'static str,
    home: Option<&str>,
) -> (String, String, &'static str) {
    let value = match key {
        "args" | "extra_args" | "wrapper" => text::words(words).join(" "),
        key if key
            .split_once('.')
            .is_some_and(|(_, name)| text::is_secret_name(name)) =>
        {
            text::HIDDEN.to_string()
        }
        // Word by word, a folder with a space in its name would leave its tail.
        "exe" | "renderer" | "runtime" => text::shown(&words.join(" "), home),
        key if key.starts_with("env.") => text::shown(&words.join(" "), home),
        _ => text::prose(&words.join(" "), home),
    };
    (text::line(key), value, source)
}

/// The store's own listing: `linuxapp::snapshots::list` would first settle a pending
/// rollback, which writes.
pub(super) fn snapshots(id: u64) -> Result<Snapshots, Unread> {
    let gogid = id.to_string();
    let dirs = GameDirs::for_game(&gogid).map_err(|_| Unread)?;
    let backends = Backends::real();
    let (_, backend) = backends.for_dir(&dirs.root);
    let listing = Store::new(&gogo::state::data_root(), &gogid, &dirs.root, backend)
        .list()
        .map_err(|_| Unread)?;
    let home = errors::home();
    let items = listing
        .entries
        .into_iter()
        // A snapshot that is gone, half made or has no record has nothing to offer.
        .filter(|e| matches!(e.presence, Presence::Present | Presence::Unreachable))
        .filter_map(|e| e.meta)
        .filter(|m| m.state == State::Done)
        .map(|m| Snapshot {
            n: u64::from(m.id),
            date: m.created.as_second() as f64,
            kind: match m.kind {
                Kind::Initial => "initial",
                Kind::Manual => "manual",
                Kind::Auto => "auto",
            },
            label: text::prose(&m.label, home.as_deref()),
            build: m.content.version.or(m.content.build_id).unwrap_or_default(),
            dlc_count: m.content.dlcs.len() as u64,
            exclusive: m.space.map(|s| s.exclusive_bytes),
            estimate: m.space.is_some_and(|s| !s.exact),
        })
        .collect();
    Ok(Snapshots {
        auto: listing.settings.auto,
        items,
    })
}

pub(super) fn exes(id: u64) -> Result<Vec<Exe>, Unread> {
    let listing = play::list(&id.to_string(), false).map_err(|_| Unread)?;
    Ok(listing
        .exes
        .into_iter()
        .filter_map(|e| {
            // The file's name alone: a task outside the game's files has a whole path.
            let file = e.path.rsplit(['/', '\\']).next().unwrap_or_default();
            Some(Exe {
                n: e.index? as u64,
                name: e.name.unwrap_or_else(|| file.to_string()),
                category: e.category.unwrap_or_default(),
                primary: e.primary,
                launched: e.launcher,
                bits: u64::from(e.bits.unwrap_or(0)),
            })
        })
        .collect())
}

/// `None` when the game isn't built. Only a listing of the cloud can say whether the
/// saves are in sync, so nothing here does.
pub(super) fn saves(id: u64) -> Result<Option<Saves>, Unread> {
    let game = match Game::find(&id.to_string(), Lane::host()) {
        Ok(game) => game,
        Err(CloudError::NotBuilt(_)) => return Ok(None),
        Err(_) => return Err(Unread),
    };
    let record = record::load(&record::default_dir(), id).map_err(|_| Unread)?;
    // A game with no client id, or no configuration cached yet, isn't known to be off.
    let client = game.client_id().ok();
    let disabled = client.as_ref().is_some_and(|client| {
        remote_config::load_cached(client)
            .is_some_and(|c| !locations::resolve(&c, client, &game.layout).enabled)
    });
    // Another client's record is no record, as for `saves status`.
    let record = record.filter(|r| client.as_ref().is_none_or(|c| *c == r.client_id));
    Ok(Some(Saves {
        disabled,
        last_sync: record
            .and_then(|r| r.last_sync)
            .and_then(|at| seconds(&at.to_string())),
    }))
}

/// [`saves`] of a game built as a Mac app.
pub(super) fn mac_saves(id: u64) -> Result<Option<Saves>, Unread> {
    let found = gogo::cloud::on_disk::of_mac_game(id).map_err(|_| Unread)?;
    Ok(found.map(|s| Saves {
        disabled: s.disabled,
        last_sync: s.last_sync.as_deref().and_then(seconds),
    }))
}

fn seconds(at: &str) -> Option<f64> {
    let at = at.parse::<jiff::Timestamp>().ok()?;
    Some(at.as_second() as f64)
}

/// A `<id>[/<version>]` ref taken apart; a folder of the user's own has no name.
fn reference(r: &str) -> (String, Option<String>) {
    if is_path(r) {
        return (CUSTOM.to_string(), None);
    }
    match r.split_once('/') {
        Some((id, version)) => (id.to_string(), Some(version.to_string())),
        None => (r.to_string(), None),
    }
}

/// The choices, with the current one first if it is none of them.
fn with_current(options: impl Iterator<Item = String>, current: &str) -> Vec<String> {
    let mut options: Vec<String> = options.collect();
    if !current.is_empty() && !options.iter().any(|o| o == current) {
        options.insert(0, current.to_string());
    }
    options
}

#[cfg(test)]
mod name_tests {
    use super::{shown_name, vars_of};
    use gogo::linuxapp::envargs::{EnvLine, EnvReport, EnvSource, EnvState};
    use gogo::macapp::compat::Layer;

    #[test]
    fn a_folder_with_a_space_leaves_no_tail_in_a_setting() {
        let shown = |key: &str, value: &str| {
            super::compat_item(key, &[value.to_string()], "L", Some("/home/me")).1
        };
        for key in ["runtime", "renderer"] {
            assert_eq!(shown(key, "path:/media/Some Disk/wine"), "custom path");
            assert_eq!(shown(key, "path:/home/me/My Wine"), "path:~/My Wine");
            assert_eq!(shown(key, "dxmt/v0.80"), "dxmt/v0.80");
        }
        assert_eq!(
            shown("env.SOME_DIR", "/media/Some Disk/shaders"),
            "custom path"
        );
        assert_eq!(shown("env.HUD", "fps, memory"), "fps, memory");
        assert_eq!(shown("exe", r"D:\Some Disk\g.exe"), "custom path");
        assert_eq!(
            shown("exe", r"C:\GOG\Some Game\g.exe"),
            r"C:\GOG\Some Game\g.exe"
        );
    }

    #[test]
    fn a_row_with_an_odd_name_is_spelt_out_locked_and_not_unsettable() {
        let line = |key: &str| EnvLine {
            key: key.to_owned(),
            value: "1".to_owned(),
            source: EnvSource::Layer { layer: Layer::User },
            state: EnvState::Applies,
        };
        let report = EnvReport {
            gogid: "1".to_owned(),
            user_file: std::path::PathBuf::new(),
            built: true,
            lines: vec![line("\u{410}PI_KEY"), line("API_KEY")],
            wrapper: None,
            display: None,
            warnings: Vec::new(),
        };
        let rows = vars_of(report);
        assert_eq!(rows.len(), 2, "nothing is dropped");
        assert_eq!(rows[0].name, "\\u{410}PI_KEY");
        assert!(rows[0].locked && !rows[0].own);
        assert_eq!(rows[1].name, "API_KEY");
        assert!(!rows[1].locked && rows[1].own);
    }

    #[test]
    fn a_stray_row_the_users_layer_sets_carries_its_stored_name_and_one_from_elsewhere_does_not() {
        let line = |key: &str, layer: Layer| EnvLine {
            key: key.to_owned(),
            value: "1".to_owned(),
            source: EnvSource::Layer { layer },
            state: EnvState::Applies,
        };
        let report = EnvReport {
            gogid: "1".to_owned(),
            user_file: std::path::PathBuf::new(),
            built: true,
            lines: vec![
                line("\u{410}PI_KEY", Layer::User),
                line("A B", Layer::Default),
                line("API_KEY", Layer::User),
            ],
            wrapper: None,
            display: None,
            warnings: Vec::new(),
        };
        let rows = vars_of(report);
        assert!(rows[0].stray && !rows[0].own);
        assert_eq!(
            gogo_contract::actions::from_stored_key(&rows[0].stored).as_deref(),
            Some("\u{410}PI_KEY")
        );
        assert!(rows[1].stray && rows[1].stored.is_empty() && !rows[1].own);
        assert!(!rows[2].stray && rows[2].stored.is_empty() && rows[2].own);
    }

    #[test]
    fn a_stray_name_over_the_removable_size_gets_no_stored_name() {
        let line = |key: String| EnvLine {
            key,
            value: "1".to_owned(),
            source: EnvSource::Layer { layer: Layer::User },
            state: EnvState::Applies,
        };
        let longest = "\u{410}".repeat(gogo_contract::actions::MAX_STORED_KEY / 2);
        let report = EnvReport {
            gogid: "1".to_owned(),
            user_file: std::path::PathBuf::new(),
            built: true,
            lines: vec![line(longest.clone()), line(format!("{longest}\u{410}"))],
            wrapper: None,
            display: None,
            warnings: Vec::new(),
        };
        let rows = vars_of(report);
        assert_eq!(longest.len(), gogo_contract::actions::MAX_STORED_KEY);
        assert!(rows[0].stray && !rows[0].stored.is_empty());
        assert!(rows[1].stray && rows[1].stored.is_empty());
    }

    #[test]
    fn a_look_alike_is_spelt_out_and_cannot_be_mistaken_for_another() {
        // A Cyrillic А (U+0410), then a space and a backslash.
        assert_eq!(shown_name("\u{410}PI_KEY"), "\\u{410}PI_KEY");
        assert_ne!(shown_name("\u{410}PI_KEY"), shown_name("API_KEY"));
        assert_eq!(shown_name("A B\\"), "A\\u{20}B\\u{5c}");
        // A name that already looks like an escape is not the same as the one it spells.
        assert_ne!(shown_name("\\u{410}"), shown_name("\u{410}"));
    }
}
