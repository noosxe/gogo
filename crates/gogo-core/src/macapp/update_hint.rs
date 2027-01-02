//! How to update a Mac game (#1216): the `build` lines of `apps show`. Reads caches and
//! records only. What it prints is pasted into a shell, so a value from a record or from
//! GOG is printed only in the form it should have.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::apps::App;
use super::{build_record, compat, launch, rebuild};
use crate::fmt::visible;
use crate::gog::build_hint::{BuildHint, State, Words};
use crate::gog::content::Lane;
use crate::gog::depot::{self, CacheCheck, CacheWant};
use crate::gog::{lane, language};
use crate::state::cache;

/// The `build` lines of `app` on this kind of host. `downloads` is the download folder.
pub fn build_lines(app: &App, on_linux: bool, downloads: &Path) -> Vec<String> {
    // A Linux build that was cut off has no launch file to tell it by.
    if !app.linux && !on_linux {
        return lines(app, downloads);
    }
    let hint = app.build.as_ref();
    hint.map_or_else(Vec::new, |hint| hint.show_lines(&app.gogid))
}

/// The lines for `app`, a Mac game; none when there is nothing to compare.
fn lines(app: &App, downloads: &Path) -> Vec<String> {
    if compat::validate_gogid(&app.gogid).is_err() {
        return Vec::new();
    }
    let id = &app.gogid;
    if let Some(hint) = &app.build {
        let way = match hint.state {
            State::Newer | State::Gone => {
                blocked(app).map_or_else(|| way_on(app, hint, downloads), |why| vec![why])
            }
            State::Unknown | State::Current => Vec::new(),
        };
        return hint.lines(&Words {
            refresh: format!("gogo builds {id} refreshes"),
            gone: "GOG no longer lists the installed build".into(),
            unknown: match hint.lane {
                Lane::Depot => "gogo builds checks".into(),
                Lane::Installer if downloaded(id, downloads).is_empty() => {
                    "gogo list --refresh checks".into()
                }
                Lane::Installer => {
                    format!("gogo update {id} checks, and downloads a newer installer")
                }
            },
            way,
        });
    }
    if !from_installer(app) {
        return Vec::new();
    }
    let why = match app.content_derived {
        true => "gogo doesn't record the version of a game from an offline installer",
        false => "gogo doesn't know which version this game was built from",
    };
    let way = blocked(app).unwrap_or_else(|| {
        let (all, mine) = (downloaded(id, downloads), language_of(app));
        fresh(&match all.iter().any(|d| d.updates(&mine)) {
            true => format!("gogo update {id} downloads a newer installer if there is one"),
            false => current(app),
        })
    });
    vec![format!("newest: unknown ({why})"), way]
}

fn fresh(way: &str) -> String {
    format!("update: {way}. Building from it starts fresh: your saves stay in the old folder")
}

/// In the game's language, which needs no option when it is the configured one.
fn current(app: &App) -> String {
    let usual = crate::config::Config::load().map(|l| l.config.gog.language);
    let other = language_of(app).filter(|l| usual.as_ref().ok() != Some(l));
    let option = other.map_or_else(String::new, |l| format!(" --language {l}"));
    let id = &app.gogid;
    format!("gogo download {id} --os windows{option} gets the current installer")
}

/// The language that `app`, from an installer, was recorded in.
fn language_of(app: &App) -> Option<String> {
    if app.content_derived {
        return None;
    }
    let language = app.content.as_ref()?.language.clone();
    language.filter(|l| language::is_code(l))
}

/// An installer of the game in the download folder.
struct Download {
    file: PathBuf,
    version: Option<String>,
    /// As the cached catalog has it.
    language: Option<String>,
    /// It is this game's alone: two games' can have one name (#1272).
    alone: bool,
}

impl Download {
    /// Whether it is in `mine`, the game's language: building from another would change
    /// the game's. `None` when that isn't known.
    fn fits(&self, mine: &Option<String>) -> Option<bool> {
        Some((mine.as_ref()?).eq_ignore_ascii_case(self.language.as_ref()?))
    }

