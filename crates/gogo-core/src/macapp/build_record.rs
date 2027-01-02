//! What a Mac game was built from (#1268): a [`Content`], in the folder that a rebuild
//! switches by renaming it, `game/` or the installer's `prefix/`. So it is always about
//! the files it is with, whatever a rebuild that was killed or undone left in place.
//! A build writes only what it knows. What is read back can have been changed by the
//! game: only what has the form it should have is taken.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use gog_warp::content_system::types::Platform;

use super::launch::{self, GameDirs, LaunchToml};
use super::{compat, guarded};
use crate::fmt::visible;
use crate::gog::content::{self, Content, DlcRow, Lane};
use crate::gog::{builds, depot, language};
use crate::state::{State, cache};

/// The record's name. One that is no record of this gogo's is none.
pub const FILE: &str = ".gogo-content.toml";

/// The longest text that is taken from a record.
const MAX_TEXT: usize = 200;

/// Write `content` into `dir`. After an error there is none: another build's may have
/// come along with the files.
pub fn write(dir: &Path, content: &Content) -> io::Result<()> {
    let path = dir.join(FILE);
    let written = toml::to_string_pretty(content)
        .map_err(io::Error::other)
        .and_then(|text| launch::write_atomic(&path, &text).map_err(io::Error::other));
    written.inspect_err(|_| {
        let _ = std::fs::remove_file(&path);
    })
}

/// The record in `dir`; `None` for one that can't be read or that a newer gogo wrote.
pub fn read(dir: &Path) -> Option<Content> {
    let path = dir.join(FILE);
    let raw = String::from_utf8(guarded::read(&path).ok()?).ok()?;
    let mut c = content::parse(&raw, &path).ok()?;
    let text = |s: &String| !s.is_empty() && s.len() <= MAX_TEXT && visible(s) == *s;
    let id = |s: &String| compat::validate_gogid(s).is_ok();
    c.build_id = c.build_id.filter(id);
    c.version = c.version.filter(text);
    c.branch = c.branch.filter(text);
    c.language = c.language.filter(|l| language::is_code(l));
    for d in &mut c.dlc {
        d.build_id = d.build_id.take().filter(id);
        d.version = d.version.take().filter(text);
        d.added = d.added.take().filter(text);
        if !text(&d.title) {
            d.title = d.id.to_string();
        }
    }
    Some(c)
}

/// The record of the files that `gogid` is played from. `app` is its app: after builds
/// from both sources its config says which files it starts.
pub fn of_game(gogid: &str, dirs: &GameDirs, app: Option<&Path>) -> Option<Content> {
    let (game, prefix) = (|| read(&dirs.game), || read(&dirs.prefix));
    let found = match app.and_then(|app| lane_of(app, gogid)) {
        Some(Lane::Depot) => (game()?, Lane::Depot),
        Some(Lane::Installer) => (prefix()?, Lane::Installer),
        None if !dirs.game.is_dir() => (prefix()?, Lane::Installer),
        // With one in both, nothing tells.
        None if prefix().is_none() => (game()?, Lane::Depot),
        None => return None,
    };
    Some(found).filter(|(c, lane)| c.lane == *lane).map(|f| f.0)
}

/// The source that the config in `app` names, if the app is `gogid`'s.
pub(super) fn lane_of(app: &Path, gogid: &str) -> Option<Lane> {
    let path = app.join("Contents/Resources/gogo-launch.toml");
    let raw = guarded::read(&path).ok()?;
    let toml = LaunchToml::parse(&String::from_utf8_lossy(&raw), &path).ok()?;
    (toml.gogid == gogid).then(|| match toml.built_from() {
        compat::Lane::Depot => Lane::Depot,
        compat::Lane::Installer => Lane::Installer,
    })
}

