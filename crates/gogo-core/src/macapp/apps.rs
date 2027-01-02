//! `gogo apps`: the games gogo set up here, one per `games/<gogid>/`
//! (prefix, game files, `state.toml`), with the launch logs and the
//! override file that go with each. A Mac game has its `.app`; a Linux one
//! (design 18 §10) its menu entry, `gogo-<gogid>.desktop`. Listing reads
//! only; [`remove`] deletes a game's state, and on Linux its menu entry,
//! but never a `.app`.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::error::MacAppError;
use super::launch::{self, GameDirs, GameState, LaunchToml};
use super::moved::{self, Located};
use super::{build_record, compat, doctor, portable};
use crate::gog::content::{self, Content, DlcRef, Lane};
use crate::gog::depot;
use crate::linuxapp::game::LinuxState;

/// One set-up game.
#[derive(Debug, Clone, Default, Serialize)]
pub struct App {
    pub gogid: String,
    pub title: Option<String>,
    /// `games/<gogid>/`, or its dir in a library (design 18 §6.1).
    pub root: PathBuf,
    /// A game in a library whose dir isn't there now (a drive not mounted).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unreachable: bool,
    pub prefix: PathBuf,
    /// The `.app` it was last set up from: `state.toml`'s, or the portable
    /// launcher's marker, or where it was moved to since.
    pub bundle: Option<PathBuf>,
    pub bundle_present: bool,
    /// With one in each Applications folder: the other.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle_other: Option<PathBuf>,
    /// Set up by a portable bundle's launcher, not by gogo.
    pub portable: bool,
    pub runtime: Option<String>,
    pub renderer: Option<String>,
    /// Logical size of `games/<gogid>/` (cloned game files count in full,
    /// though they share blocks with the depot cache).
    pub bytes: u64,
    /// `~/Library/Logs/gogo/<gogid>/`, when it exists.
    pub logs: Option<PathBuf>,
    /// The newest launch log's start, `YYYY-MM-DD HH:MM` (local time).
    pub last_launch: Option<String>,
    /// `compat/<gogid>.toml`, when it exists.
    pub override_file: Option<PathBuf>,
    /// A `gogo linux-app` game: `gogo-launch.toml` in its dir, no bundle.
    pub linux: bool,
    /// Linux: its menu entry ([`crate::linuxapp::game::desktop_path`]).
    pub desktop: Option<PathBuf>,
    pub desktop_present: bool,
    /// Linux: `launch.sh` is there, so the menu entry was made too (#177
    /// writes both). A game built before has no menu entry to lose.
    pub launcher: bool,
    /// The DLC the game has (design 19 §6): `content.toml`'s, else the
    /// `goggame-*.info` files'. Empty with none.
    pub dlcs: Vec<DlcRef>,
    /// What the game's content is, `None` when `content.toml` can't be read. A Mac
    /// game's is from [`build_record`], if it has one.
    pub content: Option<Content>,
    /// `content` was derived from the cache record and the infos: no file.
    pub content_derived: bool,
    /// Why `content.toml` couldn't be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_error: Option<String>,
    /// Installed vs newest build, from the caches only (design 21 §4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<crate::gog::build_hint::BuildHint>,
    /// Linux: the game's snapshots (design 20 §8), from the stored metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<crate::linuxapp::snapshots::Summary>,
    /// Linux: Comet beside the game and whether it ships the Galaxy SDK
    /// (design 23 §3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub galaxy: Option<crate::linuxapp::galaxy_switch::GalaxyView>,
    /// Seconds played, as GOG last said when a frontend asked (`docs/24-gog-playtime.md`
    /// §8.1); `None` when unknown, never played, or not read. Filled by
    /// [`add_playtime`] from what is kept, never by asking GOG.
    pub playtime_secs: Option<u64>,
}

/// Fill each game's [`App::playtime_secs`] from the playtime `store` keeps. Every
/// sign-in and sign-out deletes the file, so what it holds is the signed-in account's,
/// and no file means no one is signed in: no token store is read for it.
pub fn add_playtime(apps: &mut [App], store: &crate::state::playtime::PlaytimeStore) {
    let Some((_, known)) = store.load_any() else {
        return;
    };
    for app in apps {
        app.playtime_secs = app
            .gogid
            .parse::<u64>()
            .ok()
            .and_then(|id| known.get(&id))
            .and_then(|k| k.seconds());
    }
}