    /// Whether `gogo update`, which keeps each one's language, gets one for the game.
    fn updates(&self, mine: &Option<String>) -> bool {
        mine.is_none() || self.fits(mine) == Some(true)
    }
}

fn downloaded(id: &str, downloads: &Path) -> Vec<Download> {
    let (Ok(id), Ok(state)) = (id.parse(), crate::state::State::load()) else {
        return Vec::new();
    };
    let product = cache::load_product(id).ok().flatten();
    let listed = product.and_then(|p| p.downloads);
    let entries = || listed.iter().flat_map(|d| &d.installers);
    lane::downloaded_installers(&state.installs, id, downloads)
        .map(|r| Download {
            file: downloads.join(&r.path),
            version: r.version.clone(),
            language: entries()
                .find(|e| e.id == r.entry_id)
                .and_then(|e| e.language.clone()),
            alone: state.installs.iter().filter(|o| o.path == r.path).count() == 1,
        })
        .collect()
}

/// How to update a game that is behind.
fn way_on(app: &App, hint: &BuildHint, downloads: &Path) -> Vec<String> {
    let mut way = match hint.lane {
        Lane::Depot => depot_way(app, hint),
        Lane::Installer => vec![installer_way(app, hint, downloads)],
    };
    if !way.is_empty() && !app.bundle_present {
        way.push("the app is missing: the new one goes into the folder you run this in".into());
    }
    way
}

/// The command for a game from an offline installer.
fn installer_way(app: &App, hint: &BuildHint, downloads: &Path) -> String {
    let id = &app.gogid;
    let all = downloaded(id, downloads);
    let newest = hint.newest.as_ref().map(|n| n.version.as_str());
    let mine = language_of(app);
    let (newer, older): (Vec<_>, Vec<_>) =
        (all.iter()).partition(|d| d.version.as_deref() == newest);
    let newer: Vec<_> = (newer.into_iter())
        .filter(|d| d.fits(&mine) != Some(false))
        .collect();
    let file = match newer[..] {
        [d] if d.alone && d.fits(&mine) == Some(true) => typed(&d.file),
        _ => None,
    };
    fresh(&if let Some(file) = file {
        format!(
            "gogo mac-app {file} --yes builds from the newer installer, which gogo has downloaded"
        )
    } else if !newer.is_empty() {
        "gogo has downloaded the newer installer. Build from it with gogo mac-app <installer.exe>"
            .into()
    } else if older.iter().any(|d| d.updates(&mine)) {
        format!("gogo update {id} downloads the newer installer")
    } else {
        current(app)
    })
}

/// `file` to paste into a shell, if it can be shown as it is. A path from the root is
/// never read as an option.
fn typed(file: &Path) -> Option<String> {
    let text = file.to_str().filter(|t| visible(t) == *t)?;
    file.is_absolute().then(|| launch::sh_quote(text))
}

/// Why no command updates the game now.
fn blocked(app: &App) -> Option<String> {
    let id = &app.gogid;
    if rebuild::unsettled(id) {
        return Some(format!(
            "update: a rebuild was cut off: run gogo mac-app setup {id} first"
        ));
    }
    if app.bundle_other.is_some() {
        return Some("update: this game has two apps: remove the one you don't use first".into());
    }
    // #1221.
    app.portable.then(|| {
        "update: no command yet: a rebuilt portable app keeps playing the old files".into()
    })
}

