//! How to update a Mac game (#1216): the `build` lines of `apps show`. Reads caches and
//! records only. What it prints is pasted into a shell, so a value from a record or from
//! GOG is printed only in the form it should have.

use std::collections::BTreeSet;
use std::path::Path;

use super::apps::App;
use super::{compat, guarded, launch::LaunchToml, rebuild};
use crate::gog::build_hint::{BuildHint, State, Words};
use crate::gog::content::Lane;
use crate::gog::depot::{self, CacheCheck, CacheWant};
use crate::gog::{lane, language};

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
                blocked(app).map_or_else(|| depot_way(app, hint), |why| vec![why])
            }
            State::Unknown | State::Current => Vec::new(),
        };
        return hint.lines(&Words {
            refresh: format!("gogo builds {id} refreshes"),
            gone: "GOG no longer lists the installed build".into(),
            way,
        });
    }
    if !from_installer(app) {
        return Vec::new();
    }
    vec![
        "newest: unknown (gogo doesn't record the version of a game from an offline installer)"
            .into(),
        blocked(app).unwrap_or_else(|| {
            let state = crate::state::State::load();
            let installer = state.ok().and_then(|state| {
                lane::downloaded_installer(&state.installs, id.parse().ok()?, downloads)
            });
            let way = match installer {
                Some(_) => format!("gogo update {id} downloads a newer installer if there is one"),
                None => format!("gogo download {id} --os windows gets the current installer"),
            };
            format!(
                "update: {way}. Building from it starts fresh: your saves stay in the old folder"
            )
        }),
    ]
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
    let code = |l: Option<&String>| l.filter(|l| is_code(l)).cloned();
    let known = code(content.and_then(|c| c.language.as_ref()));
    // Of another build: it says what was asked for last, so it is shown, not relied on.
    let of_cache = code(record.as_ref().and_then(|r| r.language.as_ref()));

    let verb = match hint.state {
        State::Gone => "rebuild",
        _ => "update",
    };
    let mut way = match (&root, &of_cache) {
        (Some(root), Some(of_cache))
            if installed == cached && holds(root, newest, of_cache, &cached) =>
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
    };
    if !app.bundle_present {
        way.push("the app is missing: the new one goes into the folder you run this in".into());
    }
    way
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

/// Whether `s` has the form of a language code: `de`, `de-DE`, `zh-Hans`.
fn is_code(s: &str) -> bool {
    let mut parts = s.split('-');
    let word = |p: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric())
    };
    parts.next().is_some_and(|p| word(p, 2..=3)) && parts.all(|p| word(p, 2..=8))
}

/// Whether the app says it was built from an offline installer.
fn from_installer(app: &App) -> bool {
    let read = || {
        let path = app.bundle.as_ref()?;
        let path = path.join("Contents/Resources/gogo-launch.toml");
        let raw = guarded::read(&path).ok()?;
        LaunchToml::parse(&String::from_utf8_lossy(&raw), &path).ok()
    };
    app.content
        .as_ref()
        .is_some_and(|c| c.lane == Lane::Installer)
        && read().is_some_and(|t| t.built_from() == compat::Lane::Installer)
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
            ("", false),
            ("English", false),
            ("de-", false),
            ("-de", false),
            ("de DE", false),
        ] {
            assert_eq!(is_code(code), ok, "{code}");
        }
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