/// What `apps` shows of a game's content ([`crate::gog::content`]).
struct ContentView {
    dlcs: Vec<DlcRef>,
    content: Option<Content>,
    derived: bool,
    error: Option<String>,
    build: Option<crate::gog::build_hint::BuildHint>,
}

fn content_view(
    gogid: &str,
    dirs: &GameDirs,
    tree_name: Option<&str>,
    record: Option<Content>,
) -> ContentView {
    if let Some(content) = record {
        return ContentView {
            dlcs: content.refs(),
            build: crate::gog::build_hint::for_game(&content, gogid),
            content: Some(content),
            derived: false,
            error: None,
        };
    }
    let depot = dirs.game.is_dir();
    let install = if depot {
        dirs.game.clone()
    } else {
        tree_name.map_or_else(
            || dirs.game.clone(),
            |n| dirs.prefix.join("drive_c/GOG").join(n),
        )
    };
    let lane = if depot { Lane::Depot } else { Lane::Installer };
    let record_root = depot
        .then(|| {
            let id = gogid.parse().ok()?;
            depot::cache_roots(depot::default_cache_dir().as_deref(), id, None).map(|r| r.0)
        })
        .flatten();
    match content::resolve(&dirs.root, &install, lane, record_root.as_deref()) {
        Ok(r) => ContentView {
            dlcs: r.content.refs(),
            build: crate::gog::build_hint::for_game(&r.content, gogid),
            content: Some(r.content),
            derived: r.derived,
            error: None,
        },
        Err(e) => ContentView {
            dlcs: Vec::new(),
            content: None,
            derived: false,
            build: None,
            error: Some(e.to_string()),
        },
    }
}

impl App {
    /// The game's `.app` is recorded but not found ([`super::moved`]), or, on
    /// Linux, its launcher was made and its `.desktop` file is gone. An app that
    /// isn't found may still be in use somewhere else: opening it there doesn't
    /// tell gogo, as the launcher reports its path only when it runs setup.
    pub fn orphaned(&self) -> bool {
        (self.bundle.is_some() && !self.bundle_present)
            || (self.linux && self.launcher && !self.desktop_present)
    }
}

