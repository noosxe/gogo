//! A rebuild that deletes nothing of the player's (#1220, design 16 §6.1): the new
//! app and game files are made beside the old ones and then switched with renames,
//! under a journal in the data root. The player's files among the old game files are brought
//! into the new game ([`crate::carry`]) or put aside. Once the build is done, the old files
//! that aren't needed any more are deleted (#1240); an installer build's old prefix stays. A
//! failure puts everything back; a run that was killed is settled by `gogo mac-app setup`
//! ([`settle`]) or by the next build.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::bundle::{self, Bundle};
use super::error::MacAppError;
use super::launch::{self, GameDirs};
use super::{
    MacAppPlan, apps, compat, ddraw, doctor, guarded, info, installer, moved, place, relocate,
    setup,
};
use crate::carry::{self, Carried, Late, Later, Look, Put, Record};
use crate::engine::events::ProgressEvent;
use crate::fmt::{human_size, visible};
use crate::gog::depot;
use crate::gog::lay::write_json_durably;
use crate::gog::materialize::remove_tree;

mod settle;
pub use settle::{GUARDED_SINCE, unsettled, way_on};
pub(super) use settle::{Settled, settle};

pub(crate) type Emit<'a> = &'a mut dyn FnMut(&ProgressEvent);

/// The journal of a rebuild of `gogid`, there while one runs. Beside the game's lock,
/// not in its folder: a game's folder can hold anything.
pub fn journal_path(gogid: &str) -> PathBuf {
    relocate::moves_dir().join(format!("{gogid}.rebuild.json"))
}

/// Forget a stopped rebuild of a game that was removed.
pub(super) fn forget(gogid: &str) -> io::Result<()> {
    remove_if_there(&seals_path(gogid))?;
    remove_if_there(&journal_path(gogid))
}

/// The checksums of the records gogo wrote into the game's folder, which can hold anything.
fn seals_path(gogid: &str) -> PathBuf {
    relocate::moves_dir().join(format!("{gogid}.records"))
}

/// Where a killed rebuild's app is, or was: the old one may have only its hidden name.
pub(super) fn stopped_at(gogid: &str) -> Option<PathBuf> {
    let app = read_journal(gogid).ok()??.app;
    let ours = |app: &Path| place::is_of(app, gogid);
    (ours(&app) || (!there(&app) && ours(&hidden(&app, "old")))).then_some(app)
}

const SCHEMA: u32 = 1;

/// It holds the override file twice, and the names of the player's files.
pub(crate) const MAX_JOURNAL: u64 = 64 * guarded::MAX_CONFIG;

/// How far a rebuild got. Written before the renames it announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Stage {
    /// The new game files are being copied; nothing of the old game has moved.
    Copying,
    /// The game files (or the prefix) and `folder` are being renamed.
    Switching,
    /// They are renamed.
    Switched,
    /// The apps are being renamed, then the override file and setup.
    App,
}

/// The override file as gogo changed it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Wrote {
    before: Option<String>,
    text: String,
}

/// Names, not paths: where they are follows from the game's own dirs, so no journal can
/// point a rename or a delete anywhere else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Journal {
    schema: u32,
    stage: Stage,
    /// An installer build switches the prefix, a depot build `game/`.
    prefix: bool,
    /// What the old one is called now; `None`: there was none.
    old: Option<String>,
    /// What a real dir at `C:\GOG\<name>` (an installer build's game), which the depot
    /// build's link replaces, is called now.
    folder: Option<String>,
    app: PathBuf,
    /// Written before the override file is.
    wrote: Option<Wrote>,
    /// The folder in `saves-aside/<gogid>/` for what isn't brought into the new game.
    #[serde(default)]
    aside: Option<String>,
    /// Files of the old game that wait for the support installer.
    #[serde(default)]
    later: Later,
    /// There was an app at `app`, or a game, before the build. Not in older journals.
    #[serde(default)]
    had: Option<bool>,
    /// Stage `app` moves an app that was at `app` to its hidden name. Journals from before
    /// this was written don't say.
    #[serde(default)]
    moves: Option<bool>,
    /// The stopped rebuild whose files this build went on from, with the old app beside
    /// them: how to bring the game from before both back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stopped: Option<Box<Journal>>,
}

impl Journal {
    /// Whether the build was the game's first: nothing to go back to.
    fn is_first(&self, dirs: &GameDirs) -> bool {
        let old = self.old(dirs).is_some_and(|old| there(&old));
        let had = old || self.folder.is_some() || there(&hidden(&self.app, "old"));
        !self.had.unwrap_or(had)
    }

    /// What is left to do once the next build took over the new files and the old app is in
    /// its place: only the old files can still go back.
    fn way_back(&self) -> Journal {
        Journal {
            stage: Stage::Switching,
            // An older journal doesn't say it: only a rebuild of a game has a way back.
            had: Some(true),
            moves: Some(false),
            wrote: None,
            later: Later::default(),
            ..self.clone()
        }
    }

    fn at(&self, dirs: &GameDirs) -> PathBuf {
        match self.prefix {
            true => dirs.prefix.clone(),
            false => dirs.game.clone(),
        }
    }

    fn made(&self, dirs: &GameDirs) -> PathBuf {
        dirs.root.join(match self.prefix {
            true => "prefix.new",
            false => "game.new",
        })
    }

    fn old(&self, dirs: &GameDirs) -> Option<PathBuf> {
        self.old.as_ref().map(|name| dirs.root.join(name))
    }

    fn aside(&self, gogid: &str) -> Option<PathBuf> {
        let base = crate::state::data_root().join("saves-aside").join(gogid);
        self.aside.as_ref().map(|name| base.join(name))
    }

    /// Only what gogo writes is believed: the paths are renamed and deleted.
    fn check(&self) -> Result<(), &'static str> {
        let of = if self.prefix { "prefix" } else { "game" };
        if self
            .old
            .as_ref()
            .is_some_and(|n| name_before(n) != Some(of))
        {
            return Err("an unexpected name for the old files");
        }
        if self.folder.as_ref().is_some_and(|n| {
            self.prefix || name_before(n).is_none_or(|n| matches!(n, "" | "." | ".."))
        }) {
            return Err("an unexpected name for the old folder");
        }
        let time = |c: char| c.is_ascii_alphanumeric() || c == '-';
        if (self.aside.as_ref()).is_some_and(|n| n.is_empty() || !n.chars().all(time)) {
            return Err("an unexpected name for the files put aside");
        }
        if !self.later.check() {
            return Err("an unexpected name for a file");
        }
        let app = &self.app;
        let down = |c| !matches!(c, std::path::Component::ParentDir);
        if !(app.is_absolute()
            && app.components().all(down)
            && app.extension().is_some_and(|e| e == "app"))
        {
            return Err("an unexpected path for the app");
        }
        match &self.stopped {
            Some(j) if j.stopped.is_some() || j.prefix || j.stage != Stage::Switching => {
                Err("an unexpected earlier rebuild")
            }
            Some(j) => j.check(),
            None => Ok(()),
        }
    }
}

/// The journal of `gogid`; one that isn't as gogo writes it is refused.
fn read_journal(gogid: &str) -> Result<Option<Journal>, MacAppError> {
    #[derive(Deserialize)]
    struct Version {
        schema: u32,
    }
    let path = journal_path(gogid);
    let read = || -> Result<Option<Journal>, String> {
        let Some(raw) =
            read_opt(&path, |p| guarded::read_up_to(p, MAX_JOURNAL)).map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        // Another version's may have other fields.
        let v: Version = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if v.schema != SCHEMA {
            return Err(format!("schema {}, from another version of gogo", v.schema));
        }
        let j: Journal = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        j.check()?;
        Ok(Some(j))
    };
    read().or_else(|e| {
        refuse(format!(
            "an earlier rebuild stopped, and its journal {} can't be read ({}): nothing was \
             changed. If a newer gogo wrote it, use that one{}",
            shown(&path),
            visible(&e),
            by_hand(gogid)
        ))
    })
}