/// The commands for a game from the depot, and what to know before running them. Empty
/// when a part of them can't be told or isn't of the form it should have.
fn depot_way(app: &App, hint: &BuildHint) -> Vec<String> {
    let id = &app.gogid;
    let newest = hint.newest.as_ref().and_then(|n| n.id.as_deref());
    let Some(newest) = newest.filter(|n| compat::validate_gogid(n).is_ok()) else {
        return Vec::new();
    };
    let root = id.parse().ok().and_then(|id| {
        depot::cache_roots(depot::default_cache_dir().as_deref(), id, None).map(|r| r.0)
    });
    let record = root.as_deref().and_then(depot::read_record);
    let content = app.content.as_ref();
    let installed: BTreeSet<u64> = content.iter().flat_map(|c| &c.dlc).map(|d| d.id).collect();
    let cached: Option<BTreeSet<u64>> = record
        .iter()
        .flat_map(|r| r.dlcs.iter().flatten())
        .map(|d| d.parse().ok())
        .collect();
    let Some(cached) = cached else {
        return Vec::new();
    };
    let code = |l: Option<&String>| l.filter(|l| language::is_code(l)).cloned();
    let known = code(content.and_then(|c| c.language.as_ref()));
    // Of another build: it says what was asked for last, so it is shown, not relied on.
    let of_cache = code(record.as_ref().and_then(|r| r.language.as_ref()));

    // One that is known from before the cache was another language's.
    let in_it =
        |l: &str| (known.as_deref()).is_none_or(|k| k == l || language::same_language(k, l));

    let verb = match hint.state {
        State::Gone => "rebuild",
        _ => "update",
    };
    match (&root, &of_cache) {
        (Some(root), Some(of_cache))
            if installed == cached && in_it(of_cache) && holds(root, newest, of_cache, &cached) =>
        {
            vec![
                format!("{verb}: gogo mac-app {id} --yes"),
                format!("gogo has downloaded it already, in {of_cache}"),
            ]
        }
        _ => {
            let mut options = String::new();
            let other = known.as_ref().or(of_cache.as_ref());
            let other = other.filter(|l| !l.eq_ignore_ascii_case(language::DEFAULT));
            if let Some(l) = other {
                options.push_str(&format!(" --language {l}"));
            }
            // A DLC left out would stay in the cache as it is, an older build's.
            for dlc in installed.union(&cached) {
                options.push_str(&format!(" --dlc {dlc}"));
            }
            // Without it, the download is the default branch's.
            if hint.branch.is_some() {
                options.push_str(&format!(" --build {newest}"));
            }
            let mut way = vec![format!(
                "{verb}: gogo depot {id}{options} && gogo mac-app {id} --yes"
            )];
            if known.is_none() && other.is_none() {
                way.push(
                    "gogo doesn't know this game's language: add --language <code> if it isn't \
                     English"
                        .into(),
                );
            }
            way
        }
    }
}

/// Whether the cache at `root` is build `build` whole, in `language` with `dlcs`.
fn holds(root: &Path, build: &str, language: &str, dlcs: &BTreeSet<u64>) -> bool {
    let dlcs: Vec<String> = dlcs.iter().map(u64::to_string).collect();
    let want = CacheWant {
        build_id: Some(build),
        language: Some(language),
        dlcs: &dlcs,
    };
    lane::find_game_tree(root).is_some() && depot::check_cache(root, &want) == CacheCheck::Complete
}