/// The ids of every game here: those under `games/` plus those recorded in a
/// library (design 18 §6.1), there right now or not. Sorted, no duplicates.
pub fn game_ids() -> Result<Vec<String>, MacAppError> {
    let entries = match std::fs::read_dir(launch::games_dir()) {
        Ok(e) => Some(e),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut ids = std::collections::BTreeSet::new();
    for e in entries.into_iter().flatten().flatten() {
        // Skips `.build-*` staging dirs and anything else not a game.
        let Some(gogid) = e.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if compat::validate_gogid(&gogid).is_ok() && e.path().is_dir() {
            ids.insert(gogid);
        }
    }
    ids.extend(launch::recorded_games().into_iter().map(|(id, _)| id));
    Ok(ids.into_iter().collect())
}

/// Every game under `games/`, by gogid. `logs` is the launch-log root
/// (`~/Library/Logs/gogo`).
pub fn list(logs: &Path) -> Result<Vec<App>, MacAppError> {
    game_ids()?
        .iter()
        .map(|gogid| read(gogid, logs, false))
        .collect()
}

/// The game `target` (a gogid or its `.app`) names, if it is set up here.
pub fn get(target: &str, logs: &Path) -> Result<Option<App>, MacAppError> {
    let gogid = super::setup::target_gogid(target)?;
    let dirs = GameDirs::for_game(&gogid)?;
    if !dirs.root.is_dir() && launch::recorded_location(&gogid).is_none() {
        return Ok(None);
    }
    // One game: a build from before the SDK scan gets it looked at now.
    read(&gogid, logs, true).map(Some)
}

/// `scan`: look in a Linux game's files for what `state.toml` doesn't record
/// (the Galaxy SDK of an old build); a listing leaves it.
fn read(gogid: &str, logs: &Path, scan: bool) -> Result<App, MacAppError> {
    let dirs = GameDirs::for_game(gogid)?;
    if crate::linuxapp::game::launch_toml_path(&dirs).is_file() {
        return Ok(read_linux(gogid, dirs, logs, scan));
    }
    // A state.toml gogo can't read still leaves a game to list or remove.
    let state = GameState::load(&dirs.state_toml).ok().flatten();
    let marker = state.is_none().then(|| portable::marker(gogid)).flatten();
    let bundle = state
        .as_ref()
        .map(|s| s.bundle.clone())
        .or_else(|| marker.as_ref().map(|m| m.bundle.clone()));
    // One of two copies is enough to say that the game is still in use.
    let found = bundle.as_deref().map(|b| moved::locate(b, gogid));
    let (bundle, bundle_present, bundle_other) = match found {
        Some(Located::At(app)) => (Some(app), true, None),
        Some(Located::Twice(one, other)) => (Some(one), true, Some(other)),
        _ => (bundle, false, None),
    };
    let title = state
        .as_ref()
        .and_then(|s| s.title.clone())
        .or_else(|| conf_title(&dirs.launch_conf))
        .or_else(|| bundle.as_deref().and_then(bundle_title));
    let logs = Some(logs.join(gogid)).filter(|p| p.is_dir());
    let override_file = Some(compat::user_path(gogid)).filter(|p| p.is_file());
    // A portable app has its own files.
    let record = (state.as_ref()).and_then(|_| {
        build_record::of_game(gogid, &dirs, bundle.as_deref().filter(|_| bundle_present))
    });
    let view = content_view(gogid, &dirs, None, record);
    Ok(App {
        dlcs: view.dlcs,
        content: view.content,
        content_derived: view.derived,
        content_error: view.error,
        build: view.build,
        unreachable: !dirs.root.is_dir(),
        gogid: gogid.to_string(),
        title,
        bytes: super::store::dir_size(&dirs.root).unwrap_or(0),
        prefix: dirs.prefix.clone(),
        root: dirs.root,
        bundle,
        bundle_present,
        bundle_other,
        portable: marker.is_some(),
        runtime: state.as_ref().map(|s| s.runtime.clone()),
        renderer: state.as_ref().map(|s| s.renderer.clone()),
        last_launch: logs.as_deref().and_then(last_launch),
        logs,
        override_file,
        linux: false,
        desktop: None,
        desktop_present: false,
        launcher: false,
        snapshots: None,
        galaxy: None,
        playtime_secs: None,
    })
}

/// A `gogo linux-app` game: `state.toml` is [`LinuxState`]'s, the title
/// falls back to the baked TOML's.
fn read_linux(gogid: &str, dirs: GameDirs, logs: &Path, scan: bool) -> App {
    use crate::linuxapp::game;
    let state = LinuxState::load(&dirs.state_toml).ok().flatten();
    let title = state
        .as_ref()
        .and_then(|s| s.title.clone())
        .or_else(|| conf_title(&dirs.launch_conf))
        .or_else(|| game::read_launch_toml(&dirs).ok().map(|(t, _)| t.title));
    let desktop = game::desktop_path(gogid);
    let logs = Some(logs.join(gogid)).filter(|p| p.is_dir());
    let tree = game::read_launch_toml(&dirs)
        .ok()
        .and_then(|(t, _)| t.tree_name());
    let view = content_view(gogid, &dirs, tree.as_deref(), None);
    let snapshots = Some(crate::linuxapp::snapshots::summary(
        gogid,
        &dirs.root,
        &crate::linuxapp::snapshots::Backends::real(),
    ));
    let galaxy = crate::linuxapp::galaxy_switch::view(gogid, &dirs, tree.as_deref(), scan);
    App {
        snapshots,
        galaxy,
        dlcs: view.dlcs,
        content: view.content,
        content_derived: view.derived,
        content_error: view.error,
        build: view.build,
        unreachable: false,
        gogid: gogid.to_string(),
        title,
        bytes: super::store::dir_size(&dirs.root).unwrap_or(0),
        prefix: dirs.prefix.clone(),
        launcher: dirs.root.join(game::LAUNCH_SH).is_file(),
        root: dirs.root,
        bundle: None,
        bundle_present: false,
        bundle_other: None,
        portable: false,
        runtime: state.as_ref().map(|s| s.runtime.clone()),
        renderer: state.as_ref().map(|s| s.renderer.clone()),
        last_launch: logs.as_deref().and_then(last_launch),
        logs,
        override_file: Some(compat::user_path(gogid)).filter(|p| p.is_file()),
        linux: true,
        desktop_present: desktop.is_file(),
        desktop: Some(desktop),
        playtime_secs: None,
    }
}

/// `TITLE='…'` from a `launch.conf` (states written before `title` was
/// recorded).
fn conf_title(conf: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(conf).ok()?;
    let v = raw.lines().find_map(|l| l.strip_prefix("TITLE="))?;
    let v = v.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(v.replace("'\\''", "'"))
}

fn bundle_title(bundle: &Path) -> Option<String> {
    let toml = bundle.join("Contents/Resources/gogo-launch.toml");
    // Not a pipe: a listing must end.
    let raw = std::fs::read_to_string(toml.is_file().then_some(&toml)?).ok()?;
    LaunchToml::parse(&raw, &toml).ok().map(|t| t.title)
}

/// The newest `YYYYMMDD-HHMMSS-<pid>.log` in `dir`, as `YYYY-MM-DD HH:MM`.
fn last_launch(dir: &Path) -> Option<String> {
    let newest = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        // Not `latest.log` and the like, which sort after the dated ones.
        .filter(|n| n.ends_with(".log") && n.starts_with(|c: char| c.is_ascii_digit()))
        .max()?;
    let b = newest.as_bytes();
    let digits = |r: std::ops::Range<usize>| {
        b.get(r.clone())
            .filter(|s| s.iter().all(u8::is_ascii_digit))
            .map(|_| &newest[r])
    };
    Some(format!(
        "{}-{}-{} {}:{}",
        digits(0..4)?,
        digits(4..6)?,
        digits(6..8)?,
        digits(9..11)?,
        digits(11..13)?
    ))
}

/// What [`remove`] deleted.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Removed {
    pub paths: Vec<PathBuf>,
    pub bytes: u64,
    /// Files gogo stopped referring to and didn't delete: the target of a
    /// symlinked game dir, or the dir of a game that wasn't reachable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_behind: Option<PathBuf>,
    /// How many snapshots were deleted with the game (design 20 §9.3).
    pub snapshots: usize,
    /// An unreachable game's snapshots, left on its drive with its files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshots_left: Option<PathBuf>,
}