/// How to go on without the journal: with it gone, a half-switched game would start.
fn by_hand(gogid: &str) -> String {
    let Ok(dirs) = GameDirs::for_game(gogid) else {
        return String::new();
    };
    let new = ["game.new", "prefix.new"].map(|n| dirs.root.join(n));
    let mut left = kept(&dirs.root);
    left.extend(new.into_iter().filter(|p| there(p)));
    let list: Vec<String> = left.iter().map(|p| format!("\n  {}", shown(p))).collect();
    let list = match list.is_empty() {
        true => String::new(),
        false => format!(". It has these from rebuilds:{}\n", list.concat()),
    };
    format!(
        ". If not, don't start the game yet. Look in {}{list}. When `game` or `prefix` is missing \
         there, give the newest `.old-` one that name back. Only then move the journal to another \
         folder, and rebuild the game",
        shown(&dirs.root)
    )
}

/// A test stops a rebuild here: `GOGO_TEST_REBUILD=fail:<step>` fails it,
/// `kill:<step>` leaves it as a killed process would, `full:<stage>` fails every write
/// of the journal from that stage (or `override`) on, as a full disk does,
/// `full-at:<step>` fails the step and every later write of it, and
/// `run:<step>` runs the shell script in `GOGO_TEST_RUN`. A release
/// build has no such variable.
pub(crate) fn step(_name: &str) -> Result<(), MacAppError> {
    #[cfg(any(test, feature = "test-util", feature = "test-support"))]
    if let Some((how, at)) = std::env::var("GOGO_TEST_REBUILD")
        .ok()
        .as_deref()
        .and_then(|v| v.split_once(':'))
        && at == _name
    {
        assert!(how != "kill", "killed at {at}");
        if how == "run" {
            let script = std::env::var("GOGO_TEST_RUN").unwrap_or_default();
            let done = std::process::Command::new("/bin/sh")
                .args(["-c", &script])
                .status()?;
            assert!(done.success(), "{script}");
            return Ok(());
        }
        if how == "full-at" {
            FULL.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        return refuse(format!("stopped at {at}"));
    }
    Ok(())
}

#[cfg(any(test, feature = "test-util", feature = "test-support"))]
static FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a test wants the write of the journal at `stage` to fail.
fn is_full(_j: &Journal) -> bool {
    #[cfg(any(test, feature = "test-util", feature = "test-support"))]
    {
        use std::sync::atomic::Ordering;
        let at = std::env::var("GOGO_TEST_REBUILD").unwrap_or_default();
        let (how, at) = at.split_once(':').unwrap_or_default();
        if !["full", "full-at"].contains(&how) {
            FULL.store(false, Ordering::Relaxed);
            return false;
        }
        // The first write of another build.
        if _j.stage == Stage::Copying {
            FULL.store(false, Ordering::Relaxed);
        }
        if how == "full"
            && ((at == "override" && _j.wrote.is_some())
                || serde_json::to_value(_j.stage).is_ok_and(|s| s == at))
        {
            FULL.store(true, Ordering::Relaxed);
        }
        FULL.load(Ordering::Relaxed)
    }
    #[cfg(not(any(test, feature = "test-util", feature = "test-support")))]
    false
}

/// `path` for a message: its names can hold anything.
pub(crate) fn shown(path: &Path) -> String {
    visible(&path.to_string_lossy())
}

pub(crate) fn there(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

/// The text of the file at `p` as `read` reads it, never waiting for a pipe.
pub(crate) fn read_opt(
    p: &Path,
    read: impl Fn(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<Option<String>> {
    let text = match read(p) {
        Ok(raw) => String::from_utf8(raw).map_err(io::Error::other),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => Err(e),
    };
    text.map(Some)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", shown(p))))
}

/// The override file may be a link: a player may keep theirs elsewhere.
pub(crate) fn read_override(gogid: &str) -> io::Result<Option<String>> {
    read_opt(&compat::user_path(gogid), |p| {
        guarded::read_linked(p, guarded::MAX_CONFIG)
    })
}

pub(crate) fn remove_if_there(p: &Path) -> io::Result<()> {
    match fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `path` with `.<what>-<time>` after its name, not taken yet.
pub(crate) fn aside(path: &Path, what: &str) -> PathBuf {
    let time = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%S");
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (stem, ext) = match name.strip_suffix(".app") {
        Some(stem) => (stem, ".app"),
        None => (&*name, ""),
    };
    let named = |n: u32| match n {
        1 => path.with_file_name(format!("{stem}.{what}-{time}{ext}")),
        n => path.with_file_name(format!("{stem}.{what}-{time}-{n}{ext}")),
    };
    (1..).map(named).find(|p| !there(p)).expect("a free name")
}

/// The last part of `path`, as the journal keeps it.
pub(crate) fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// What `name`, a name [`aside`] made for an old version, was before: `game` for
/// `game.old-20260102T030405-2`. `None` for any other name.
pub(crate) fn name_before(name: &str) -> Option<&str> {
    let (before, time) = name.rsplit_once(".old-")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (time, n) = match time.split_once('-') {
        Some((time, n)) => (time, Some(n)),
        None => (time, None),
    };
    let (day, hour) = time.split_once('T')?;
    (!name.contains('/')
        && day.len() == 8
        && hour.len() == 6
        && digits(day)
        && digits(hour)
        && n.is_none_or(digits))
    .then_some(before)
}

/// `C:\GOG` in `prefix`, never through a link.
pub(crate) fn gog_dir(prefix: &Path) -> Option<PathBuf> {
    let gog = prefix.join("drive_c/GOG");
    (setup::is_real_dir(&prefix.join("drive_c")) && setup::is_real_dir(&gog)).then_some(gog)
}

/// Every earlier version of the game's files and prefix that is still in its dir. One
/// can be a link, when the player keeps the prefix elsewhere.
pub fn kept(root: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = [Some(root.to_path_buf()), gog_dir(&root.join("prefix"))]
        .iter()
        .flatten()
        .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            [".old-", ".failed-", ".rest-"]
                .iter()
                .any(|what| name.contains(what))
                && e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink())
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// `app` by its folder's real path, the folder made if it isn't there: as typed it can be
/// relative, and the next build may run elsewhere.
fn settled(app: &Path) -> io::Result<PathBuf> {
    let name = app
        .file_name()
        .ok_or_else(|| io::Error::other(format!("{} is no app", shown(app))))?;
    let app = launch::absolute(app);
    let dir = app.parent().expect("absolute, with a name");
    fs::create_dir_all(dir)?;
    Ok(dir.canonicalize()?.join(name))
}

/// The hidden names an app has beside `app` while it is made, and while the new
/// one takes its place.
fn hidden(app: &Path, what: &str) -> PathBuf {
    let stem = app.file_stem().unwrap_or_default().to_string_lossy();
    app.with_file_name(format!(".{stem}.gogo-{what}.app"))
}

/// An app from before design 16 has its prefix, with the saves, inside it.
fn holds_prefix(app: &Path) -> bool {
    there(&app.join("Contents/Resources/prefix"))
}

/// Refuse to touch an app while a game runs from the prefix inside it.
fn refuse_inside(app: &Path) -> Result<(), MacAppError> {
    let prefix = app.join("Contents/Resources/prefix");
    match doctor::prefix_procs(&prefix).len() {
        0 => Ok(()),
        n => refuse(format!(
            "{n} Wine process(es) still running from {}: quit the game first",
            shown(&prefix)
        )),
    }
}

/// Delete the old app at `old`, or give it a name of its own when it holds saves.
fn drop_app(old: &Path, app: &Path, emit: Emit<'_>) -> Result<(), MacAppError> {
    if !there(old) {
        return Ok(());
    }
    if !holds_prefix(old) {
        return Ok(remove_tree(old)?);
    }
    let to = aside(app, "old");
    fs::rename(old, &to)?;
    warn(
        emit,
        format!(
            "the old app has its Wine prefix, with the saves, inside it: it is kept as {}, and \
             the new one starts without them",
            shown(&to)
        ),
    );
    Ok(())
}

/// Whether the app a stopped build made is in place: it has left its hidden name.
fn is_placed(app: &Path) -> bool {
    there(app) && !there(&hidden(app, "new"))
}

/// The new app is in place at `app`: delete the old one and the half-made one beside it.
fn drop_old(app: &Path, emit: Emit<'_>) -> Result<(), MacAppError> {
    let old = hidden(app, "old");
    refuse_inside(app)?;
    refuse_inside(&old)?;
    drop_app(&old, app, emit)?;
    Ok(drop_hidden_new(app)?)
}

/// Put the old app back at `app`, over the new one.
fn put_app_back(app: &Path, emit: Emit<'_>) -> Result<(), MacAppError> {
    let old = hidden(app, "old");
    refuse_inside(app)?;
    refuse_inside(&old)?;
    drop_app(app, app, emit)?;
    Ok(fs::rename(&old, app)?)
}

/// Delete the app gogo was making at its hidden name beside `app`.
fn drop_hidden_new(app: &Path) -> io::Result<()> {
    let new = hidden(app, "new");
    match there(&new) {
        true => remove_tree(&new),
        false => Ok(()),
    }
}

/// Whether the app a portable build moved to its hidden name is to go back: that build has
/// no journal. Any other build's old app is brought back by its journal alone.
fn is_portables_old(app: &Path, portable: bool) -> bool {
    portable && !there(app) && there(&hidden(app, "old"))
}

/// Settle what a build without a journal left beside `app`: it was killed before it had
/// one or after it was gone, or is portable.
fn settle_beside(app: &Path, portable: bool, emit: Emit<'_>) -> Result<(), MacAppError> {
    let old = hidden(app, "old");
    if is_portables_old(app, portable) {
        fs::rename(&old, app)?;
    } else if is_placed(app) && place::game_of(app).is_some_and(|id| place::is_of(&old, &id)) {
        drop_app(&old, app, emit)?;
    }
    Ok(drop_hidden_new(app)?)
}

/// Bring the old version back. What is there now may have been played, so it is set
/// aside too: where, if it was.
fn put_back(j: &Journal, dirs: &GameDirs) -> Result<Option<PathBuf>, MacAppError> {
    let Some(old) = j.old(dirs).filter(|old| there(old)) else {
        return Ok(None);
    };
    let at = j.at(dirs);
    let failed = there(&at).then(|| aside(&at, "failed"));
    if let Some(failed) = &failed {
        fs::rename(&at, failed)?;
    }
    step("back-aside")?;
    fs::rename(old, &at)?;
    Ok(failed)
}

/// What was made and never switched to: a copy of the game's files goes, an
/// installed prefix is kept, under the name returned.
fn drop_new(j: &Journal, dirs: &GameDirs) -> io::Result<Option<PathBuf>> {
    let new = j.made(dirs);
    if there(&new) && j.prefix {
        let to = aside(&j.at(dirs), "failed");
        fs::rename(&new, &to)?;
        return Ok(Some(to));
    }
    if there(&new) {
        remove_tree(&new)?;
    }
    Ok(None)
}

/// What was put aside before a switch that never came is still in the old game.
fn drop_aside(j: &Journal, gogid: &str) -> io::Result<()> {
    match j.aside(gogid).filter(|dir| there(dir)) {
        Some(dir) => remove_tree(&dir),
        None => Ok(()),
    }
}

/// Go on where a kill left the player's files, and say where the others are.
fn finish_carrying(
    j: &Journal,
    gogid: &str,
    dirs: &GameDirs,
    emit: Emit<'_>,
) -> Result<(), MacAppError> {
    let Some(aside) = j.aside(gogid) else {
        return Ok(());
    };
    // An old one that is gone was put back by an undo: the game is that one again.
    let undone = j.old(dirs).is_some_and(|old| !there(&old));
    if setup::is_real_dir(&dirs.game) && !undone {
        // Without one there is nothing at that name either.
        let old = j.old(dirs).unwrap_or_else(|| dirs.root.join("game.old"));
        carry::recover(&old, &dirs.game, &j.later, &aside, &seals_path(gogid))?;
    }
    if there(&aside) {
        warn(
            emit,
            format!(
                "the stopped rebuild put files aside in {}: if a save or a setting is missing in \
                 the game, look there",
                shown(&aside)
            ),
        );
    }
    Ok(())
}

/// Whether the file or link `rel` of `game` is never brought along: gogo or GOG writes
/// there, or it would change which program starts.
fn is_barred(game: &Path, rel: &str, link: bool) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let name = parts.last().map(|n| n.to_ascii_lowercase());
    let name = name.unwrap_or_default();
    let is_info = |name: &str| name.starts_with("goggame-");
    // As deep as `info` looks for them, which follows links.
    let infos = match parts.len() {
        1 => is_info(&name) || (link && holds_info(&game.join(rel), is_info)),
        2 => is_info(&name),
        _ => false,
    };
    // cnc-ddraw's, which `ddraw::apply` writes into.
    let shaders = parts.iter().position(|p| p.eq_ignore_ascii_case("shaders"));
    let shaders = shaders.is_some_and(|i| {
        link || (i + 1 < parts.len() && ddraw::is_gogo(&game.join(parts[..i].join("/"))))
    });
    infos || shaders || matches!(&*name, "ddraw.dll" | "ddraw.ini")
}

/// Whether the folder `link` leads to has such a file, or can't be looked into.
fn holds_info(link: &Path, is_info: impl Fn(&str) -> bool) -> bool {
    link.is_dir()
        && fs::read_dir(link).map_or(true, |mut dir| {
            dir.any(|e| {
                e.map_or(true, |e| {
                    is_info(&e.file_name().to_string_lossy().to_ascii_lowercase())
                })
            })
        })
}

fn files(n: usize) -> String {
    match n {
        1 => "1 file".into(),
        n => format!("{n} files"),
    }
}

/// When the build of the game's app was done, and whether it was from an installer: gogo
/// writes its config after the game files.
fn built(dirs: &GameDirs) -> Option<((i64, i64), bool)> {
    use std::os::unix::fs::MetadataExt as _;
    let state = launch::GameState::load(&dirs.state_toml).ok()??;
    let path = state.the_bundle().ok()?;
    let path = path.join("Contents/Resources/gogo-launch.toml");
    let m = path.symlink_metadata().ok()?;
    let raw = guarded::read(&path).ok()?;
    let toml = launch::LaunchToml::parse(&String::from_utf8_lossy(&raw), &path).ok()?;
    let installer = toml.lane == Some(compat::Lane::Installer);
    Some(((m.mtime(), m.mtime_nsec()), installer))
}

/// Put a renamed `C:\GOG\<name>` back in the place of the link to `game/`.
fn put_folder_back(j: &Journal, dirs: &GameDirs) -> Result<(), MacAppError> {
    let Some(name) = &j.folder else {
        return Ok(());
    };
    refuse_linked_gog(&dirs.prefix)?;
    let Some(gog) = gog_dir(&dirs.prefix) else {
        return Ok(());
    };
    let to = gog.join(name);
    let Some(at) = name_before(name).map(|n| gog.join(n)) else {
        return Ok(());
    };
    if !there(&to) {
        return Ok(());
    }
    match at.symlink_metadata() {
        Ok(m) if m.file_type().is_symlink() => fs::remove_file(&at)?,
        Ok(_) => fs::rename(&at, aside(&at, "failed"))?,
        Err(_) => {}
    }
    Ok(fs::rename(to, at)?)
}

fn restore(path: &Path, before: Option<&str>) -> Result<(), MacAppError> {
    match before {
        Some(text) => launch::write_atomic(path, text),
        None => Ok(remove_if_there(path)?),
    }
}

/// Take back what a build wrote to the override file, unless it was edited since.
fn restore_override(gogid: &str, wrote: &Option<Wrote>) -> Result<(), MacAppError> {
    match wrote {
        Some(w) if read_override(gogid)?.as_ref() == Some(&w.text) => {
            restore(&compat::user_path(gogid), w.before.as_deref())
        }
        _ => Ok(()),
    }
}

pub(crate) fn warn(emit: Emit<'_>, message: String) {
    emit(&ProgressEvent::Warn { message });
}

pub(crate) fn refuse_link(dir: &Path) -> Result<(), MacAppError> {
    if !dir.is_symlink() {
        return Ok(());
    }
    refuse(format!(
        "{} is a link: put the game's folder itself there, then rebuild",
        shown(dir)
    ))
}

/// A depot build renames and links in `C:\GOG`, which mustn't be some other folder.
pub(crate) fn refuse_linked_gog(prefix: &Path) -> Result<(), MacAppError> {
    refuse_link(&prefix.join("drive_c"))?;
    refuse_link(&prefix.join("drive_c/GOG"))
}

pub(crate) fn refuse<T>(why: String) -> Result<T, MacAppError> {
    Err(MacAppError::Apps(why))
}

/// What a stopped rebuild left in place, and the next one goes on from.
#[derive(Debug, Default)]
struct Stopped {
    files: bool,
    app: bool,
    /// [`Journal::stopped`] of this build.
    way_back: Option<Box<Journal>>,
}

/// Settle a rebuild of `gogid` that was killed, as `j` says, once [`settle::refuse_blocked`]
/// found nothing against it. A depot build that had switched goes on from the new files,
/// which may have been played since; an installer build whose new app wasn't in place yet
/// gets its old prefix back. `app`: the one this build makes, with its hidden dir its own
/// when it is `making` it already.
fn recover(
    mut j: Journal,
    gogid: &str,
    dirs: &GameDirs,
    app: &Path,
    making: bool,
    emit: Emit<'_>,
) -> Result<Stopped, MacAppError> {
    let path = journal_path(gogid);
    let placed = j.stage == Stage::App && is_placed(&j.app);
    let first = j.is_first(dirs);
    if j.stage == Stage::App && !placed {
        // Said first, for when there is no new app any more: with the old one back, a second
        // look would take that for it.
        j.stage = Stage::Switched;
        write_json_durably(&path, &j)?;
    }
    if !(making && j.app == app) {
        if !placed {
            if settle::old_app(&j, gogid).is_some() {
                put_app_back(&j.app, emit)?;
            }
        } else if place::is_of(&j.app, gogid) {
            drop_old(&j.app, emit)?;
        }
        step("recovering")?;
    }
    // An undo was killed between its renames: the old files are the game's again. Without
    // them, their saves wouldn't be brought into the new game.
    let at = j.at(dirs);
    let undoing = j.old(dirs).filter(|old| there(old) && !there(&at));
    let undone = undoing.is_some() && !there(&j.made(dirs));
    if let Some(old) = undoing.filter(|_| undone) {
        fs::rename(old, &at)?;
        put_folder_back(&j, dirs)?;
    }
    let files = match j.stage {
        _ if undone => false,
        Stage::Copying => false,
        // The new one is still under its own name: the switch isn't done, and what is
        // at its place is the old one (not moved yet) or a stranger.
        Stage::Switching if there(&j.made(dirs)) => {
            put_back(&j, dirs)?;
            put_folder_back(&j, dirs)?;
            false
        }
        _ if j.prefix && !placed => {
            put_back(&j, dirs)?;
            false
        }
        _ => true,
    };
    if (files || undone) && !j.prefix {
        finish_carrying(&j, gogid, dirs, emit)?;
    } else {
        drop_aside(&j, gogid)?;
    }
    drop_new(&j, dirs)?;
    // Build steps may have had the whole disk mapped.
    setup::drop_host_drives(&dirs.prefix)?;
    restore_override(gogid, &j.wrote)?;
    // The old app is back, and the files aren't its own: until a build is done the journal
    // stays, so that the game doesn't start and setup can bring the old files back.
    let way_back = match (placed, j.stopped.take()) {
        (true, _) => None,
        (false, Some(stopped)) => Some(stopped),
        (false, None) if files && !first => Some(Box::new(j.way_back())),
        (false, None) => None,
    };
    close(way_back.as_deref(), gogid)?;
    // Last: while it is there, no other app reads as it, nor a planted one as the old one.
    if !(making && j.app == app) {
        drop_hidden_new(&j.app)?;
    }
    warn(
        emit,
        "an earlier rebuild of this game was stopped: starting again".into(),
    );
    Ok(Stopped {
        files: files || way_back.is_some(),
        app: placed && j.app == app && place::is_of(app, gogid),
        way_back,
    })
}

/// A rebuild is done with: its journal goes, or is again the stopped one's.
fn close(way_back: Option<&Journal>, gogid: &str) -> Result<(), MacAppError> {
    let path = journal_path(gogid);
    match way_back {
        Some(j) if is_full(j) => Err(io::Error::from(io::ErrorKind::StorageFull).into()),
        Some(j) => Ok(write_json_durably(&path, j)?),
        None => Ok(remove_if_there(&path)?),
    }
}

/// One build's changes to the game's dir and to the app at its output path.
pub(super) struct Rebuild {
    app: PathBuf,
    /// The game, once it is known. A portable build has none: it leaves the game's dir alone.
    game: Option<(String, GameDirs)>,
    journal: Option<Journal>,
    /// `state.toml` and `launch.conf` as they were.
    saved: Vec<(PathBuf, Option<String>)>,
    /// An app was at the output path.
    had_app: bool,
    /// The game had files or an app of its own, wherever that is: `state.toml` says so.
    had_game: bool,
    stopped: Stopped,
    /// The new app's renames began.
    placed: bool,
    /// The new app's hidden dir is this build's.
    making: bool,
    /// What the new game files are, and what was brought into them.
    record: Record,
    carried: Option<Carried>,
    put: Put,
    /// The new game when all of that was done.
    settled: Look,
    /// The game was last built from an installer: the old files are from before that.
    before_installer: bool,
    lock: Option<fs::File>,
}

impl Rebuild {
    /// Everything that can refuse the build, then the new app's dir, hidden beside
    /// the old one. Returns the plan to build it with.
    pub fn start(plan: &MacAppPlan, emit: Emit<'_>) -> Result<(Rebuild, MacAppPlan), MacAppError> {
        let app = settled(&plan.bundle_path)?;
        if plan.portable {
            settle::refuse_journals_app(&app)?;
        }
        // One that came since the plan: another build may be writing it.
        if there(&app) && !(plan.replaces && plan.overwrite) {
            return Err(MacAppError::BundleExists { path: app });
        }
        place::refuse_not_of(plan, &app, plan.gogid.as_deref())?;
        let mut this = Rebuild {
            app: app.clone(),
            game: None,
            journal: None,
            saved: Vec::new(),
            had_app: false,
            had_game: false,
            stopped: Stopped::default(),
            placed: false,
            making: false,
            record: Record::default(),
            carried: None,
            put: Put::default(),
            settled: Look::default(),
            before_installer: false,
            lock: None,
        };
        // Everything that can refuse the build comes before anything is changed: what a
        // stopped one left is as it was then.
        refuse_inside(&app)?;
        refuse_inside(&hidden(&app, "old"))?;
        let mut settled = false;
        if plan.portable {
            if is_portables_old(&app, true) {
                refuse_back(plan, &app, None)?;
            }
        } else {
            // An installer names its game only once it ran: until then, the app it
            // would replace does, under a hidden name if a build was killed.
            let id = plan.gogid.clone().or_else(|| {
                [app.clone(), hidden(&app, "old"), hidden(&app, "new")]
                    .iter()
                    .find_map(|app| setup::target_gogid(&app.to_string_lossy()).ok())
            });
            if plan.game_tree.is_some() {
                refuse_linked_gog(&plan.state.prefix)?;
            }
            if let Some(tree) = &plan.game_tree {
                check_source(tree, &plan.state, plan.game_tree_bytes)?;
            }
            if let Some(id) = id {
                let dirs = GameDirs::for_build(&id, plan.library.as_ref())?;
                settled = this.open(&id, &dirs, Some(plan), emit)?;
            }
        }
        if !settled {
            settle_beside(&app, plan.portable, emit)?;
        }
        // One that came back just now: nobody was asked about it.
        this.had_app = there(&app);
        place::refuse_not_of(plan, &app, plan.gogid.as_deref())?;
        if this.had_app && !plan.overwrite {
            return Err(MacAppError::BundleExists { path: app });
        }
        let root = hidden(&app, "new");
        let contents = root.join("Contents");
        let staged = Bundle {
            macos: contents.join("MacOS"),
            resources: contents.join("Resources"),
            prefix: plan.bundle.prefix.clone(),
            contents,
            root,
        };
        let made = bundle::create_layout(&staged).and_then(|()| step("started"));
        if let Err(e) = made {
            this.say_unsettled(emit);
            return Err(e);
        }
        this.making = true;
        let mut plan = plan.clone();
        plan.bundle = staged;
        plan.bundle_path = this.app.clone();
        Ok((this, plan))
    }

    /// Take the game's lock, refuse a game that runs or whose app is in two places,
    /// and settle a rebuild that was killed: whether one had its app at this one's path.
    /// `plan`: of a build that hasn't begun its own app.
    fn open(
        &mut self,
        gogid: &str,
        dirs: &GameDirs,
        plan: Option<&MacAppPlan>,
        emit: Emit<'_>,
    ) -> Result<bool, MacAppError> {
        if self.game.as_ref().is_some_and(|(_, d)| d == dirs) {
            apps::refuse_running(gogid, &dirs.root, &dirs.prefix)?;
            return Ok(false);
        }
        // An installer's game can be another one than the app in its place said.
        self.stopped = Stopped::default();
        self.lock = None;
        self.lock = Some(relocate::lock_game(gogid)?);
        apps::refuse_started(gogid, &dirs.root, &dirs.prefix)?;
        let stopped = read_journal(gogid)?;
        self.saved = [&dirs.state_toml, &dirs.launch_conf]
            .into_iter()
            .map(|p| Ok((p.clone(), read_opt(p, guarded::read)?)))
            .collect::<io::Result<_>>()?;
        moved::refuse_two(gogid)?;
        refuse_link(&dirs.game)?;
        let mut here = false;
        if let Some(j) = stopped {
            here = j.app == self.app;
            settle::refuse_blocked(&j, gogid, dirs)?;
            let comes_back = here && !there(&j.app) && settle::old_app(&j, gogid).is_some();
            if let Some(plan) = plan.filter(|_| comes_back) {
                refuse_back(plan, &self.app, Some(gogid))?;
            }
            self.stopped = recover(j, gogid, dirs, &self.app, self.making, emit)?;
        }
        self.had_game = there(&dirs.game) || there(&dirs.state_toml);
        self.game = Some((gogid.to_string(), dirs.clone()));
        Ok(here)
    }

    fn write(&self) -> Result<(), MacAppError> {
        if let (Some(j), Some((gogid, _))) = (&self.journal, &self.game) {
            if is_full(j) {
                return Err(io::Error::from(io::ErrorKind::StorageFull).into());
            }
            let mut j = j.clone();
            if j.stopped.is_some() && j.stage == Stage::Copying {
                // At copying, the old app would start, on files that aren't its own. With
                // the new ones not in place, it reads as a switch that hasn't begun.
                j.stage = Stage::Switching;
            }
            write_json_durably(&journal_path(gogid), &j)?;
        }
        Ok(())
    }

    fn stage(&mut self, stage: Stage) -> Result<(), MacAppError> {
        if let Some(j) = &mut self.journal {
            j.stage = stage;
        }
        self.write()
    }

    fn begin(&mut self, prefix: bool) -> Result<PathBuf, MacAppError> {
        let (_, dirs) = self.game.as_ref().expect("opened first");
        let mut j = Journal {
            schema: SCHEMA,
            stage: Stage::Copying,
            prefix,
            old: None,
            folder: None,
            app: self.app.clone(),
            wrote: None,
            aside: None,
            later: Later::default(),
            had: Some(self.had_app || self.had_game),
            moves: Some(false),
            stopped: self.stopped.way_back.clone(),
        };
        let at = j.at(dirs);
        j.old = there(&at).then(|| name_of(&aside(&at, "old")));
        let new = j.made(dirs);
        self.journal = Some(j);
        self.write()?;
        Ok(new)
    }

    /// Where a depot build copies the new game files to.
    pub fn new_game(&mut self) -> Result<PathBuf, MacAppError> {
        let (_, dirs) = self.game.as_ref().expect("a depot build knows its game");
        fs::create_dir_all(&dirs.root)?;
        let new = dirs.root.join("game.new");
        // Only gogo makes one, and no game runs from it.
        if there(&new) {
            remove_tree(&new)?;
        }
        self.begin(false)?;
        step("copying")?;
        Ok(new)
    }

    /// Record what was copied to `new` from `sources`, and bring the player's files from
    /// the old game into it. The old game isn't touched.
    pub fn carry_over(&mut self, new: &Path, sources: &[PathBuf]) -> Result<(), MacAppError> {
        let (gogid, dirs) = self.game.as_ref().expect("a depot build knows its game");
        let seals = seals_path(gogid);
        // By their real places: gogo's depot cache can be reached through a link.
        let real = |p: &PathBuf| p.canonicalize();
        let sources = sources.iter().map(real).collect::<io::Result<Vec<_>>>()?;
        let cache = sources.first().and_then(|tree| depot::Downloaded::of(tree));
        let shipped = |file: &Path| cache.as_ref().is_some_and(|c| c.has(file));
        self.record = Record::of(new, &sources, &shipped)?;
        self.record.write(new, &seals)?;
        step("recorded")?;
        let aside = crate::linuxapp::rollback::aside_dir(gogid, None);
        let j = self.journal.as_mut().expect("begun by new_game");
        j.aside = Some(name_of(&aside));
        j.later.open = true;
        if !there(&dirs.game) {
            return Ok(());
        }
        refuse_link(&dirs.game)?;
        self.write()?;
        let barred = |rel: &str, link: bool| is_barred(&dirs.game, rel, link);
        let built = built(dirs);
        self.before_installer = built.is_some_and(|(_, installer)| installer);
        let old = carry::Old {
            dir: &dirs.game,
            seals: &seals,
            built: built.map(|(time, _)| time),
            placed: &barred,
        };
        let done = carry::carry_over(&old, new, &self.record, &aside)?;
        step("carried")?;
        let j = self.journal.as_mut().expect("begun by new_game");
        j.later = done.later.clone();
        // As it is written, where one character of a name can take six.
        let names = serde_json::to_string_pretty(&j.later).map_err(io::Error::other)?;
        if names.len() as u64 > MAX_JOURNAL / 2 {
            return refuse(format!(
                "{} has too many files of its own to bring over: move some of them out of it, \
                 then rebuild",
                shown(&dirs.game)
            ));
        }
        self.carried = Some(done);
        Ok(())
    }

    /// The support installer is done, or there was none (`ran`): the player's files are
    /// as they were again, and what it wrote is recorded as its own.
    pub fn after_support(&mut self, ran: bool) -> Result<(), MacAppError> {
        let (gogid, dirs) = self.game.as_ref().expect("a depot build knows its game");
        let j = self.journal.as_mut().expect("begun by new_game");
        step("support")?;
        // The installer's own processes were told to end: what stays is a game.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while j.later.names().next().is_some() {
            match apps::refuse_running(gogid, &dirs.root, &dirs.prefix) {
                Err(e) if std::time::Instant::now() > until => return Err(e),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(200)),
                Ok(()) => break,
            }
        }
        refuse_link(&dirs.game)?;
        if let (Some(old), Some(aside)) = (j.old(dirs), j.aside(gogid)) {
            let record = Some(&self.record);
            self.put = carry::put_back(&old, &dirs.game, &j.later, record, &aside, false)?;
        }
        step("put-back")?;
        self.record.add_support(&dirs.game, ran, &self.put)?;
        self.record.write(&dirs.game, &seals_path(gogid))?;
        self.settled = Look::at(&dirs.game)?;
        j.later = Later::default();
        self.write()
    }

    /// Put the copied game files in place, the old ones aside.
    pub fn switch_game(&mut self, tree: &str) -> Result<(), MacAppError> {
        let (gogid, dirs) = self.game.as_ref().expect("a depot build knows its game");
        apps::refuse_running(gogid, &dirs.root, &dirs.prefix)?;
        refuse_linked_gog(&dirs.prefix)?;
        let link = dirs.prefix.join("drive_c/GOG").join(tree);
        let real = link.symlink_metadata().is_ok_and(|m| m.is_dir());
        let j = self.journal.as_mut().expect("begun by new_game");
        j.folder = real.then(|| name_of(&aside(&link, "old")));
        self.switch()
    }

    /// Put an installer's prefix in place, the old one aside. Its game is known only now.
    pub fn switch_prefix(
        &mut self,
        gogid: &str,
        dirs: &GameDirs,
        new: &Path,
        emit: Emit<'_>,
    ) -> Result<(), MacAppError> {
        self.open(gogid, dirs, None, emit)?;
        fs::create_dir_all(&dirs.root)?;
        launch::record_location(gogid, &dirs.root)?;
        // Into the game's dir first, by a copy when its staging dir is on another disk:
        // the switch itself is renames only.
        let near = self.begin(true)?;
        launch::move_tree(new, &near)?;
        step("copying")?;
        self.switch()
    }

    fn switch(&mut self) -> Result<(), MacAppError> {
        self.stage(Stage::Switching)?;
        let (j, (_, dirs)) = self
            .journal
            .as_ref()
            .zip(self.game.as_ref())
            .expect("begun");
        if let Some(to) = &j.folder {
            let gog = dirs.prefix.join("drive_c/GOG");
            fs::rename(gog.join(name_before(to).expect("made here")), gog.join(to))?;
            step("folder")?;
        }
        if let Some(old) = j.old(dirs) {
            fs::rename(j.at(dirs), old)?;
        }
        step("old-aside")?;
        fs::rename(j.made(dirs), j.at(dirs))?;
        step("new-in-place")?;
        self.stage(Stage::Switched)?;
        step("switched")
    }

    /// Put the finished app in place, the old one aside.
    pub fn place_app(&mut self, emit: Emit<'_>) -> Result<(), MacAppError> {
        let old = hidden(&self.app, "old");
        if there(&old) {
            // Nobody knows whose it is: a stopped rebuild's would have been settled.
            let to = aside(&self.app, "old");
            fs::rename(&old, &to)?;
            warn(
                emit,
                format!(
                    "an app that isn't this rebuild's was at {}: it is kept as {}",
                    shown(&old),
                    shown(&to)
                ),
            );
        }
        if let Some(j) = &mut self.journal {
            j.moves = Some(there(&self.app));
        }
        self.stage(Stage::App)?;
        step("app")?;
        if there(&self.app) {
            refuse_inside(&self.app)?;
            fs::rename(&self.app, old)?;
        }
        self.placed = true;
        step("old-app-aside")?;
        fs::rename(hidden(&self.app, "new"), &self.app)?;
        step("app-in-place")
    }

    /// Write `text`, the build's flags, to the override file; the journal says so first.
    pub fn write_override(&mut self, text: Option<&str>) -> Result<(), MacAppError> {
        step("override")?;
        if let (Some(text), Some((gogid, _))) = (text, &self.game) {
            let path = compat::user_path(gogid);
            if let Some(j) = &mut self.journal {
                j.wrote = Some(Wrote {
                    before: read_override(gogid)?,
                    text: text.to_string(),
                });
            }
            self.write()?;
            step("override-announced")?;
            launch::write_atomic(&path, text)?;
        }
        step("override-written")
    }

    /// The build is done: the old app goes, and what needn't be kept of the old game's
    /// files. Everything else stays and is named.
    pub fn finish(self, emit: Emit<'_>) {
        // First: with the journal gone, no later build can name the files put aside.
        if let (Some(j), Some((gogid, _))) = (&self.journal, &self.game)
            && let Some((done, aside)) = self.carried.as_ref().zip(j.aside(gogid))
            && j.old.is_some()
        {
            self.say_carried(done, &aside, emit);
        }
        let done = (|| {
            step("closing")?;
            self.close()?;
            drop_old(&self.app, emit)
        })();
        let closed = done.is_ok();
        if let Err(e) = done {
            warn(
                emit,
                format!(
                    "the build is done, but not everything was cleaned up: {}",
                    visible(&e.to_string())
                ),
            );
        }
        // Without a journal: a kill from here on leaves the build as done as it is, and
        // nothing can put a half-deleted old game back. The lock still keeps the game from
        // starting.
        if let (Some(j), Some((gogid, dirs))) = (&self.journal, &self.game) {
            if let (Some(old), Some(done), Some(aside)) =
                (j.old(dirs), &self.carried, j.aside(gogid))
            {
                let late = Late {
                    old: &done.seen,
                    new: &self.settled,
                    record: &self.record,
                    put: &self.put,
                    aside: &aside,
                    placed: &|rel, link| is_barred(&old, rel, link),
                    runs: &|| {
                        let _ = step("replacing");
                        apps::refuse_running(gogid, &dirs.root, &dirs.prefix).is_err()
                    },
                };
                let cleaned = match closed {
                    true => clean(gogid, dirs, &old, Some(&late), emit),
                    false => Err(("the step before it failed".into(), false)),
                };
                if let Err((why, looked)) = cleaned {
                    let lost = match looked {
                        true => "",
                        false => {
                            ". What the game saved there after this rebuild began isn't in the \
                             new one"
                        }
                    };
                    let why = visible(&why);
                    warn(
                        emit,
                        format!("nothing was deleted from the old game's folder: {why}{lost}"),
                    );
                }
            }
            say_kept(dirs, j, emit);
        }
    }

    fn close(&self) -> Result<(), MacAppError> {
        if let (Some(_), Some((gogid, _))) = (&self.journal, &self.game) {
            remove_if_there(&journal_path(gogid))?;
        }
        Ok(())
    }

    /// The build failed: put the old app, game files (or prefix) and settings back.
    pub fn undo(mut self, plan: &MacAppPlan, emit: Emit<'_>) {
        if let Err(e) = self.try_undo(plan, emit) {
            warn(
                emit,
                format!(
                    "the rebuild failed, and not everything could be put back: {}",
                    visible(&e.to_string())
                ),
            );
            self.say_unsettled(emit);
        }
        // Without a journal nothing of the game was touched, and an installer refused for
        // another game's app has that game here: its files are not this one's.
        if let (Some(_), Some((_, dirs))) = (&self.journal, &self.game) {
            // Whatever came of it, the game isn't left with the whole disk mapped.
            let devices = dirs.prefix.join("dosdevices");
            let z = devices.join("z:");
            if setup::is_real_dir(&devices) && z.is_symlink() {
                let _ = fs::remove_file(z);
            }
            name_kept(&dirs.root, emit);
        }
    }

    fn try_undo(&mut self, plan: &MacAppPlan, emit: Emit<'_>) -> Result<(), MacAppError> {
        let stage = self.journal.as_ref().map(|j| j.stage);
        if let (Some((gogid, dirs)), Some(Stage::Switching | Stage::Switched | Stage::App)) =
            (&self.game, stage)
        {
            // What the build itself left running, unless a game was started meanwhile.
            if doctor::live_launcher(&dirs.root).is_none() {
                installer::stop_wineserver(&plan.runtime, &dirs.prefix)?;
            }
            if let Err(e) = apps::refuse_running(gogid, &dirs.root, &dirs.prefix) {
                let mut said = format!(
                    "the rebuild failed, and nothing was put back, because the game is in use: \
                     {e}. Then rebuild it"
                );
                for (what, which) in [("old", "old"), ("unfinished new", "new")] {
                    let app = hidden(&self.app, which);
                    if there(&app) {
                        said += &format!("\nThe {what} app is {}", shown(&app));
                    }
                }
                let aside = self.journal.as_ref().and_then(|j| j.aside(gogid));
                if let Some(aside) = aside.filter(|dir| there(dir)) {
                    said += &format!(
                        "\nFiles were put aside in {}: if a save or a setting is missing in the \
                         game, look there",
                        shown(&aside)
                    );
                }
                warn(emit, said);
                return Ok(());
            }
        }
        let first = !self.had_app && !self.had_game;
        // A first build that got as far as its app stays: setup can finish it.
        if first && self.placed && is_placed(&self.app) {
            return self.close();
        }
        if stage == Some(Stage::App) {
            // For a kill from here on. On a full disk it can't be said, and the renames
            // need no space: such a kill then leaves the old prefix aside, named.
            let _ = self.stage(Stage::Switched);
        }
        // The new app goes to its hidden name again until the journal is closed: whatever
        // can't be said on a full disk, the old one then never reads as it.
        if self.placed && is_placed(&self.app) {
            refuse_inside(&self.app)?;
            fs::rename(&self.app, hidden(&self.app, "new"))?;
        }
        // One of that name that this build didn't move there isn't the old app.
        if self.placed && there(&hidden(&self.app, "old")) {
            put_app_back(&self.app, emit)?;
        }
        let (Some(j), Some((gogid, dirs))) = (&self.journal, &self.game) else {
            drop_hidden_new(&self.app)?;
            self.say_unsettled(emit);
            return Ok(());
        };
        let at = j.at(dirs);
        if stage == Some(Stage::Copying) || there(&j.made(dirs)) {
            drop_aside(j, gogid)?;
        }
        let mut failed = None;
        if j.old.is_some() {
            failed = put_back(j, dirs)?.filter(|_| !j.prefix);
        } else if stage != Some(Stage::Copying) && !there(&j.made(dirs)) && there(&at) {
            // Nothing to put back. Game files no app has ever run can go.
            if first && !j.prefix {
                remove_tree(&at)?;
            } else {
                fs::rename(&at, aside(&at, "failed"))?;
            }
        }
        put_folder_back(j, dirs)?;
        drop_new(j, dirs)?;
        setup::drop_host_drives(&dirs.prefix)?;
        let mut files = restore_override(gogid, &j.wrote);
        for (path, before) in &self.saved {
            if there(path) || before.is_some() {
                let same = read_opt(path, guarded::read).is_ok_and(|now| now == *before);
                if !same {
                    files = files.and(restore(path, before.as_deref()));
                }
            }
        }
        files?;
        close(j.stopped.as_deref(), gogid)?;
        drop_hidden_new(&self.app)?;
        if let Some(back) = self.what_is_back() {
            let prefix = match j.prefix {
                true => "",
                false => ". The Wine prefix, with the saves in it, may have new settings",
            };
            warn(emit, format!("the rebuild failed: {back}{prefix}"));
            self.say_unsettled(emit);
            if let Some(aside) = j.aside(gogid).filter(|dir| there(dir)) {
                let aside = shown(&aside);
                warn(
                    emit,
                    format!(
                        "{aside} has what this rebuild put aside: the game has your files again"
                    ),
                );
            }
        }
        if let Some(failed) = failed {
            // What isn't deleted is named with the others.
            let _ = clean(gogid, dirs, &failed, None, emit);
        }
        Ok(())
    }

    /// After a failure: a stopped rebuild's files are in place, and its journal is there.
    fn say_unsettled(&self, emit: Emit<'_>) {
        if let (Some(_), Some((gogid, _))) = (&self.stopped.way_back, &self.game) {
            let on = settle::way_on(gogid);
            warn(
                emit,
                format!("the app isn't from the same build, so the game doesn't start yet: {on}"),
            );
        }
    }

    /// Which app and game files are in place again. After a stopped rebuild they can be
    /// that one's, and the ones from before it are among the folders named next.
    fn what_is_back(&self) -> Option<String> {
        let j = self.journal.as_ref()?;
        let had_files = self.had_game && (j.old.is_some() || j.folder.is_some());
        let whose = |stopped: bool| {
            if stopped {
                "the stopped rebuild's"
            } else {
                "the old"
            }
        };
        let (app, files) = (whose(self.stopped.app), whose(self.stopped.files));
        Some(match (self.had_app, had_files) {
            (true, true) if app == files => format!("{app} app and game files are back in place"),
            (true, true) => format!("{app} app and {files} game files are back in place"),
            (true, false) => format!("{app} app is back in place"),
            (false, true) => format!("{files} game files are back in place"),
            (false, false) => return None,
        })
    }

    /// What became of the player's files in the game's folder.
    fn say_carried(&self, done: &Carried, aside: &Path, emit: Emit<'_>) {
        let aside = shown(aside);
        let look = "If a save is missing in the game, look there";
        let mut say = |n: usize, text: String| {
            if n > 0 {
                warn(emit, text);
            }
        };
        let kept = self.put.kept();
        say(
            kept,
            format!(
                "kept {} the game or you added or changed in the game's folder",
                files(kept)
            ),
        );
        say(
            usize::from(self.before_installer),
            "the old game's folder was from the last build from the depot: what you saved in \
             the installer's build since isn't in it"
                .to_string(),
        );
        let (n, bytes) = done.changed;
        say(
            n,
            format!(
                "put {} aside in {aside} ({}): the new build's version of them is used, or gogo \
                 doesn't bring such files along",
                files(n),
                human_size(bytes)
            ),
        );
        let (n, bytes) = done.unsure;
        say(
            n,
            format!(
                "put {} aside in {aside} ({}): gogo can't tell whether they are yours. {look}",
                files(n),
                human_size(bytes)
            ),
        );
        let n = self.put.overwritten;
        say(
            n,
            format!(
                "brought back {} that had changed while GOG's support installer ran, and put \
                 the other versions aside in {aside}. {look}",
                files(n)
            ),
        );
        let n = self.put.old;
        say(
            n,
            format!(
                "put {} aside in {aside}: the game has something else in their place",
                files(n)
            ),
        );
        let first = done.odd.first().map(|rel| visible(rel));
        say(
            done.odd.len(),
            format!(
                "{} in the old game's folder can't be copied, such as {}",
                files(done.odd.len()),
                first.unwrap_or_default()
            ),
        );
    }
}

/// Delete what needn't be kept of `dir`, an earlier `game/` of the game: see
/// [`carry::surplus`]. The error says why nothing was, and whether late files were saved.
/// The caller holds the game's lock, and has removed its journal.
fn clean(
    gogid: &str,
    dirs: &GameDirs,
    dir: &Path,
    late: Option<&Late<'_>>,
    emit: Emit<'_>,
) -> Result<(), (String, bool)> {
    let runs = || apps::refuse_running(gogid, &dirs.root, &dirs.prefix);
    runs().map_err(|e| (e.to_string(), false))?;
    if !setup::is_real_dir(dir) || !setup::is_real_dir(&dirs.game) {
        return Err(("it or the game isn't where it was".into(), false));
    }
    // A power cut mustn't bring the journal back once something is deleted: it says that
    // `dir` is whole.
    fs::File::open(relocate::moves_dir())
        .and_then(|dir| dir.sync_all())
        .map_err(|e| (e.to_string(), false))?;
    let found = carry::surplus(dir, &seals_path(gogid), &dirs.game, late);
    let Some(found) = found.map_err(|e| (e.to_string(), false))? else {
        let why = "gogo has no record of what came with that build";
        return Err((why.into(), false));
    };
    if found.brought > 0 {
        warn(
            emit,
            format!(
                "brought along {} that had changed in the old game's folder since the rebuild \
                 began",
                files(found.brought)
            ),
        );
    }
    if let Some(late) = late.filter(|_| found.aside > 0) {
        warn(
            emit,
            format!(
                "put {} of the old game's folder aside in {}: gogo couldn't be sure that they \
                 belong in the new game. If a save is missing in the game, look there",
                files(found.aside),
                shown(late.aside)
            ),
        );
    }
    // From here on it isn't a whole game any more, and never again looks like one.
    let rest = aside(&dirs.game, "rest");
    let renamed = step("clean-found")
        .and_then(|()| runs())
        .and_then(|()| Ok(fs::rename(dir, &rest)?));
    if let (Some((name, why)), Some(_)) = (found.failed.first(), late) {
        let at = if renamed.is_ok() { &rest } else { dir };
        warn(
            emit,
            format!(
                "{} of the old game's folder couldn't be brought along or put aside, such as {} \
                 ({}): look for the newest version in {}",
                files(found.failed.len()),
                visible(name),
                visible(why),
                shown(at)
            ),
        );
    }
    renamed.map_err(|e| (e.to_string(), found.failed.is_empty()))?;
    let mut n = 0;
    let deleted = carry::empty(&rest, &found, |_| {
        let _ = step(&format!("clean-{n}"));
        n += 1;
    });
    let what = match late {
        Some(_) => "the old game's folder",
        None => "the failed rebuild's game files",
    };
    warn(
        emit,
        match there(&rest) {
            false if late.is_some() => format!(
                "deleted {what}: everything in it came with that build, or is in the new game \
                 or put aside"
            ),
            false => format!("deleted {what}"),
            true => format!(
                "deleted {} of {what}. What gogo isn't sure about stays in {}",
                files(deleted),
                shown(&rest)
            ),
        },
    );
    Ok(())
}

/// Refuse to go on when the old app, which comes back to `app`, may not be replaced there.
fn refuse_back(plan: &MacAppPlan, app: &Path, gogid: Option<&str>) -> Result<(), MacAppError> {
    place::refuse_not_of(plan, &hidden(app, "old"), gogid.or(plan.gogid.as_deref()))?;
    match plan.overwrite {
        true => Ok(()),
        false => Err(MacAppError::BundleExists {
            path: app.to_path_buf(),
        }),
    }
}

/// Refuse a source that is the game's own folder, and a copy that doesn't fit.
fn check_source(tree: &Path, dirs: &GameDirs, bytes: u64) -> Result<(), MacAppError> {
    let (from, root) = (launch::real_path(tree), launch::real_path(&dirs.root));
    if from.starts_with(&root) {
        return refuse(format!(
            "{} is this game's own folder: rebuild with `gogo mac-app <game> --yes`, or give \
             another copy of its files",
            shown(tree)
        ));
    }
    let Some(near) = crate::gog::materialize::existing_ancestor(&root) else {
        return Ok(());
    };
    let mut free = fs4::available_space(near)?;
    let half = dirs.root.join("game.new");
    if bytes > free && setup::is_real_dir(&half) {
        // A stopped rebuild's half-made copy goes before this one's is made. The player's
        // files in it can be clones of those in `game/`, which free nothing: the copy may then
        // fail for space later, and be undone. Leaving out what `game/` has too would be worse:
        // a full copy of the same build has the same files, and a retry would be refused.
        free = free.saturating_add(super::dir_size(&half).unwrap_or(0));
    }
    if bytes > free && !can_clone(tree, near) {
        return refuse(format!(
            "not enough space in {}: the new game files need {}, and {} is free",
            shown(near),
            crate::fmt::human_size(bytes),
            crate::fmt::human_size(free)
        ));
    }
    Ok(())
}

/// Whether files of `tree` can be cloned into `dir`: tried on one.
fn can_clone(tree: &Path, dir: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let Some(from) = info::find_entry_point(tree)
            .ok()
            .and_then(|exe| fs::File::open(exe).ok())
        else {
            return false;
        };
        let probe = dir.join(format!(".gogo-clone-probe-{}", std::process::id()));
        let cloned = rustix::fs::fclonefileat(
            &from,
            rustix::fs::CWD,
            &probe,
            rustix::fs::CloneFlags::empty(),
        );
        let _ = fs::remove_file(&probe);
        cloned.is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (tree, dir, info::find_entry_point);
        false
    }
}

pub(crate) fn name_kept(root: &Path, emit: Emit<'_>) {
    let kept = kept(root);
    if kept.is_empty() {
        return;
    }
    let list: Vec<String> = kept
        .iter()
        .map(|p| {
            let size = match p.is_symlink() {
                true => "a link".into(),
                false => super::dir_size(p).map_or_else(|_| "?".into(), crate::fmt::human_size),
            };
            let part = match name_of(p).starts_with("game.rest-") {
                true => ", only what was left of one, not a whole game",
                false => "",
            };
            format!("\n  {} ({size}{part})", shown(p))
        })
        .collect();
    warn(
        emit,
        format!(
            "earlier versions of this game's files, which may hold saves:{}\nDelete the ones \
             you don't need",
            list.concat()
        ),
    );
}

/// After a rebuild: where saves may be that the new game doesn't read.
fn say_kept(dirs: &GameDirs, j: &Journal, emit: Emit<'_>) {
    name_kept(&dirs.root, emit);
    if j.prefix {
        if j.old.is_some() {
            warn(
                emit,
                "saves from the old install are in its old prefix: the new one starts without \
                 them"
                    .into(),
            );
        }
        if there(&dirs.game) {
            warn(
                emit,
                format!(
                    "the files of the build from the depot are still in {}: saves it kept there \
                     aren't in the new one",
                    shown(&dirs.game)
                ),
            );
        }
        return;
    }
    if let Some(folder) = &j.folder {
        warn(
            emit,
            format!(
                "{} is from an offline installer, and no saves were taken from it: if this game \
                 saves in its own folder, copy those saves by hand into {}",
                visible(folder),
                shown(&dirs.game)
            ),
        );
    }
    for e in gog_dir(&dirs.prefix)
        .into_iter()
        .flat_map(fs::read_dir)
        .flatten()
        .flatten()
    {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().is_ok_and(|t| t.is_dir())
            && !name.contains(".old-")
            && !name.contains(".failed-")
        {
            warn(
                emit,
                format!(
                    "{} is from an earlier install, and the new app doesn't use it: saves kept \
                     there aren't in the new one",
                    shown(&e.path())
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal() -> Journal {
        Journal {
            schema: SCHEMA,
            stage: Stage::Switched,
            prefix: false,
            old: Some("game.old-20260102T030405".into()),
            folder: Some("My Game.old-20260102T030405-2".into()),
            app: "/Applications/My Game.app".into(),
            wrote: None,
            aside: Some("20260102T030405Z-2".into()),
            later: Later::default(),
            had: None,
            moves: None,
            stopped: None,
        }
    }

    #[test]
    fn a_journal_names_only_what_gogo_makes() {
        let ok = journal();
        assert_eq!(ok.check(), Ok(()));
        let time = "20260102T030405";
        for old in [
            "",
            "saves",
            "game",
            &format!("prefix.old-{time}"),
            &format!("../game.old-{time}"),
            &format!("game.old-{time}/.."),
            &format!("game.old-{time}-x"),
            "game.old-2026",
            &format!("game.failed-{time}"),
        ] {
            let mut j = ok.clone();
            j.old = Some(old.to_string());
            assert!(j.check().is_err(), "{old}");
        }
        for folder in [
            "My Game",
            &format!("/etc/x.old-{time}"),
            &format!(".old-{time}"),
            &format!("...old-{time}"),
        ] {
            let mut j = ok.clone();
            j.folder = Some(folder.to_string());
            assert!(j.check().is_err(), "{folder}");
        }
        for app in ["My Game.app", "/x/../My Game.app", "/x/My Game", "/"] {
            let mut j = ok.clone();
            j.app = app.into();
            assert!(j.check().is_err(), "{app}");
        }
        for aside in ["", "..", "../x", "/etc", "a/b"] {
            let mut j = ok.clone();
            j.aside = Some(aside.to_string());
            assert!(j.check().is_err(), "{aside}");
        }
        for rel in ["", "/etc/x", "../x", "a/../../x"] {
            for list in ["kept", "links", "late", "stale", "either"] {
                let mut j = ok.clone();
                let later = serde_json::json!({ list: ["saves/one.sav", rel] });
                j.later = serde_json::from_value(later).unwrap();
                assert!(j.check().is_err(), "{list}: {rel}");
            }
        }
        // An earlier rebuild in it is one that can only go back, and has none of its own.
        let mut j = ok.clone();
        j.stopped = Some(Box::new(ok.way_back()));
        assert_eq!(j.check(), Ok(()));
        let mut twice = ok.clone();
        twice.stopped = Some(Box::new(Journal {
            stage: Stage::Switching,
            ..j
        }));
        assert!(twice.check().is_err());
        twice.stopped = Some(Box::new(ok.clone()));
        assert!(twice.check().is_err());
        let old = Some("../x".into());
        twice.stopped = Some(Box::new(Journal {
            old,
            ..ok.way_back()
        }));
        assert!(twice.check().is_err());
        // What `aside` makes is what a journal may hold.
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("My.old-Game");
        for _ in 0..3 {
            let to = aside(&at, "old");
            assert_eq!(name_before(&name_of(&to)), Some("My.old-Game"));
            fs::create_dir(to).unwrap();
        }
    }

    #[test]
    fn nothing_is_read_or_written_through_what_lies_in_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let made = std::process::Command::new("mkfifo")
            .arg(at("pipe"))
            .status();
        assert!(made.unwrap().success());
        assert!(read_opt(&at("pipe"), guarded::read).is_err());
        assert_eq!(read_opt(&at("none"), guarded::read).unwrap(), None);

        fs::write(at("mine"), "mine").unwrap();
        for tmp in ["state.toml.tmp", "j.json.tmp"] {
            std::os::unix::fs::symlink(at("mine"), at(tmp)).unwrap();
        }
        launch::write_atomic(&at("state.toml"), "new").unwrap();
        write_json_durably(&at("j.json"), &journal()).unwrap();
        assert_eq!(fs::read_to_string(at("mine")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(at("state.toml")).unwrap(), "new");
        assert!(!at("j.json").is_symlink());
    }

    #[test]
    fn a_linked_folder_is_named_and_not_looked_into() {
        let dir = tempfile::tempdir().unwrap();
        let (root, away) = (dir.path().join("root"), dir.path().join("away"));
        fs::create_dir_all(away.join("x.old-1")).unwrap();
        fs::create_dir_all(root.join("prefix/drive_c")).unwrap();
        fs::write(root.join("notes.old-1"), "a file").unwrap();
        let link = |at: &str| std::os::unix::fs::symlink(&away, root.join(at)).unwrap();
        link("prefix/drive_c/GOG");
        link("prefix.old-20260102T030405");
        assert_eq!(kept(&root), [root.join("prefix.old-20260102T030405")]);
        let mut said = String::new();
        name_kept(&root, &mut |ev| {
            if let ProgressEvent::Warn { message } = ev {
                said += message;
            }
        });
        assert!(said.contains("(a link)"), "{said}");
    }
}