/// Whether the app says it was built from an offline installer.
fn from_installer(app: &App) -> bool {
    let read = || build_record::lane_of(app.bundle.as_ref()?, &app.gogid);
    app.content
        .as_ref()
        .is_some_and(|c| c.lane == Lane::Installer)
        && read() == Some(Lane::Installer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gog::build_hint::depot_hint;
    use crate::gog::builds::CachedListing;
    use crate::gog::content::{Content, DlcRow};

    const ID: &str = "123";
    const YES: &str = "gogo mac-app 123 --yes";
    const ASK: &str =
        "gogo doesn't know this game's language: add --language <code> if it isn't English";

    /// A game on build 11, with a newer 22 listed (31 and 32 on a branch), in a scratch
    /// home.
    struct Game {
        tmp: tempfile::TempDir,
        app: App,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Game {
        fn new() -> Game {
            let guard = crate::test_util::env_lock();
            let tmp = tempfile::tempdir().unwrap();
            // SAFETY: env mutation under the shared env mutex.
            unsafe { std::env::set_var("GOGO_HOME", tmp.path()) };
            let mut game = Game {
                tmp,
                app: App {
                    gogid: ID.into(),
                    bundle_present: true,
                    ..App::default()
                },
                _guard: guard,
            };
            game.on("11", Some("en-US"), &[]);
            game
        }

        /// Installed: `build` in `language` with `dlcs`.
        fn on(&mut self, build: &str, language: Option<&str>, dlcs: &[u64]) {
            let listed = |id: &str, day: &str, branch: Option<&str>| {
                serde_json::json!({"build_id": id, "product_id": ID, "os": "windows",
                    "branch": branch, "version_name": format!("v{id}"), "tags": [],
                    "public": true, "date_published": format!("2026-01-{day}T00:00:00Z"),
                    "generation": 2, "urls": []})
            };
            let listing: CachedListing = serde_json::from_value(serde_json::json!({
                "schema": 1, "checked": "2026-02-01T00:00:00Z", "totalCount": 4,
                "items": [listed("22", "20", None), listed("11", "10", None),
                    listed("32", "18", Some("legacy")), listed("31", "08", Some("legacy"))]
            }))
            .unwrap();
            let now = "2026-02-01T01:00:00Z".parse().unwrap();
            self.app.build = Some(depot_hint(build, "", Some(&listing), 24, now));
            let dlc = dlcs.iter().map(|&id| DlcRow {
                id,
                title: "Expansion".into(),
                build_id: None,
                version: None,
                added: None,
            });
            self.app.content = Some(Content {
                schema: 1,
                lane: Lane::Depot,
                build_id: Some(build.into()),
                version: None,
                branch: None,
                language: language.map(Into::into),
                dlc: dlc.collect(),
            });
        }

        /// The depot cache holds `build` whole.
        fn cache(&self, build: &str, language: &str, dlcs: &[&str]) {
            let root = self.tmp.path().join("cache/depot").join(ID);
            std::fs::create_dir_all(root.join("Game")).unwrap();
            std::fs::write(root.join("Game/a.exe"), "MZ").unwrap();
            let dlcs: Vec<String> = dlcs.iter().map(|d| d.to_string()).collect();
            depot::write_record(&root, build, language, &dlcs).unwrap();
        }

        /// The lines after the ones that name the builds.
        fn way(&self) -> Vec<String> {
            let mut lines = lines(&self.app, Path::new(""));
            let newest = lines.iter().position(|l| l.starts_with("newest: "));
            let mut way = lines.split_off(newest.unwrap() + 1);
            way.retain(|l| !l.starts_with("default branch: "));
            way
        }
    }

    impl Drop for Game {
        fn drop(&mut self) {
            // SAFETY: same mutex.
            unsafe { std::env::remove_var("GOGO_HOME") };
        }
    }

    #[test]
    fn a_depot_game_is_downloaded_and_rebuilt_with_what_it_has() {
        let mut g = Game::new();
        assert_eq!(
            lines(&g.app, Path::new("")),
            [
                "installed v11 (build 11, default branch, 2026-01-10)".to_string(),
                "newest: v22 is newer (checked 2026-02-01)".into(),
                format!("update: gogo depot 123 && {YES}"),
            ]
        );
        g.on("11", Some("de-DE"), &[456, 7]);
        // The cache has one more: left out, its old files would stay there.
        g.cache("11", "de-DE", &["456", "8"]);
        let all = format!("--dlc 7 --dlc 8 --dlc 456 && {YES}");
        assert_eq!(
            g.way(),
            [format!("update: gogo depot 123 --language de-DE {all}")]
        );
        g.on("31", Some("en-US"), &[]);
        g.cache("31", "en-US", &[]);
        assert_eq!(
            g.way(),
            [format!("update: gogo depot 123 --build 32 && {YES}")]
        );
        g.app.bundle_present = false;
        let missing = "the app is missing: the new one goes into the folder you run this in";
        assert_eq!(g.way()[1..], [missing]);
        g.on("22", None, &[]);
        assert_eq!(g.way(), [""; 0]);
    }

    #[test]
    fn an_unknown_language_is_said() {
        let mut g = Game::new();
        g.on("11", None, &[7]);
        let plain = format!("update: gogo depot 123 --dlc 7 && {YES}");
        assert_eq!(g.way(), [&*plain, ASK]);
        // Downloaded since, without the DLC: in English maybe only by default.
        g.cache("22", "en-US", &[]);
        assert_eq!(g.way(), [&*plain, ASK]);
        g.cache("22", "de-DE", &[]);
        let german = plain.replace("123 --dlc", "123 --language de-DE --dlc");
        assert_eq!(g.way(), [german]);
    }

    #[test]
    fn what_is_in_the_cache_whole_is_not_downloaded_again() {
        let mut g = Game::new();
        g.on("11", None, &[7]);
        g.cache("22", "de-DE", &["7"]);
        let short = [
            format!("update: {YES}"),
            "gogo has downloaded it already, in de-DE".into(),
        ];
        assert_eq!(g.way(), short);
        let long = |g: &Game| assert!(g.way()[0].starts_with("update: gogo depot 123 "));
        // More DLC, less, an older build, a file gone.
        g.cache("22", "de-DE", &["7", "8"]);
        long(&g);
        g.cache("22", "de-DE", &[]);
        long(&g);
        g.cache("21", "de-DE", &["7"]);
        long(&g);
        g.cache("22", "de-DE", &["7"]);
        assert_eq!(g.way(), short);
        let root = g.tmp.path().join("cache/depot/123");
        std::fs::remove_file(root.join("Game/a.exe")).unwrap();
        long(&g);
    }

    #[test]
    fn a_build_gog_no_longer_lists_is_rebuilt() {
        let mut g = Game::new();
        g.on("9", Some("en-US"), &[]);
        assert_eq!(
            lines(&g.app, Path::new(""))[1..],
            [
                "GOG no longer lists the installed build".to_string(),
                "newest: v22 (checked 2026-02-01)".into(),
                format!("rebuild: gogo depot 123 && {YES}"),
            ]
        );
    }

    #[test]
    fn no_command_where_none_is_right() {
        let mut g = Game::new();
        g.app.portable = true;
        let portable = "update: no command yet: a rebuilt portable app keeps playing the old files";
        assert_eq!(g.way(), [portable]);
        g.app.bundle_other = Some("/other.app".into());
        let two = "update: this game has two apps: remove the one you don't use first";
        assert_eq!(g.way(), [two]);
        let journal = rebuild::journal_path(ID);
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        std::fs::write(journal, "cut").unwrap();
        let cut = "update: a rebuild was cut off: run gogo mac-app setup 123 first";
        assert_eq!(g.way(), [cut]);
    }

    #[test]
    fn nothing_odd_gets_into_a_command() {
        let mut g = Game::new();
        g.on("11", Some("de;reboot"), &[]);
        assert_eq!(g.way(), [&*format!("update: gogo depot 123 && {YES}"), ASK]);
        g.cache("11", "en-US", &["7 && reboot"]);
        assert_eq!(g.way(), [""; 0]);
        g.cache("11", "en-US", &[]);
        g.on("31", Some("en-US"), &[]);
        let newest = g.app.build.as_mut().unwrap().newest.as_mut().unwrap();
        newest.id = Some("32;reboot".into());
        assert_eq!(g.way(), [""; 0]);
        g.app.gogid = "1;reboot".into();
        assert_eq!(lines(&g.app, Path::new("")), [""; 0]);
        for (code, ok) in [
            ("de", true),
            ("zh-Hans", true),
            ("es-419", true),
            ("es_mx", true),
            ("es__mx", false),
            ("es_-mx", false),
            ("es_", false),
            ("_mx", false),
            ("es_mx;reboot", false),
            ("", false),
            ("English", false),
            ("de-", false),
            ("-de", false),
            ("de DE", false),
        ] {
            assert_eq!(language::is_code(code), ok, "{code}");
        }
    }

    impl Game {
        /// From an offline installer of `version`, with GOG's at 2.
        fn installed(&mut self, version: Option<&str>) {
            let now = "2026-02-01T01:00:00Z".parse().unwrap();
            self.app.build = version.map(|v| {
                crate::gog::build_hint::installer_hint(v, Some(("2".into(), now)), 24, now)
            });
            let content = self.app.content.as_mut().unwrap();
            content.lane = Lane::Installer;
            content.language = Some("en".into());
            content.version = version.map(Into::into);
            let app = self.tmp.path().join("G.app");
            let _ = std::fs::remove_dir_all(&app);
            crate::macapp::moved::tests::build(&app, ID);
            let toml = app.join("Contents/Resources/gogo-launch.toml");
            let text = std::fs::read_to_string(&toml).unwrap();
            std::fs::write(toml, format!("lane = \"installer\"\n{text}")).unwrap();
            self.app.bundle = Some(app);
        }

        /// The installers that were downloaded, each with its game and version. They are
        /// in the language their name has, `setup_de_…`, else in English.
        fn downloads(&self, all: &[(&str, u64, &str)]) {
            let entry = |l: &str| serde_json::json!({"id": l, "os": "windows", "language": l});
            let listed = [entry("en"), entry("de"), entry("es_mx")];
            let product = serde_json::json!({"id": 123, "title": "G",
                "downloads": {"installers": listed}});
            cache::save_product(&serde_json::from_value(product).unwrap()).unwrap();
            let entry = |path: &str| {
                let other = [
                    ("setup_de_", "de"),
                    ("setup_mx_", "es_mx"),
                    ("setup_gone_", "gone"),
                ];
                let other = other.iter().find(|(name, _)| path.contains(name));
                other.map_or("en", |(_, id)| id)
            };
            let record = |(n, (path, id, version)): (usize, &(&str, u64, &str))| {
                let file = self.tmp.path().join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "MZ").unwrap();
                serde_json::from_value(
                    serde_json::json!({"product_id": id, "file_id": n.to_string(),
                    "entry_id": entry(path), "kind": "installer", "version": version, "size": 2,
                    "path": path, "installed_at": "2026-01-01T00:00:00Z"}),
                )
                .unwrap()
            };
            let records = all.iter().enumerate().map(record).collect();
            let mut state = crate::state::State::load().unwrap();
            state.update(|s| s.installs = records).unwrap();
        }

        fn said(&self) -> Vec<String> {
            lines(&self.app, self.tmp.path())
        }
    }

    const FRESH: &str = ". Building from it starts fresh: your saves stay in the old folder";
    const BY_HAND: &str = "gogo has downloaded the newer installer. Build from it with gogo \
                           mac-app <installer.exe>";

    #[test]
    fn a_game_from_an_installer_says_what_is_newer() {
        let mut g = Game::new();
        g.installed(Some("1"));
        let newer = |way: &str| {
            [
                "installed 1".to_string(),
                "newest: 2 is newer (checked 2026-02-01)".into(),
                format!("update: {way}{FRESH}"),
            ]
        };
        let current = "gogo download 123 --os windows gets the current installer";
        assert_eq!(g.said(), newer(current));
        g.downloads(&[("g/setup_1.exe", 123, "1")]);
        assert_eq!(
            g.said(),
            newer("gogo update 123 downloads the newer installer")
        );
        // Downloaded since.
        g.downloads(&[("g/setup_1.exe", 123, "1"), ("g/setup_2.exe", 123, "2")]);
        let file = g.tmp.path().join("g/setup_2.exe");
        let build = format!(
            "gogo mac-app '{}' --yes builds from the newer installer, which gogo has downloaded",
            file.display()
        );
        assert_eq!(g.said(), newer(&build));
        std::fs::remove_file(file).unwrap();
        assert_eq!(
            g.said(),
            newer("gogo update 123 downloads the newer installer")
        );
        // Twice, and under the name of another game's.
        g.downloads(&[("g/setup_2.exe", 123, "2"), ("h/setup_2.exe", 123, "2")]);
        assert_eq!(g.said(), newer(BY_HAND));
        g.downloads(&[("g/setup_2.exe", 123, "2"), ("g/setup_2.exe", 8, "2")]);
        assert_eq!(g.said(), newer(BY_HAND));
        g.installed(Some("2"));
        assert_eq!(
            g.said(),
            ["installed 2", "newest: 2, up to date (checked 2026-02-01)"]
        );
    }

    #[test]
    fn an_installer_in_another_language_isnt_the_games() {
        let mut g = Game::new();
        g.installed(Some("1"));
        let way = |g: &Game| {
            let line = g.said().pop().unwrap();
            let way = line.strip_prefix("update: ").unwrap();
            way.strip_suffix(FRESH).unwrap().to_string()
        };
        let named = |g: &Game, file: &str| {
            let line = format!("{}' --yes builds from", g.tmp.path().join(file).display());
            way(g).contains(&line)
        };
        let (english, german) = (("g/setup_2.exe", 123, "2"), ("g/setup_de_2.exe", 123, "2"));
        let update = "gogo update 123 downloads the newer installer";
        let download = "gogo download 123 --os windows gets the current installer";
        // Only the German one: updating that gets no English one.
        g.downloads(&[german]);
        assert_eq!(way(&g), download);
        g.downloads(&[("g/setup_de_1.exe", 123, "1")]);
        assert_eq!(way(&g), download);
        g.downloads(&[german, ("g/setup_1.exe", 123, "1")]);
        assert_eq!(way(&g), update);
        g.downloads(&[german, english]);
        assert!(named(&g, english.0), "{}", way(&g));
        // One that GOG doesn't list any more, so nobody knows its language.
        g.downloads(&[("g/setup_gone_2.exe", 123, "2")]);
        assert_eq!(way(&g), BY_HAND);
        g.downloads(&[("g/setup_gone_1.exe", 123, "1")]);
        assert_eq!(way(&g), download);

        g.app.content.as_mut().unwrap().language = Some("de".into());
        g.downloads(&[german, english]);
        assert!(named(&g, german.0), "{}", way(&g));
        g.downloads(&[english]);
        let in_german = "gogo download 123 --os windows --language de gets the current installer";
        assert_eq!(way(&g), in_german);

        // GOG's own code, as `gogo download` compares it.
        g.app.content.as_mut().unwrap().language = Some("es_mx".into());
        let in_spanish = in_german.replace(" de ", " es_mx ");
        assert_eq!(way(&g), in_spanish);
        g.downloads(&[english, ("g/setup_mx_2.exe", 123, "2")]);
        assert!(named(&g, "g/setup_mx_2.exe"), "{}", way(&g));

        // The same with a version that nobody knows.
        g.installed(None);
        g.downloads(&[german]);
        assert_eq!(way(&g), download);
        g.downloads(&[german, ("g/setup_1.exe", 123, "1")]);
        let any = "gogo update 123 downloads a newer installer if there is one";
        assert_eq!(way(&g), any);

        g.installed(Some("1"));
        g.app.content.as_mut().unwrap().language = None;
        g.downloads(&[german]);
        assert_eq!(way(&g), BY_HAND);
        g.downloads(&[("g/setup_1.exe", 123, "1")]);
        assert_eq!(way(&g), update);
    }

    #[test]
    fn what_isnt_known_of_an_installer_is_said() {
        let mut g = Game::new();
        g.installed(Some("1"));
        let hint = g.app.build.as_mut().unwrap();
        (hint.state, hint.newest) = (State::Unknown, None);
        assert_eq!(
            g.said()[1..],
            ["newest: unknown (gogo list --refresh checks)"]
        );
        g.downloads(&[("g/setup_1.exe", 123, "1")]);
        let checks = "newest: unknown (gogo update 123 checks, and downloads a newer installer)";
        assert_eq!(g.said()[1..], [checks]);
        g.installed(None);
        let unknown = "newest: unknown (gogo doesn't know which version this game was built from)";
        let update = "update: gogo update 123 downloads a newer installer if there is one";
        assert_eq!(g.said(), [unknown.to_string(), format!("{update}{FRESH}")]);
        // Built before there were records.
        g.app.content_derived = true;
        let before = "newest: unknown (gogo doesn't record the version of a game from an offline \
                      installer)";
        assert_eq!(g.said()[0], before);
    }

    /// The command as a shell reads it: always that one file, and never an option.
    #[test]
    fn a_downloads_name_is_safe_in_a_shell() {
        let mut g = Game::new();
        g.installed(Some("1"));
        for path in [
            "it's $(touch x) `y` \"z\"; & *\\/setup_a'b$HOME !.exe",
            "-rf/setup_--yes.exe",
            "--out=x/setup_ -y.exe",
        ] {
            g.downloads(&[(path, 123, "2")]);
            let line = g.said().pop().unwrap();
            let words = line.strip_prefix("update: gogo mac-app ").unwrap();
            let (file, _) = words.split_once(" --yes builds from").unwrap();
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("printf '<%s>' {file}")])
                .output()
                .unwrap();
            let read = String::from_utf8(out.stdout).unwrap();
            assert_eq!(read, format!("<{}>", g.tmp.path().join(path).display()));
            assert!(read.starts_with("</"), "{read}");
        }
        for path in ["a\nb/setup_2.exe", "a/setup_\u{202e}2.exe"] {
            g.downloads(&[(path, 123, "2")]);
            assert_eq!(g.said()[2], format!("update: {BY_HAND}{FRESH}"));
        }
        assert_eq!(typed(Path::new("-rf/setup.exe")), None);
    }

    #[test]
    fn a_download_in_another_language_isnt_what_the_game_has() {
        let mut g = Game::new();
        g.on("11", Some("de-DE"), &[]);
        g.cache("22", "fr-FR", &[]);
        let german = format!("update: gogo depot 123 --language de-DE && {YES}");
        assert_eq!(g.way(), [german]);
        g.on("11", Some("en-US"), &[]);
        assert_eq!(g.way(), [format!("update: gogo depot 123 && {YES}")]);
    }

    #[test]
    fn a_stale_list_names_the_command_that_refreshes_it() {
        let mut g = Game::new();
        g.app.build.as_mut().unwrap().stale = true;
        let said = "newest: v22 is newer (checked 2026-02-01) (gogo builds 123 refreshes)";
        assert_eq!(lines(&g.app, Path::new(""))[1], said);
    }

    /// A build on Linux that failed early left its game without a launch file.
    #[test]
    fn linux_never_gets_a_macs_commands() {
        let mut g = Game::new();
        g.app.bundle_present = false;
        let linux = g.app.build.as_ref().unwrap().show_lines(ID);
        assert!(linux.contains(&"update: gogo linux-app 123 --yes".to_string()));
        let none = Path::new("");
        assert_eq!(build_lines(&g.app, true, none), linux);
        assert_eq!(build_lines(&g.app, false, none), lines(&g.app, none));
        g.app.linux = true;
        assert_eq!(build_lines(&g.app, false, none), linux);
    }

    #[test]
    fn a_version_name_cant_forge_a_line() {
        let mut g = Game::new();
        let hint = g.app.build.as_mut().unwrap();
        hint.version = "1\u{1b}[8m".into();
        hint.branch = Some("b\nupdate: reboot".into());
        hint.newest.as_mut().unwrap().version = "2\nupdate: reboot".into();
        hint.default_newer = hint.newest.clone();
        for lines in [lines(&g.app, Path::new("")), hint_lines(&g)] {
            assert!(
                lines.iter().all(|l| !l.contains(['\n', '\u{1b}'])),
                "{lines:?}"
            );
            assert!(lines[0].starts_with("installed 1\\u{1b}[8m (build 11, branch b\\u{a}"));
            assert!(lines[1].starts_with("newest: 2\\u{a}update: reboot is newer"));
        }
    }

    fn hint_lines(g: &Game) -> Vec<String> {
        g.app.build.as_ref().unwrap().show_lines(ID)
    }
}