/// [`refuse_running`], and refuse while a launcher is on its way to start the game: the
/// first look after the game's lock was taken. A launcher that comes later sees the lock and
/// goes away, so it is given a moment, and later looks need not care about it.
pub(crate) fn refuse_started(gogid: &str, root: &Path, prefix: &Path) -> Result<(), MacAppError> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    // Before the look for a running one, as which it registers before it leaves here.
    while let Some(pid) = doctor::starting_launcher(root) {
        if std::time::Instant::now() > until {
            return Err(MacAppError::Apps(format!(
                "{gogid} is being started (launcher {pid}): quit it first, or try again"
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    refuse_running(gogid, root, prefix)
}

/// Refuse to change a Mac game while it, or any Wine process in its prefix, runs.
pub(super) fn refuse_running(gogid: &str, root: &Path, prefix: &Path) -> Result<(), MacAppError> {
    // The Mac's launcher records its start from `ps -o lstart`.
    if let Some(pid) = doctor::live_launcher(root) {
        return Err(MacAppError::Apps(format!(
            "{gogid} is running (launcher {pid}): quit it first"
        )));
    }
    let procs = doctor::prefix_procs(prefix);
    if !procs.is_empty() {
        return Err(MacAppError::Apps(format!(
            "{} Wine process(es) still running in {gogid}'s prefix: stop them with \
             `gogo mac-app doctor {gogid} --stop-leftovers`",
            procs.len(),
        )));
    }
    Ok(())
}

/// Delete `app`'s state dir (prefix and saves included), launch logs and,
/// on Linux, its `.desktop` file, and its override file unless
/// `keep_override`. Refuses while the game or any Wine process in its
/// prefix is running. The `.app` is left alone. A symlinked game dir goes as
/// the link only, never what it points at; a game whose dir isn't there is
/// forgotten, and its files stay wherever they are.
pub fn remove(app: &App, keep_override: bool) -> Result<Removed, MacAppError> {
    remove_with(
        app,
        keep_override,
        &crate::linuxapp::snapshots::Backends::real(),
    )
}

/// [`remove`] with the snapshot backend given (tests). A Linux game's
/// snapshots go before its dir, their metadata last (design 20 §9.3).
pub fn remove_with(
    app: &App,
    keep_override: bool,
    backends: &crate::linuxapp::snapshots::Backends,
) -> Result<Removed, MacAppError> {
    if app.unreachable {
        return remove_unreachable(app, keep_override);
    }
    // A removal beside a running rebuild would delete the folder under it. On Linux the
    // lock is taken whatever the lane: a stopped build may have left no launch file.
    let hold = app.linux || cfg!(target_os = "linux");
    let mut _lock = None;
    if hold {
        drop(crate::macapp::relocate::lock_game(&app.gogid)?);
    }
    if app.linux {
        // A snapshot rollback or conversion that stopped is settled first
        // (design 20 §5.3.1, §2.1): its staged or old tree beside the game
        // goes with it.
        // A stopped rebuild goes with the game: its record is forgotten last.
        crate::linuxapp::rollback::settle_rest(&app.gogid, backends)?;
        crate::linuxapp::game::refuse_running(&app.gogid, &app.root, &app.prefix)?;
    } else {
        refuse_started(&app.gogid, &app.root, &app.prefix)?;
    }
    let mut out = Removed {
        bytes: app.bytes,
        ..Removed::default()
    };
    let is_link = app.root.symlink_metadata()?.file_type().is_symlink();
    if app.linux && !is_link {
        let gone = crate::linuxapp::snapshots::delete_all(&app.gogid, &app.root, backends)?;
        out.snapshots = gone.len();
    }
    if hold {
        // `delete_all` takes the lock itself; held from here to the end.
        _lock = Some(crate::macapp::relocate::lock_game(&app.gogid)?);
        crate::linuxapp::game::refuse_running(&app.gogid, &app.root, &app.prefix)?;
    }
    if is_link {
        out.left_behind = std::fs::read_link(&app.root).ok();
        out.bytes = 0;
        std::fs::remove_file(&app.root)?;
    } else {
        crate::gog::materialize::remove_tree(&app.root)?;
    }
    out.paths.push(app.root.clone());
    launch::forget_location(&app.gogid)?;
    if let Some(entry) = app.desktop.as_ref().filter(|p| p.is_file()) {
        std::fs::remove_file(entry)?;
        out.paths.push(entry.clone());
    }
    remove_extras(app, keep_override, &mut out)?;
    if let Some(dir) = crate::linuxapp::snapshots::forget(&app.gogid)? {
        out.paths.push(dir);
    }
    Ok(out)
}

fn remove_extras(app: &App, keep_override: bool, out: &mut Removed) -> Result<(), MacAppError> {
    if let Some(logs) = &app.logs {
        crate::gog::materialize::remove_tree(logs)?;
        out.paths.push(logs.clone());
    }
    if let Some(file) = app.override_file.as_ref().filter(|_| !keep_override) {
        std::fs::remove_file(file)?;
        out.paths.push(file.clone());
    }
    super::rebuild::forget(&app.gogid)?;
    crate::linuxapp::rebuild::forget(&app.gogid)?;
    Ok(())
}

/// [`remove`] for a game whose dir isn't there: nothing can be running from
/// it and nothing says it's a Linux game, so its menu entry goes by name.
fn remove_unreachable(app: &App, keep_override: bool) -> Result<Removed, MacAppError> {
    let mut out = Removed {
        left_behind: Some(app.root.clone()),
        ..Removed::default()
    };
    launch::forget_location(&app.gogid)?;
    let had_snapshots = crate::snapshot::all_metadata(&crate::state::data_root())
        .iter()
        .any(|(id, ..)| *id == app.gogid);
    if had_snapshots {
        out.snapshots_left = crate::snapshot::backend::snapshots_dir(&app.root);
    }
    if let Some(dir) = crate::linuxapp::snapshots::forget(&app.gogid)? {
        out.paths.push(dir);
    }
    #[cfg(target_os = "linux")]
    {
        let entry = crate::linuxapp::game::desktop_path(&app.gogid);
        if entry.is_file() {
            std::fs::remove_file(&entry)?;
            out.paths.push(entry);
        }
    }
    remove_extras(app, keep_override, &mut out)?;
    Ok(out)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn env_home(dir: &Path) -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir) };
        guard
    }

    fn game(gogid: &str, bundle: &Path, title: Option<&str>) -> PathBuf {
        let dir = launch::games_dir().join(gogid);
        std::fs::create_dir_all(dir.join("prefix/drive_c")).unwrap();
        let title = title
            .map(|t| format!("title = \"{t}\"\n"))
            .unwrap_or_default();
        std::fs::write(
            dir.join("state.toml"),
            format!(
                "schema = 1\ngogid = \"{gogid}\"\n{title}bundle = \"{}\"\n\
                 runtime = \"winecx/1\"\nrenderer = \"wined3d\"\nstamp = \"s\"\n\
                 gogo_version = \"0\"\n",
                bundle.display()
            ),
        )
        .unwrap();
        dir
    }

    #[test]
    fn lists_games_with_their_bundle_logs_and_override() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let logs = home.path().join("Logs");
        let present = home.path().join("Here.app");
        std::fs::create_dir_all(&present).unwrap();
        game("1207659013", &present, Some("Here"));
        let gone = game("1435582019", &home.path().join("Gone.app"), None);
        std::fs::write(gone.join("launch.conf"), "TITLE='It'\\''s gone'\n").unwrap();
        std::fs::create_dir_all(launch::games_dir().join(".build-x-1")).unwrap();
        std::fs::create_dir_all(logs.join("1435582019")).unwrap();
        for n in [
            "20261023-160501-1.log",
            "20261024-091500-2.log",
            "latest.log",
        ] {
            std::fs::write(logs.join("1435582019").join(n), "").unwrap();
        }
        compat::set_user_keys("1435582019", &[("renderer", Some("wined3d"))]).unwrap();

        let apps = list(&logs).unwrap();
        let ids: Vec<&str> = apps.iter().map(|a| a.gogid.as_str()).collect();
        assert_eq!(ids, ["1207659013", "1435582019"]);
        let (here, gone) = (&apps[0], &apps[1]);
        assert_eq!(here.title.as_deref(), Some("Here"));
        assert!(here.bundle_present && !here.orphaned());
        assert_eq!(here.last_launch, None);
        assert_eq!(gone.title.as_deref(), Some("It's gone"));
        assert!(gone.orphaned());
        assert_eq!(gone.last_launch.as_deref(), Some("2026-10-24 09:15"));
        assert!(gone.override_file.is_some());
        assert_eq!(gone.runtime.as_deref(), Some("winecx/1"));
        assert!(get("1669531175", &logs).unwrap().is_none());
    }

    #[test]
    fn remove_takes_state_logs_and_override_but_not_the_bundle() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let logs = home.path().join("Logs");
        let bundle = home.path().join("Game.app");
        std::fs::create_dir_all(&bundle).unwrap();
        let root = game("1207659013", &bundle, None);
        std::fs::create_dir_all(logs.join("1207659013")).unwrap();
        compat::set_user_keys("1207659013", &[("renderer", Some("wined3d"))]).unwrap();

        let app = get("1207659013", &logs).unwrap().unwrap();
        let out = remove(&app, true).unwrap();
        assert_eq!(out.paths, [root.clone(), logs.join("1207659013")]);
        assert!(!root.exists() && bundle.is_dir());
        assert!(compat::user_path("1207659013").is_file());

        game("1207659013", &bundle, None);
        let app = get("1207659013", &logs).unwrap().unwrap();
        remove(&app, false).unwrap();
        assert!(!compat::user_path("1207659013").exists());
    }
}