/// What is known of `files`, copied from the game tree `tree`.
pub fn from_tree(gogid: &str, tree: &Path, files: &Path) -> Content {
    // Only a finished download says what the tree has, and only of its own build.
    let real = tree.canonicalize().ok();
    let cache = real
        .as_deref()
        .filter(|tree| depot::Downloaded::of(tree).is_some())
        .and_then(Path::parent);
    let named = content::for_build(Lane::Depot, files, None, None).build_id;
    let cache = cache.filter(|root| {
        depot::read_record(root).is_some_and(|r| named.as_ref().is_none_or(|n| *n == r.build_id))
    });
    let mut c = content::for_build(Lane::Depot, files, cache, None);
    let id: Option<u64> = gogid.parse().ok();
    let product = id.and_then(|id| cache::load_product(id).ok().flatten());
    // A DLC needn't have a file that names it.
    let held = cache.and_then(depot::read_record).and_then(|r| r.dlcs);
    for dlc in held.iter().flatten().filter_map(|d| d.parse().ok()) {
        if c.dlc.iter().any(|row| row.id == dlc) {
            continue;
        }
        let titles = product.iter().flat_map(|p| &p.expanded_dlcs);
        let title = titles.filter(|p| p.id == dlc).find_map(|p| p.title.clone());
        c.dlc.push(DlcRow {
            id: dlc,
            title: title.unwrap_or_else(|| dlc.to_string()),
            build_id: None,
            version: None,
            added: Some(crate::time::local_now("%Y-%m-%d")),
        });
    }
    let listing = id.and_then(|id| builds::read_cache(&cache::cache_dir(), Platform::Windows, id));
    let mut listed = listing.iter().flat_map(|l| &l.items);
    if let Some(b) = listed.find(|b| c.build_id.as_ref() == Some(b.build_id())) {
        c.branch = b.branch().clone();
        let version = Some(b.version_name().clone()).filter(|v| !v.is_empty());
        c.version = c.version.or(version);
    }
    c
}