#[cfg(test)]
mod game_ids_tests {
    use super::*;

    #[test]
    fn ids_cover_the_games_dir_and_location_records_once() {
        let home = tempfile::tempdir().unwrap();
        let _g = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", home.path()) };
        // One game in the default dir, one in a library (a location record), one
        // in both, and a staging dir that is no game.
        std::fs::create_dir_all(launch::games_dir().join("1111")).unwrap();
        std::fs::create_dir_all(launch::games_dir().join("3333")).unwrap();
        std::fs::create_dir_all(launch::games_dir().join(".build-x-1")).unwrap();
        let lib = home.path().join("lib");
        for id in ["2222", "3333"] {
            std::fs::create_dir_all(lib.join(id)).unwrap();
            launch::record_location(id, &lib.join(id)).unwrap();
        }
        assert_eq!(game_ids().unwrap(), ["1111", "2222", "3333"]);
    }
}

#[cfg(test)]
mod playtime_tests {
    use super::*;
    use crate::state::playtime::{Known, PlaytimeStore};

    fn app(gogid: &str) -> App {
        App {
            gogid: gogid.into(),
            ..App::default()
        }
    }

    #[test]
    fn each_game_gets_the_playtime_kept_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlaytimeStore::at(dir.path().join("playtime.json"));
        let mut apps = [app("7"), app("8"), app("9")];
        add_playtime(&mut apps, &store);
        assert!(apps.iter().all(|a| a.playtime_secs.is_none()));

        store.keep(42, 7, Known::now(90)).unwrap();
        store.keep(42, 8, Known::now(0)).unwrap();
        add_playtime(&mut apps, &store);
        assert_eq!(apps[0].playtime_secs, Some(5400));
        // Never played and not read both show nothing.
        assert_eq!(apps[1].playtime_secs, None);
        assert_eq!(apps[2].playtime_secs, None);
        let json = serde_json::to_value(&apps[0]).unwrap();
        assert_eq!(json["playtime_secs"], 5400);
        assert!(serde_json::to_value(&apps[2]).unwrap()["playtime_secs"].is_null());
    }
}