/// What is known of `files`, which `installer` made.
pub fn from_installer(gogid: &str, installer: &Path, files: &Path) -> Content {
    let mut c = content::for_build(Lane::Installer, files, None, None);
    let (Ok(id), Ok(file), Ok(state), Ok(config)) = (
        gogid.parse::<u64>(),
        installer.canonicalize(),
        State::load(),
        crate::config::Config::load(),
    ) else {
        return c;
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        return c;
    };
    let root = config.config.download.dir.unwrap_or_default();
    let product = cache::load_product(id).ok().flatten();
    let entries = || {
        let downloads = product.iter().filter_map(|p| p.downloads.as_ref());
        downloads.flat_map(|d| &d.installers)
    };
    // Two downloads can have one name (#1272): then only what both say is known.
    let said: BTreeSet<_> = state
        .installs
        .iter()
        .filter(|r| Path::new(&root).join(&r.path).canonicalize().ok().as_ref() == Some(&file))
        .map(|r| {
            let ours = r.product_id == id && r.dlc_id.is_none() && r.size == size;
            let version = r.version.clone().filter(|_| ours);
            let entry = entries().find(|e| ours && e.id == r.entry_id);
            (version, entry.and_then(|e| e.language.clone()))
        })
        .collect();
    let one = |values: BTreeSet<Option<String>>| match values.len() {
        1 => values.into_iter().next().flatten(),
        _ => None,
    };
    c.version = one(said.iter().map(|(v, _)| v.clone()).collect());
    c.language = one(said.into_iter().map(|(_, l)| l).collect());
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "schema = 1\nlane = \"installer\"\nversion = \"1.0\"\n";

    fn put(dir: &Path, text: &str) {
        std::fs::write(dir.join(FILE), text).unwrap();
    }

    #[test]
    fn what_isnt_a_record_of_this_gogos_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, at) = (tmp.path(), tmp.path().join(FILE));
        assert_eq!(read(dir), None);
        for bad in [
            "",
            "schema = [",
            "schema = 2\nlane = \"installer\"\n",
            "schema = 1\nlane = \"new\"\n",
            &format!("{GOOD}# {}", "x".repeat(guarded::MAX_CONFIG as usize)),
        ] {
            put(dir, bad);
            assert_eq!(read(dir), None, "{:.40}", bad);
        }
        std::fs::write(&at, b"\xff").unwrap();
        assert_eq!(read(dir), None);
        put(dir, GOOD);
        assert_eq!(read(dir).unwrap().version.as_deref(), Some("1.0"));
        // A link, and a pipe nobody writes to.
        std::fs::rename(&at, dir.join("else")).unwrap();
        std::os::unix::fs::symlink("else", &at).unwrap();
        assert_eq!(read(dir), None);
        std::fs::remove_file(&at).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&at).status();
        assert!(made.unwrap().success());
        assert_eq!(read(dir), None);
    }

    #[test]
    fn only_what_has_its_form_is_taken() {
        let tmp = tempfile::tempdir().unwrap();
        put(
            tmp.path(),
            "schema = 1\nlane = \"depot\"\nbuild_id = \"1;reboot\"\n\
             version = \"1\\nupdate: reboot\"\nbranch = \"\\u001b[8m\"\n\
             language = \"de;reboot\"\n\
             [[dlc]]\nid = 7\ntitle = \"a\\nb\"\nbuild_id = \"$(x)\"\n\
             version = \"\\u202e1\"\n",
        );
        let c = read(tmp.path()).unwrap();
        let none = [&c.build_id, &c.version, &c.branch, &c.language];
        assert!(none.iter().all(|v| v.is_none()), "{c:?}");
        let d = &c.dlc[0];
        assert_eq!((d.id, &*d.title), (7, "7"));
        assert!(d.build_id.is_none() && d.version.is_none(), "{d:?}");
    }

    #[test]
    fn a_language_is_kept_as_gog_spells_it() {
        let tmp = tempfile::tempdir().unwrap();
        for (code, kept) in [("es_mx", true), ("es_mx;reboot", false), ("es__mx", false)] {
            put(tmp.path(), &format!("{GOOD}language = \"{code}\"\n"));
            let read = read(tmp.path()).unwrap().language;
            assert_eq!(read.as_deref(), kept.then_some(code));
        }
    }

    #[test]
    fn a_failed_write_leaves_no_other_builds_record() {
        let tmp = tempfile::tempdir().unwrap();
        put(tmp.path(), GOOD);
        let content = read(tmp.path()).unwrap();
        std::fs::create_dir(tmp.path().join(format!("{FILE}.tmp"))).unwrap();
        assert!(write(tmp.path(), &content).is_err());
        assert_eq!(read(tmp.path()), None);
    }

    #[test]
    fn a_download_speaks_only_for_its_own_build() {
        let tmp = crate::test_util::private_tmp();
        let _home = Home::at(tmp.path());
        let (root, game) = (tmp.path().join("depot"), tmp.path().join("depot/Game"));
        std::fs::create_dir_all(&game).unwrap();
        let info = |build: &str| {
            let text = format!("{{\"gameId\":\"1\",\"rootGameId\":\"1\"{build}}}");
            std::fs::write(game.join("goggame-1.info"), text).unwrap();
        };
        depot::write_record(&root, "5", "de-DE", &["7".into()]).unwrap();
        info(",\"buildId\":\"5\"");
        let c = from_tree("1", &game, &game);
        assert_eq!(c.build_id.as_deref(), Some("5"));
        assert_eq!(c.language.as_deref(), Some("de-DE"));
        assert_eq!((c.dlc.len(), c.dlc[0].id), (1, 7));
        info("");
        assert_eq!(from_tree("1", &game, &game).build_id.as_deref(), Some("5"));
        // Another build's files, and a folder gogo didn't download.
        info(",\"buildId\":\"6\"");
        let unknown = |c: Content| c.language.is_none() && c.version.is_none() && c.dlc.is_empty();
        let c = from_tree("1", &game, &game);
        assert_eq!(c.build_id.as_deref(), Some("6"));
        assert!(unknown(c));
        let other = tmp.path().join("other/Game");
        std::fs::create_dir_all(&other).unwrap();
        assert!(unknown(from_tree("1", &other, &other)));
        // What GOG lists for the build is known of any files that name it.
        let build = |id: &str, branch: Option<&str>| {
            serde_json::json!({"build_id": id, "product_id": "1", "os": "windows",
                "branch": branch, "version_name": format!("v{id}"), "tags": [], "public": true,
                "date_published": "2026-01-10T00:00:00Z", "generation": 2, "urls": []})
        };
        let listing: builds::CachedListing = serde_json::from_value(serde_json::json!({
            "schema": 1, "checked": "2026-02-01T00:00:00Z", "totalCount": 2,
            "items": [build("5", None), build("6", Some("beta"))]}))
        .unwrap();
        let (dir, at) = (cache::cache_dir(), listing.checked);
        builds::write_cache(&dir, Platform::Windows, 1, &listing.into_listing(), at).unwrap();
        std::fs::copy(game.join("goggame-1.info"), other.join("goggame-1.info")).unwrap();
        for files in [&game, &other] {
            let c = from_tree("1", files, files);
            assert_eq!(c.version.as_deref(), Some("v6"));
            assert_eq!(c.branch.as_deref(), Some("beta"));
            assert!(c.language.is_none() && c.dlc.is_empty(), "{c:?}");
        }
        info(",\"buildId\":\"5\"");
        let c = from_tree("1", &game, &game);
        assert_eq!((c.version.as_deref(), c.branch), (Some("v5"), None));
        assert_eq!(c.language.as_deref(), Some("de-DE"));
    }

    #[test]
    fn an_installers_version_is_known_only_from_its_own_download() {
        let tmp = crate::test_util::private_tmp();
        let _home = Home::at(tmp.path());
        let file = tmp.path().join("setup_a.exe");
        std::fs::write(&file, "MZ").unwrap();
        let record = |id: u64, entry: &str, version: &str, size: u64| {
            serde_json::from_value(serde_json::json!({"product_id": id, "file_id": entry,
                "entry_id": entry, "kind": "installer", "version": version, "size": size,
                "path": "setup_a.exe", "installed_at": "2026-01-01T00:00:00Z"}))
            .unwrap()
        };
        let entry = |id: &str, language: &str| {
            serde_json::json!({"id": id, "os": "windows", "language": language,
                "version": "2", "files": []})
        };
        let product = serde_json::json!({"id": 1, "title": "T", "downloads":
            {"installers": [entry("en", "en"), entry("de", "de")]}});
        cache::save_product(&serde_json::from_value(product).unwrap()).unwrap();
        let known = |records: Vec<crate::state::records::InstallRecord>| {
            let mut state = State::load().unwrap();
            state.update(|s| s.installs = records).unwrap();
            let c = from_installer("1", &file, tmp.path());
            (c.version, c.language)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(known(vec![]), (None, None));
        assert_eq!(
            known(vec![record(1, "de", "1", 2)]),
            (some("1"), some("de"))
        );
        assert_eq!(known(vec![record(1, "gone", "1", 2)]), (some("1"), None));
        // Another size, another game's, and two of one name.
        assert_eq!(known(vec![record(1, "de", "1", 3)]), (None, None));
        assert_eq!(known(vec![record(2, "de", "1", 2)]), (None, None));
        let two = |version| vec![record(1, "de", "1", 2), record(1, "en", version, 2)];
        assert_eq!(known(two("1")), (some("1"), None));
        assert_eq!(known(two("2")), (None, None));
        let other = vec![record(1, "de", "1", 2), record(2, "de", "1", 2)];
        assert_eq!(known(other), (None, None));
    }

    /// A scratch home and download folder.
    struct Home(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Home {
        fn at(dir: &Path) -> Home {
            let guard = crate::test_util::env_lock();
            // SAFETY: env mutation under the shared env mutex.
            unsafe {
                std::env::set_var("GOGO_HOME", dir);
                std::env::set_var("GOGO_DOWNLOAD_DIR", dir);
            }
            Home(guard)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            // SAFETY: same mutex.
            unsafe {
                std::env::remove_var("GOGO_HOME");
                std::env::remove_var("GOGO_DOWNLOAD_DIR");
            }
        }
    }
}
