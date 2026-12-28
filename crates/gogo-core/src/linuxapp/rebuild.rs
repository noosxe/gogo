//! A Linux rebuild that removes nothing of the old game (#1226, design 18 §10.1): the new
//! game files (or an installer's prefix) are made beside the old ones and switched with
//! renames, under a journal in the data root. The old ones stay in the game's dir. A
//! rebuild that doesn't finish is undone, after its switch too: at once when it fails, by
//! the game's next change when it was killed. Undoing only renames.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{game, launcher};
use crate::fmt::{human_size, visible};
use crate::gog::lay::{create_tmp, write_json_durably};
use crate::gog::materialize::{self, remove_tree};
use crate::gog::{build_manifest, content};
use crate::macapp::doctor::{Finding, Level};
use crate::macapp::error::MacAppError;
use crate::macapp::launch::GameDirs;
// The Mac's, so that both rebuilds read, name and report the same way.
use crate::macapp::rebuild::{
    Emit, MAX_JOURNAL, aside, gog_dir, kept, name_before, name_kept, name_of, read_opt,
    read_override, refuse, refuse_link, refuse_linked_gog, remove_if_there, shown, step, there,
    warn,
};
use crate::macapp::{INSTALL_LOGS, compat, guarded, relocate};

const SCHEMA: u32 = 1;
/// An installer build's logs, until the build is done.
const NEW_LOGS: &str = "install.new";
/// In the new files until the build is done: what tells them from the old ones.
const NEW_MARK: &str = ".gogo-new";

/// The journal of a rebuild of `gogid`, there while one runs. Beside the game's lock,
/// not in its dir: a game can write anything there.
pub fn journal_path(gogid: &str) -> PathBuf {
    relocate::moves_dir().join(format!("{gogid}.linux-rebuild.json"))
}

/// How far a rebuild got. Written before the renames it announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Stage {
    /// The new files are being made; nothing of the old game has moved.
    Copying,
    Switching,
}

/// gogo's files about the game, which an undo puts back. The last, the override file,
/// is the player's to edit: it goes back only if nothing changed it since the build did.
fn record_paths(gogid: &str, dirs: &GameDirs) -> [PathBuf; 6] {
    [
        game::launch_toml_path(dirs),
        dirs.state_toml.clone(),
        dirs.launch_conf.clone(),
        content::path(&dirs.root),
        build_manifest::path(&dirs.root),
        compat::user_path(gogid),
    ]
}

/// Where the override file is in [`record_paths`].
const OVERRIDE: usize = 5;

/// Where the copy of one of gogo's files from before a rebuild waits: beside it.
fn copy_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".before-rebuild");
    name.into()
}

/// `done`, with the file it was about named: a game can leave a folder at gogo's names.
fn named<T>(path: &Path, done: io::Result<T>) -> io::Result<T> {
    done.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", shown(path))))
}

/// Copy gogo's files about the game, so that an undo only renames. Says which there were.
fn copy_records(gogid: &str, dirs: &GameDirs) -> Result<Vec<bool>, MacAppError> {
    let mut were = Vec::new();
    for (i, path) in record_paths(gogid, dirs).iter().enumerate() {
        // The override file may be a link: a player may keep theirs elsewhere.
        let read = |p: &Path| match i {
            OVERRIDE => guarded::read_linked(p, MAX_JOURNAL),
            _ => guarded::read_up_to(p, MAX_JOURNAL),
        };
        let text = read_opt(path, read)?;
        if let Some(text) = &text {
            let copy = copy_of(path);
            let mut f = named(&copy, create_tmp(&copy))?;
            // First: the build manifest is for the user's eyes only.
            f.set_permissions(fs::metadata(path)?.permissions())?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        were.push(text.is_some());
    }
    Ok(were)
}

fn forget_copies(gogid: &str, dirs: &GameDirs) -> io::Result<()> {
    (record_paths(gogid, dirs).iter().map(|p| copy_of(p)))
        .try_for_each(|copy| named(&copy, remove_if_there(&copy)))
}

/// Names, never paths: where they go follows from the game's own dirs, so no journal can
/// point a rename or a delete anywhere else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Journal {
    schema: u32,
    stage: Stage,
    /// An installer build switches the prefix, a depot build `game/`.
    prefix: bool,
    /// An earlier rebuild didn't finish and can't be undone: the game stays unfinished
    /// until a build is done.
    unfinished: bool,
    /// What the old one is called now; `None`: there was none.
    old: Option<String>,
    /// What a real dir at `C:\GOG\<name>` (an installer build's game), which the depot
    /// build's link replaces, is called now.
    folder: Option<String>,
    /// What the `game/` of an earlier depot build, which an installer build leaves out, is
    /// called now.
    game: Option<String>,
    /// Which of [`record_paths`] there were. Empty: there is nothing to undo, and the
    /// journal only says that the game is unfinished.
    records: Vec<bool>,
    /// What the build wrote to the override file.
    wrote: Option<String>,
}

impl Journal {
    fn new(prefix: bool, unfinished: bool) -> Journal {
        Journal {
            schema: SCHEMA,
            stage: Stage::Copying,
            prefix,
            unfinished,
            old: None,
            folder: None,
            game: None,
            records: Vec::new(),
            wrote: None,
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

    /// Whether the new files are where the old ones were.
    fn switched(&self, dirs: &GameDirs) -> bool {
        self.stage == Stage::Switching && !there(&self.made(dirs))
    }

    /// Whether there was a game before this rebuild.
    fn had(&self) -> bool {
        self.old.is_some()
            || self.folder.is_some()
            || self.game.is_some()
            || self.records.first() == Some(&true)
    }

    /// Whether all this rebuild moved can be had back: each thing is under its new name,
    /// or is where it was and isn't the new one.
    fn all_there(&self, dirs: &GameDirs) -> bool {
        if self.stage == Stage::Copying {
            return true;
        }
        // While the new files are still beside, none are where the old ones were.
        let unswitched = there(&self.made(dirs));
        let old_one = |p: &Path| there(p) && (unswitched || !there(&p.join(NEW_MARK)));
        let gog = dirs.prefix.join("drive_c/GOG");
        (self.old(dirs)).is_none_or(|old| there(&old) || old_one(&self.at(dirs)))
            && (self.game.as_ref()).is_none_or(|n| there(&dirs.root.join(n)) || old_one(&dirs.game))
            && (self.folder.as_ref()).is_none_or(|n| {
                // Where it was, the build leaves a link, never a folder.
                there(&gog.join(n))
                    || name_before(n)
                        .is_some_and(|b| gog.join(b).symlink_metadata().is_ok_and(|m| m.is_dir()))
            })
    }

    /// Only what gogo writes is believed: the paths are renamed and deleted.
    fn check(&self) -> Result<(), &'static str> {
        let of = if self.prefix { "prefix" } else { "game" };
        if (self.old.as_ref()).is_some_and(|n| name_before(n) != Some(of)) {
            return Err("an unexpected name for the old files");
        }
        if self.folder.as_ref().is_some_and(|n| {
            self.prefix || name_before(n).is_none_or(|n| matches!(n, "" | "." | ".."))
        }) {
            return Err("an unexpected name for the old folder");
        }
        if (self.game.as_ref()).is_some_and(|n| !self.prefix || name_before(n) != Some("game")) {
            return Err("an unexpected name for the old game files");
        }
        Ok(())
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
        let read = |p: &Path| guarded::read_up_to(p, MAX_JOURNAL);
        let Some(raw) = read_opt(&path, read).map_err(|e| e.to_string())? else {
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
             changed",
            shown(&path),
            visible(&e)
        ))
    })
}

/// Whether a rebuild of the game is running or stopped part way.
pub fn pending(gogid: &str) -> bool {
    there(&journal_path(gogid))
}

/// Forget a stopped rebuild of a game that is being removed, and its copy in the data root.
pub(crate) fn forget(gogid: &str) -> io::Result<()> {
    remove_if_there(&copy_of(&compat::user_path(gogid)))?;
    remove_if_there(&journal_path(gogid))
}

/// A journal of a game whose dir is gone (deleted by hand) has nothing to undo. The caller
/// has checked that `root` is where a build may go: one recorded on a drive that isn't
/// mounted is refused before.
pub(super) fn drop_orphan(gogid: &str, root: &Path) -> Result<(), MacAppError> {
    let gone = matches!(root.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound);
    if !gone || !pending(gogid) {
        return Ok(());
    }
    let _lock = relocate::lock_game(gogid)?;
    Ok(forget(gogid)?)
}

fn write_journal(gogid: &str, j: &Journal) -> Result<(), MacAppError> {
    // A test's full disk.
    #[cfg(any(test, feature = "test-util"))]
    if std::env::var("GOGO_TEST_REBUILD").is_ok_and(|v| v == "full") {
        return Err(io::Error::from(io::ErrorKind::StorageFull).into());
    }
    Ok(write_json_durably(&journal_path(gogid), j)?)
}

/// A rebuild is running or was killed: the same words wherever the game is refused for it.
pub(crate) fn unfinished(gogid: &str, root: &Path) -> String {
    format!(
        "a rebuild of {gogid} is running or stopped part way: if none is running, \
         `gogo linux-app setup {gogid}` undoes it. Its files from before are kept in {}",
        shown(root)
    )
}

/// A rebuild didn't finish and can't be undone.
fn cant_undo(gogid: &str, root: &Path) -> String {
    format!(
        "a rebuild of {gogid} didn't finish, and what was there before it isn't all there \
         any more, so it can't be undone: rebuild the game (`gogo linux-app {gogid} --yes`) \
         or remove it (`gogo apps remove {gogid}`). What is left of its files from before is \
         in {}",
        shown(root)
    )
}

/// Undo a rebuild of `gogid` that was killed. Needs no room and no network. If what was
/// there before it isn't all there, nothing is put back and the game stays unfinished: only
/// a build goes on (`building`).
pub fn settle(gogid: &str, building: bool) -> Result<Vec<String>, MacAppError> {
    if compat::validate_gogid(gogid).is_err() || !there(&journal_path(gogid)) {
        return Ok(Vec::new());
    }
    let dirs = GameDirs::for_game(gogid)?;
    if !dirs.root.is_dir() {
        return Ok(Vec::new());
    }
    let _lock = relocate::lock_game(gogid)?;
    game::refuse_running(gogid, &dirs.root, &dirs.prefix)?;
    let Some(j) = read_journal(gogid)? else {
        return Ok(Vec::new());
    };
    let mut said = Vec::new();
    let mut stuck = j.unfinished;
    if !j.records.is_empty() {
        let switched = j.switched(&dirs);
        if go_back(gogid, &j, &dirs)? {
            said.push(undone(&j, switched, &dirs));
        } else {
            stuck = true;
        }
    }
    if stuck {
        if !building {
            return refuse(cant_undo(gogid, &dirs.root));
        }
        said.push(
            "an earlier rebuild of this game didn't finish and can't be undone: this build \
             goes on from what is there"
                .into(),
        );
    }
    Ok(said)
}

/// What [`settle`] says it has undone.
fn undone(j: &Journal, switched: bool, dirs: &GameDirs) -> String {
    if !j.had() {
        return "an earlier build of this game didn't finish: there was nothing before it to \
                go back to"
            .into();
    }
    let mut said = "an earlier rebuild of this game didn't finish, so it was undone: what was \
                    there before it is back"
        .to_string();
    let made: Vec<String> = (kept(&dirs.root).iter())
        .filter(|p| name_of(p).contains(".failed-"))
        .map(|p| shown(p))
        .collect();
    if !made.is_empty() {
        said += &format!(". What failed to finish is kept in {}", made.join(", "));
    }
    if switched && !j.prefix {
        said += ". The Wine prefix, with the saves in it, may have new settings";
    }
    said
}

/// Undo what `j` moved, made and wrote, then drop the journal. A first build that got past
/// its switch is left as it is: there is nothing to go back to. `false`: something of what
/// was there before is gone, so nothing is put back, and the journal says only that.
fn go_back(gogid: &str, j: &Journal, dirs: &GameDirs) -> Result<bool, MacAppError> {
    if !j.all_there(dirs) {
        close(gogid, dirs, true)?;
        return Ok(false);
    }
    let switched = j.switched(dirs);
    if j.had() || !switched {
        put_back(j, dirs)?;
        drop_new(j, dirs)?;
        // Before the switch the build has written none of them.
        if switched {
            restore_records(gogid, j, dirs)?;
        }
    } else {
        remove_if_there(&j.at(dirs).join(NEW_MARK))?;
    }
    step("back")?;
    // The journal goes only once everything is back.
    close(gogid, dirs, j.unfinished)?;
    Ok(true)
}

fn restore_records(gogid: &str, j: &Journal, dirs: &GameDirs) -> Result<(), MacAppError> {
    let paths = record_paths(gogid, dirs);
    for (i, (path, &was)) in paths.iter().zip(&j.records).enumerate() {
        if i == OVERRIDE && (j.wrote.is_none() || read_override(gogid)? != j.wrote) {
            continue;
        }
        let copy = copy_of(path);
        if !was {
            named(path, remove_if_there(path))?;
        } else if there(&copy) {
            named(path, fs::rename(copy, path))?;
        }
    }
    Ok(())
}

/// The journal goes, or for a game that stays unfinished is left saying only that; then
/// the copies.
fn close(gogid: &str, dirs: &GameDirs, unfinished: bool) -> Result<(), MacAppError> {
    match unfinished {
        true => write_journal(gogid, &Journal::new(false, true))?,
        false => remove_if_there(&journal_path(gogid))?,
    }
    Ok(forget_copies(gogid, dirs)?)
}

/// Move what is at `at` aside, if anything, and `from` there.
fn take_place(from: &Path, at: &Path) -> io::Result<()> {
    match at.symlink_metadata() {
        Ok(m) if m.is_symlink() => fs::remove_file(at)?,
        Ok(_) => fs::rename(at, aside_folder(at, "failed"))?,
        Err(_) => {}
    }
    fs::rename(from, at)
}

/// Bring the old files back. Whatever is in their place by now is set aside, never
/// deleted.
fn put_back(j: &Journal, dirs: &GameDirs) -> Result<(), MacAppError> {
    let at = j.at(dirs);
    match j.old(dirs) {
        Some(old) if there(&old) => take_place(&old, &at)?,
        // Never moved, or moved back already.
        Some(_) => {}
        None if there(&at) && j.switched(dirs) => fs::rename(&at, aside(&at, "failed"))?,
        None => {}
    }
    if let Some(name) = &j.game
        && there(&dirs.root.join(name))
    {
        take_place(&dirs.root.join(name), &dirs.game)?;
    }
    if let Some(name) = &j.folder {
        refuse_linked_gog(&dirs.prefix)?;
        let Some(before) = name_before(name) else {
            return refuse(format!("{} isn't a name gogo gave a folder", visible(name)));
        };
        if let Some(gog) = gog_dir(&dirs.prefix)
            && there(&gog.join(name))
        {
            take_place(&gog.join(name), &gog.join(before))?;
        }
    }
    Ok(())
}

/// [`aside`] for a folder that may be a Windows one, where a `.app` in the name means
/// nothing: the time goes after the whole name.
fn aside_folder(path: &Path, what: &str) -> PathBuf {
    let time = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%S");
    let name = name_of(path);
    let named = |n: u32| match n {
        1 => path.with_file_name(format!("{name}.{what}-{time}")),
        n => path.with_file_name(format!("{name}.{what}-{time}-{n}")),
    };
    (1..).map(named).find(|p| !there(p)).expect("a free name")
}

/// What was made and never switched to: a copy of the game's files goes, an installed
/// prefix is kept.
fn drop_new(j: &Journal, dirs: &GameDirs) -> io::Result<()> {
    let logs = dirs.root.join(NEW_LOGS);
    if there(&logs) {
        remove_tree(&logs)?;
    }
    let new = j.made(dirs);
    match (there(&new), j.prefix) {
        (false, _) => Ok(()),
        (true, true) => fs::rename(&new, aside(&j.at(dirs), "failed")),
        (true, false) => remove_tree(&new),
    }
}

/// Put a finished installer build's logs in place of the old ones.
fn swap_logs(dirs: &GameDirs) -> io::Result<()> {
    let (new, at) = (dirs.root.join(NEW_LOGS), dirs.root.join(INSTALL_LOGS));
    if !there(&new) {
        return Ok(());
    }
    if there(&at) {
        named(&at, remove_tree(&at))?;
    }
    named(&at, fs::rename(new, &at))
}

/// The free space in `dir`; a test says `GOGO_TEST_REBUILD=space:<bytes>`, which also
/// counts the new files as a full copy.
fn space(dir: &Path, needed: u64, bytes: u64) -> io::Result<(u64, u64)> {
    #[cfg(any(test, feature = "test-util"))]
    if let Ok(v) = std::env::var("GOGO_TEST_REBUILD")
        && let Some(free) = v.strip_prefix("space:").and_then(|v| v.parse().ok())
    {
        return Ok((bytes, free));
    }
    let _ = bytes;
    Ok((needed, fs4::available_space(dir)?))
}

/// The earlier versions of the game's files that `snapshot` (the game's dir as a
/// snapshot has it) lacks: a rollback to it takes them out of the game's dir.
pub(super) fn not_in(root: &Path, snapshot: &Path) -> Vec<PathBuf> {
    kept(root)
        .into_iter()
        .filter(|p| {
            p.strip_prefix(root)
                .is_ok_and(|rel| !there(&snapshot.join(rel)))
        })
        .collect()
}

/// The earlier versions of a game's files in its dir, which `apps remove` deletes with
/// it: a line each, with its size. Some names are the game's, so they are made visible.
pub fn kept_lines(root: &Path) -> Vec<String> {
    kept(root)
        .into_iter()
        .map(|p| {
            let size = match p.is_symlink() {
                true => "a link".into(),
                false => crate::macapp::dir_size(&p).map_or_else(|_| "?".into(), human_size),
            };
            format!("{} ({size})", shown(&p))
        })
        .collect()
}

/// `doctor`'s findings: a rebuild that stopped, and the earlier versions of the files.
pub(super) fn doctor_findings(gogid: &str, root: &Path) -> Vec<Finding> {
    const CHECK: &str = "rebuild";
    let mut out = Vec::new();
    let finding = |level, message: String, hint: String| Finding {
        hint: Some(hint),
        ..Finding::new(CHECK, level, message)
    };
    if there(&journal_path(gogid)) {
        // The journal is there while a rebuild runs too: the game's lock tells which.
        out.push(match relocate::lock_game(gogid) {
            Err(MacAppError::Apps(_)) => finding(
                Level::Warn,
                "a rebuild of this game is running".into(),
                "wait for it to finish".into(),
            ),
            _ => finding(
                Level::Fail,
                "a rebuild of this game stopped part way".into(),
                format!("`gogo linux-app setup {gogid}` undoes it, or says why it can't"),
            ),
        });
    }
    let kept = kept(root);
    if !kept.is_empty() {
        let list: Vec<String> = kept.iter().map(|p| shown(p)).collect();
        out.push(finding(
            Level::Info,
            format!(
                "earlier versions of this game's files, which may hold saves: {}",
                list.join(", ")
            ),
            "delete the ones you don't need".into(),
        ));
    }
    out
}

/// One build's changes to a game's dir.
pub(super) struct Rebuild {
    gogid: String,
    dirs: GameDirs,
    /// The game's lock: nothing launches, moves or changes it while the build runs.
    pub(super) lock: fs::File,
    journal: Option<Journal>,
    /// The game was unfinished before this build, and stays so if it fails.
    unfinished: bool,
    /// The override file as it was.
    before: Option<String>,
}

impl Rebuild {
    /// Take the game's lock and refuse what would make a switch unsafe. `depot`: the
    /// build links its files into the prefix.
    pub(super) fn open(gogid: &str, dirs: &GameDirs, depot: bool) -> Result<Rebuild, MacAppError> {
        let lock = relocate::lock_game(gogid)?;
        game::refuse_running(gogid, &dirs.root, &dirs.prefix)?;
        refuse_link(&dirs.game)?;
        if depot {
            refuse_linked_gog(&dirs.prefix)?;
        }
        // [`settle`] has run: a journal left says only that the game is unfinished.
        let unfinished = match read_journal(gogid)? {
            Some(j) if !j.records.is_empty() => {
                return refuse(unfinished(gogid, &dirs.root));
            }
            j => j.is_some(),
        };
        Ok(Rebuild {
            gogid: gogid.to_string(),
            dirs: dirs.clone(),
            lock,
            journal: None,
            unfinished,
            before: read_override(gogid)?,
        })
    }

    /// Refuse a depot rebuild whose new files don't fit beside the old ones, which stay.
    /// `bytes`: the size of what `tree` puts in the game.
    pub(super) fn check_space(&self, tree: &Path, bytes: u64) -> Result<(), MacAppError> {
        let root = &self.dirs.root;
        if !there(&self.dirs.game) {
            return Ok(());
        }
        let needed = materialize::plan_tree(tree, &root.join("game.new"), bytes).extra_bytes;
        let (needed, free) = space(root, needed, bytes)?;
        if needed <= free {
            return Ok(());
        }
        let mut said = format!(
            "not enough space in {} to rebuild: the new game files need {} beside the old \
             ones, which are kept, and {} is free. Nothing was changed",
            shown(root),
            human_size(needed),
            human_size(free)
        );
        let kept = kept_lines(root);
        if !kept.is_empty() {
            said += "\nEarlier versions of this game's files are there too:";
            for line in kept {
                said += &format!("\n  {line}");
            }
            said += "\nThey may hold saves: delete one only if you know you don't need it";
        }
        // A full disk to whoever only looks at the kind, as the desktop app does.
        Err(io::Error::new(io::ErrorKind::StorageFull, said).into())
    }

    fn write(&self) -> Result<(), MacAppError> {
        match &self.journal {
            Some(j) => write_journal(&self.gogid, j),
            None => Ok(()),
        }
    }

    fn begin(&mut self, prefix: bool) -> Result<PathBuf, MacAppError> {
        let mut j = Journal::new(prefix, self.unfinished);
        let new = j.made(&self.dirs);
        // Only gogo makes one, and no game runs from it.
        if there(&new) {
            match prefix {
                true => fs::rename(&new, aside(&j.at(&self.dirs), "failed"))?,
                false => remove_tree(&new)?,
            }
        }
        // A finished build's logs that couldn't be put in place.
        let logs = self.new_logs();
        if there(&logs) {
            named(&logs, remove_tree(&logs))?;
        }
        let at = j.at(&self.dirs);
        j.old = there(&at).then(|| name_of(&aside(&at, "old")));
        // The marks of a build that was never finished: these are old files now.
        for dir in [&self.dirs.game, &self.dirs.prefix] {
            let mark = dir.join(NEW_MARK);
            named(&mark, remove_if_there(&mark))?;
        }
        j.records = copy_records(&self.gogid, &self.dirs)?;
        self.journal = Some(j);
        self.write()?;
        // A killed run leaves a launcher that knows to refuse the game.
        if self.dirs.root.join(game::LAUNCH_SH).is_file() {
            launcher::write_script(&self.dirs.root)?;
        }
        step("copying")?;
        Ok(new)
    }

    /// Where a depot build copies the new game files to.
    pub(super) fn new_game(&mut self) -> Result<PathBuf, MacAppError> {
        self.begin(false)
    }

    /// Where an installer build puts its new prefix before the switch.
    pub(super) fn new_prefix(&mut self) -> Result<PathBuf, MacAppError> {
        self.begin(true)
    }

    /// Where an installer build's logs wait until the build is done.
    pub(super) fn new_logs(&self) -> PathBuf {
        self.dirs.root.join(NEW_LOGS)
    }

    /// Put the new files in place, the old ones aside, by renames only. A depot build
    /// names its `tree`: a real dir at `C:\GOG\<tree>` is an installer build's game.
    pub(super) fn switch(&mut self, tree: Option<&str>) -> Result<(), MacAppError> {
        let dirs = &self.dirs;
        game::refuse_running(&self.gogid, &dirs.root, &dirs.prefix)?;
        let Some(j) = &mut self.journal else {
            return Ok(());
        };
        if let Some(tree) = tree {
            refuse_linked_gog(&dirs.prefix)?;
            let link = dirs.prefix.join("drive_c/GOG").join(tree);
            if link.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                let name = name_of(&aside_folder(&link, "old"));
                if name_before(&name) != Some(tree) {
                    return refuse(format!(
                        "{} can't be moved aside under that name: rename it, then rebuild",
                        shown(&link)
                    ));
                }
                j.folder = Some(name);
            }
        } else if there(&dirs.game) {
            // The installer's game is in the new prefix: these files are an earlier one's.
            j.game = Some(name_of(&aside(&dirs.game, "old")));
        }
        let mark = j.made(dirs).join(NEW_MARK);
        named(&mark, create_tmp(&mark))?;
        j.stage = Stage::Switching;
        self.write()?;
        let Some(j) = &mut self.journal else {
            return Ok(());
        };
        step("switching")?;
        if let Some(to) = &j.folder
            && let Some(before) = name_before(to)
        {
            let gog = dirs.prefix.join("drive_c/GOG");
            fs::rename(gog.join(before), gog.join(to))?;
            step("folder")?;
        }
        if let Some(old) = j.old(dirs) {
            fs::rename(j.at(dirs), old)?;
        }
        step("old-aside")?;
        if let Some(to) = &j.game {
            fs::rename(&dirs.game, dirs.root.join(to))?;
            step("game-aside")?;
        }
        fs::rename(j.made(dirs), j.at(dirs))?;
        step("new-in-place")
    }

    /// The build wrote its flags to the override file, if it did.
    pub(super) fn wrote_override(&mut self) -> Result<(), MacAppError> {
        let now = read_override(&self.gogid)?;
        if now != self.before
            && let Some(j) = &mut self.journal
        {
            j.wrote = now;
        }
        self.write()
    }

    /// The build is done: say where the old files are, then close.
    pub(super) fn finish(self, emit: Emit<'_>) {
        let Some(j) = &self.journal else {
            return;
        };
        self.say_kept(j, emit);
        // The journal goes first: with it gone the build is done, and nothing that fails
        // after that gets it undone.
        let done = step("closing").and_then(|()| {
            close(&self.gogid, &self.dirs, false)?;
            let mark = j.at(&self.dirs).join(NEW_MARK);
            named(&mark, remove_if_there(&mark))?;
            Ok(swap_logs(&self.dirs)?)
        });
        if let Err(e) = done {
            warn(
                emit,
                format!(
                    "the build is done, but not everything was cleaned up: {}",
                    visible(&e.to_string())
                ),
            );
        }
    }

    /// Where saves may be that the new game doesn't have.
    fn say_kept(&self, j: &Journal, emit: Emit<'_>) {
        let dirs = &self.dirs;
        name_kept(&dirs.root, emit);
        let old = j.old(dirs);
        if j.prefix {
            if let Some(old) = old {
                warn(
                    emit,
                    format!(
                        "the new prefix starts without the old install's saves and settings: \
                         they are in {}",
                        shown(&old)
                    ),
                );
            }
            if let Some(game) = &j.game {
                warn(
                    emit,
                    format!(
                        "the files of the build from the depot are now in {}: saves it kept \
                         there aren't in the new one",
                        shown(&dirs.root.join(game))
                    ),
                );
            }
            return;
        }
        if let Some(old) = old {
            warn(
                emit,
                format!(
                    "the new game starts without what was saved or changed in the old game's \
                     folder: copy what you need from {} into {}",
                    shown(&old),
                    shown(&dirs.game)
                ),
            );
        }
        if let (Some(folder), Some(gog)) = (&j.folder, gog_dir(&dirs.prefix)) {
            warn(
                emit,
                format!(
                    "{} is from an offline installer, and no saves were taken from it: if this \
                     game saves in its own folder, copy those saves into {}",
                    shown(&gog.join(folder)),
                    shown(&dirs.game)
                ),
            );
        }
        // An installer build's game under another name than the depot's.
        for e in (gog_dir(&dirs.prefix).into_iter())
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
                        "{} is from an earlier install, and this build doesn't use it: saves \
                         kept there aren't in the new game",
                        shown(&e.path())
                    ),
                );
            }
        }
    }

    /// The build failed: undo it, and put back gogo's own files.
    pub(super) fn undo(self, emit: Emit<'_>) {
        let Some(j) = &self.journal else {
            return;
        };
        let (dirs, gogid) = (&self.dirs, &self.gogid);
        // What the build's own Wine runs leave ends shortly: what stays is a game.
        let until = Instant::now() + Duration::from_secs(10);
        while j.stage != Stage::Copying
            && let Err(e) = game::refuse_running(gogid, &dirs.root, &dirs.prefix)
        {
            if Instant::now() > until {
                warn(
                    emit,
                    format!(
                        "the rebuild failed, and nothing is put back yet, because the game \
                         is in use: {e}. Then run `gogo linux-app setup {gogid}`, which puts \
                         it back"
                    ),
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let switched = j.switched(dirs);
        match step("undoing").and_then(|()| go_back(gogid, j, dirs)) {
            Err(e) => warn(
                emit,
                format!(
                    "the rebuild failed, and not everything could be put back: {}. \
                     `gogo linux-app setup {gogid}` finishes that",
                    visible(&e.to_string())
                ),
            ),
            Ok(false) => warn(
                emit,
                format!("the rebuild failed: {}", cant_undo(gogid, &dirs.root)),
            ),
            Ok(true) if j.had() && switched => {
                let back = match j.unfinished {
                    true => {
                        "what was there before it is back, but the game is still \
                             unfinished: rebuild it"
                    }
                    false => "the old game is back in place",
                };
                let prefix = match j.prefix {
                    true => "",
                    false => ". The Wine prefix, with the saves in it, may have new settings",
                };
                warn(emit, format!("the rebuild failed: {back}{prefix}"));
            }
            Ok(true) => {}
        }
        name_kept(&dirs.root, emit);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::fs::MetadataExt as _;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::MutexGuard;

    use super::*;
    use crate::engine::events::ProgressEvent;

    const ID: &str = "1999999902";
    /// An installer build's folder in `C:\GOG`, which a depot build's link replaces.
    const FOLDER: &str = "prefix/drive_c/GOG/Name";
    const RECORDS: [&str; 5] = [
        "gogo-launch.toml",
        "state.toml",
        "launch.conf",
        "content.toml",
        "build-manifest.json",
    ];

    /// A game with a save in each place, in a data root of its own.
    struct Home {
        dirs: GameDirs,
        _tmp: tempfile::TempDir,
        _env: MutexGuard<'static, ()>,
    }

    impl Home {
        fn new() -> Home {
            let env = crate::test_util::env_lock();
            let tmp = crate::test_util::private_tmp();
            // SAFETY: env mutation under the shared env mutex.
            unsafe {
                std::env::set_var("GOGO_HOME", tmp.path());
                std::env::remove_var("GOGO_TEST_REBUILD");
            }
            let home = Home {
                dirs: GameDirs::for_game(ID).unwrap(),
                _tmp: tmp,
                _env: env,
            };
            home.write("game/save", "mine");
            home.write(&format!("{FOLDER}/save"), "theirs");
            for name in RECORDS {
                home.write(name, "before");
            }
            home
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.dirs.root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.dirs.root.join(path)).ok()
        }

        /// The one entry of the game's dir, or of a folder in it, whose path starts
        /// with `prefix`.
        fn only(&self, prefix: &str) -> String {
            let dir = prefix.rsplit_once('/').map_or("", |(dir, _)| dir);
            let found: Vec<String> = fs::read_dir(self.dirs.root.join(dir))
                .unwrap()
                .flatten()
                .map(|e| Path::new(dir).join(e.file_name()).display().to_string())
                .filter(|n| n.starts_with(prefix))
                .collect();
            assert_eq!(found.len(), 1, "{prefix}: {found:?}");
            found[0].clone()
        }

        fn stop(&self, at: &str) {
            // SAFETY: as in `new`.
            unsafe { std::env::set_var("GOGO_TEST_REBUILD", at) };
        }

        fn open(&self) -> Result<Rebuild, MacAppError> {
            Rebuild::open(ID, &self.dirs, true)
        }

        /// A depot build up to its switch.
        fn depot(&self) -> Result<Rebuild, MacAppError> {
            let mut r = self.open()?;
            let new = r.new_game()?;
            fs::create_dir_all(&new)?;
            fs::write(new.join("new"), "new")?;
            r.switch(Some("Name"))?;
            Ok(r)
        }

        /// An installer build up to its switch.
        fn installer(&self) -> Result<Rebuild, MacAppError> {
            let mut r = self.open()?;
            let new = r.new_prefix()?;
            fs::create_dir_all(&new)?;
            fs::write(new.join("new"), "new")?;
            fs::create_dir_all(r.new_logs())?;
            fs::write(r.new_logs().join("log"), "new")?;
            r.switch(None)?;
            Ok(r)
        }

        /// Run `build` and kill it at `step`.
        fn kill(&self, step: &str, build: fn(&Home) -> Result<Rebuild, MacAppError>) {
            self.stop(&format!("kill:{step}"));
            let died = catch_unwind(AssertUnwindSafe(|| build(self).map(drop)));
            assert!(died.is_err(), "not killed at {step}");
            self.stop("");
        }

        /// What the build's setup does after the switch.
        fn set_up(&self) {
            for name in RECORDS {
                self.write(name, "after");
            }
        }

        fn old_is_in_place(&self) {
            assert_eq!(self.read("game/save").as_deref(), Some("mine"));
            let folder = self.read(&format!("{FOLDER}/save"));
            assert_eq!(folder.as_deref(), Some("theirs"));
            assert!(!self.dirs.root.join("game.new").exists());
            assert!(!self.dirs.root.join("prefix.new").exists());
            assert!(!there(&journal_path(ID)));
            for name in RECORDS {
                assert_eq!(self.read(name).as_deref(), Some("before"), "{name}");
            }
            self.nothing_is_left_over();
        }

        /// No copy of a record and no mark of the new files where the game is.
        fn nothing_is_left_over(&self) {
            for name in RECORDS {
                let copy = copy_of(&self.dirs.root.join(name));
                assert!(!copy.exists(), "{name}");
            }
            for dir in [&self.dirs.game, &self.dirs.prefix] {
                assert!(!dir.join(NEW_MARK).exists(), "{}", dir.display());
            }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            self.stop("");
        }
    }

    /// The warnings `f` emits.
    fn warnings(f: impl FnOnce(Emit<'_>)) -> String {
        let mut said = Vec::new();
        f(&mut |e| {
            if let ProgressEvent::Warn { message } = e {
                said.push(message.clone());
            }
        });
        said.join("\n")
    }

    #[test]
    fn a_rebuild_keeps_the_old_files_and_names_them() {
        let h = Home::new();
        let r = h.depot().unwrap();
        let said = warnings(|emit| r.finish(emit));
        assert_eq!(h.read("game/new").as_deref(), Some("new"));
        let old = h.only("game.old-");
        assert_eq!(h.read(&format!("{old}/save")).as_deref(), Some("mine"));
        let folder = fs::read_dir(h.dirs.prefix.join("drive_c/GOG")).unwrap();
        let folder = folder.flatten().next().unwrap().path().join("save");
        assert_eq!(fs::read_to_string(folder).unwrap(), "theirs");
        assert!(said.contains(&old), "{said}");
        assert!(said.contains("copy what you need from"), "{said}");
        assert!(said.contains("from an offline installer"), "{said}");
        assert!(!there(&journal_path(ID)));
        h.nothing_is_left_over();
    }

    type Build = fn(&Home) -> Result<Rebuild, MacAppError>;

    /// A whole build, as [`Home::kill`] wants one.
    fn depot_done(h: &Home) -> Result<Rebuild, MacAppError> {
        let r = h.depot()?;
        h.set_up();
        r.finish(&mut |_| {});
        Err(MacAppError::Apps("done".into()))
    }

    fn installer_done(h: &Home) -> Result<Rebuild, MacAppError> {
        let r = h.installer()?;
        h.set_up();
        r.finish(&mut |_| {});
        Err(MacAppError::Apps("done".into()))
    }

    #[test]
    fn a_kill_at_any_step_is_undone_without_writing_anything() {
        let lanes: [(Build, &[&str]); 2] = [
            (
                depot_done,
                &[
                    "copying",
                    "switching",
                    "folder",
                    "old-aside",
                    "new-in-place",
                    "closing",
                ],
            ),
            (
                installer_done,
                &[
                    "copying",
                    "switching",
                    "old-aside",
                    "game-aside",
                    "new-in-place",
                    "closing",
                ],
            ),
        ];
        for (build, steps) in lanes {
            for step in steps {
                let h = Home::new();
                h.kill(step, build);
                assert!(pending(ID), "{step}");
                // As the launcher's setup does between the two renames.
                if *step == "old-aside" && !h.dirs.prefix.exists() {
                    h.write("prefix/made-since", "");
                }
                // A full disk: no file can be written, and none has to be.
                let copy = copy_of(&h.dirs.state_toml);
                let ino = fs::metadata(&copy).unwrap().ino();
                let switched = h.read("state.toml").as_deref() == Some("after");
                h.stop("full");
                let said = settle(ID, false).unwrap().join("\n");
                h.stop("");
                assert!(said.contains("so it was undone"), "{step}: {said}");
                if switched {
                    // Renamed back, not written anew.
                    let now = fs::metadata(&h.dirs.state_toml).unwrap().ino();
                    assert_eq!(now, ino, "{step}");
                    // What didn't finish is kept and named.
                    let failed = kept(&h.dirs.root);
                    let new = failed.iter().find(|p| p.join("new").is_file());
                    assert!(said.contains(&shown(new.unwrap())), "{step}: {said}");
                }
                h.old_is_in_place();
                assert!(!h.dirs.root.join(NEW_LOGS).exists());
                assert!(settle(ID, false).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn a_killed_undo_is_finished_by_the_next_change() {
        for build in [Home::depot as Build, Home::installer] {
            for at in ["undoing", "back"] {
                let h = Home::new();
                let r = build(&h).unwrap();
                h.set_up();
                h.stop(&format!("kill:{at}"));
                assert!(catch_unwind(AssertUnwindSafe(|| r.undo(&mut |_| {}))).is_err());
                h.stop("");
                // What is back already isn't taken for something that is gone.
                settle(ID, false).unwrap();
                h.old_is_in_place();
            }
        }
    }

    #[test]
    fn old_files_deleted_by_hand_are_not_claimed_back() {
        for (build, step, gone) in [
            (Home::depot as Build, "old-aside", "game.old-"),
            (Home::depot, "new-in-place", "game.old-"),
            (Home::installer, "new-in-place", "prefix.old-"),
        ] {
            let h = Home::new();
            h.kill(step, build);
            fs::remove_dir_all(h.dirs.root.join(h.only(gone))).unwrap();
            let at = h.read("game/new");
            for _ in 0..2 {
                let e = settle(ID, false).unwrap_err().to_string();
                assert!(e.contains("can't be undone"), "{step}: {e}");
                assert!(pending(ID), "{step}");
            }
            assert_eq!(h.read("game/new"), at, "{step}");
            // Only a build goes on, and one that fails leaves it unfinished.
            let said = settle(ID, true).unwrap().join("\n");
            assert!(said.contains("goes on from what is there"), "{said}");
            h.stop("fail:new-in-place");
            let mut r = h.open().unwrap();
            fs::create_dir_all(r.new_game().unwrap()).unwrap();
            assert!(r.switch(Some("Name")).is_err());
            h.stop("");
            let said = warnings(|emit| r.undo(emit));
            assert!(said.contains("is still unfinished"), "{said}");
            assert!(settle(ID, false).is_err(), "{step}");
            settle(ID, true).unwrap();
            h.depot().unwrap().finish(&mut |_| {});
            assert!(!pending(ID), "{step}");
            h.nothing_is_left_over();
        }
    }

    #[test]
    fn logs_that_cant_be_put_away_dont_undo_a_finished_build() {
        let h = Home::new();
        // A file where the logs' folder goes fails the swap.
        h.write("install", "");
        let r = h.installer().unwrap();
        h.set_up();
        let said = warnings(|emit| r.finish(emit));
        assert!(said.contains("not everything was cleaned up"), "{said}");
        assert!(said.contains("/install: "), "{said}");
        assert!(settle(ID, false).unwrap().is_empty());
        assert_eq!(h.read("prefix/new").as_deref(), Some("new"));
        assert_eq!(h.read("state.toml").as_deref(), Some("after"));
        h.nothing_is_left_over();
        // The next build has room for its own logs.
        assert!(h.dirs.root.join(NEW_LOGS).is_dir());
        h.open().unwrap().new_prefix().unwrap();
        assert!(!h.dirs.root.join(NEW_LOGS).exists());
    }

    #[test]
    fn a_folder_at_one_of_gogos_names_is_named() {
        for at in ["game/.gogo-new", "state.toml.before-rebuild"] {
            let h = Home::new();
            fs::create_dir_all(h.dirs.root.join(at)).unwrap();
            let e = h.depot().map(drop).unwrap_err().to_string();
            assert!(e.contains(at), "{e}");
        }
    }

    #[test]
    fn a_mark_in_the_old_files_doesnt_make_them_the_new_ones() {
        // Before the switch is done.
        for (build, at) in [
            (Home::depot as Build, "game/.gogo-new"),
            (Home::installer, "prefix/.gogo-new"),
        ] {
            let h = Home::new();
            h.kill("switching", build);
            h.write(at, "");
            let said = settle(ID, false).unwrap().join("\n");
            assert!(said.contains("so it was undone"), "{at}: {said}");
            assert_eq!(h.read("game/save").as_deref(), Some("mine"));
            assert!(!pending(ID));
        }
        // The folder a depot build's link replaces, back where it was.
        let h = Home::new();
        h.kill("new-in-place", Home::depot);
        let gog = h.dirs.prefix.join("drive_c/GOG");
        let aside = h.only(&format!("{FOLDER}.old-"));
        fs::rename(h.dirs.root.join(aside), gog.join("Name")).unwrap();
        h.write(&format!("{FOLDER}/.gogo-new"), "");
        settle(ID, false).unwrap();
        assert_eq!(h.read("game/save").as_deref(), Some("mine"));
        assert!(!pending(ID));
    }

    #[test]
    fn doctor_tells_a_running_rebuild_from_a_stopped_one() {
        let h = Home::new();
        h.kill("new-in-place", Home::depot);
        let said = || {
            let found = doctor_findings(ID, &h.dirs.root);
            (found[0].level, found[0].message.clone())
        };
        let lock = relocate::lock_game(ID).unwrap();
        let running = "a rebuild of this game is running".to_string();
        assert_eq!(said(), (Level::Warn, running));
        drop(lock);
        let stopped = "a rebuild of this game stopped part way".to_string();
        assert_eq!(said(), (Level::Fail, stopped));
    }

    #[test]
    fn a_journal_of_a_deleted_game_is_dropped() {
        let h = Home::new();
        h.kill("new-in-place", Home::depot);
        // Not while the dir is there.
        drop_orphan(ID, &h.dirs.root).unwrap();
        assert!(pending(ID));
        fs::remove_dir_all(&h.dirs.root).unwrap();
        drop_orphan(ID, &h.dirs.root).unwrap();
        assert!(!pending(ID));
    }

    #[test]
    fn a_kill_while_copying_leaves_a_launcher_that_refuses() {
        let h = Home::new();
        h.write(
            "launch.sh",
            "#!/bin/sh\n# from before rebuilds were recorded\n",
        );
        h.kill("copying", Home::depot);
        let script = h.read("launch.sh").unwrap();
        assert!(script.contains(".linux-rebuild.json"), "{script}");
    }

    #[test]
    fn a_folder_ending_in_app_is_moved_aside_too() {
        let h = Home::new();
        h.write("prefix/drive_c/GOG/X.app/save", "kept");
        h.stop("fail:folder");
        let mut r = h.open().unwrap();
        fs::create_dir_all(r.new_game().unwrap()).unwrap();
        assert!(r.switch(Some("X.app")).is_err());
        let gog = h.dirs.prefix.join("drive_c/GOG");
        assert!(!gog.join("X.app").exists());
        assert!(kept_lines(&h.dirs.root).join(" ").contains("X.app.old-"));
        r.undo(&mut |_| {});
        assert!(gog.join("X.app/save").is_file());
    }

    #[test]
    fn a_failed_build_puts_the_old_game_and_gogos_files_back() {
        let h = Home::new();
        let l4 = compat::user_path(ID);
        fs::create_dir_all(l4.parent().unwrap()).unwrap();
        fs::write(&l4, "[platforms.linux]\n").unwrap();
        for (edited, left) in [(false, "[platforms.linux]\n"), (true, "the player's")] {
            let mut r = h.depot().unwrap();
            h.set_up();
            fs::write(&l4, "the build's").unwrap();
            r.wrote_override().unwrap();
            if edited {
                fs::write(&l4, "the player's").unwrap();
            }
            let said = warnings(|emit| r.undo(emit));
            h.old_is_in_place();
            assert_eq!(fs::read_to_string(&l4).unwrap(), left);
            assert!(!copy_of(&l4).exists());
            fs::write(&l4, "[platforms.linux]\n").unwrap();
            assert!(said.contains("the old game is back in place"), "{said}");
        }
        // Stopped at the switch itself, the same.
        h.stop("fail:old-aside");
        let mut r = h.open().unwrap();
        fs::create_dir_all(r.new_game().unwrap()).unwrap();
        assert!(r.switch(Some("Name")).is_err());
        r.undo(&mut |_| {});
        h.old_is_in_place();
    }

    #[test]
    fn a_journal_gogo_did_not_write_moves_nothing() {
        let h = Home::new();
        let path = journal_path(ID);
        let journal = |schema: u32, old: &str| {
            format!(
                "{{\"schema\":{schema},\"stage\":\"switching\",\"prefix\":false,\"old\":\"{old}\",\
                 \"unfinished\":false,\"folder\":null,\"game\":null,\"records\":[],\"wrote\":null}}"
            )
        };
        for (text, why) in [
            (journal(2, "game.old-20260102T030405"), "another version"),
            (journal(1, "../game.old-20260102T030405"), "unexpected name"),
            (journal(1, "prefix"), "unexpected name"),
            (" ".repeat(65 << 20), "can't be read"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            let e = settle(ID, true).unwrap_err().to_string();
            assert!(e.contains(why), "{why}: {e}");
            assert!(path.exists());
            assert_eq!(h.read("game/save").as_deref(), Some("mine"));
        }
        forget(ID).unwrap();
        assert!(!pending(ID));
    }

    #[test]
    fn a_running_or_linked_game_is_left_alone() {
        let h = Home::new();
        let stat = fs::read_to_string("/proc/self/stat").unwrap();
        let start = stat.rsplit_once(") ").unwrap().1;
        let start = start.split_whitespace().nth(19).unwrap();
        let launcher = format!(".launchers/{}", std::process::id());
        let running = |e: Result<(), MacAppError>| {
            let e = e.unwrap_err().to_string();
            assert!(e.contains("is running"), "{e}");
        };
        h.write(&launcher, start);
        let e = h.open().map(drop).unwrap_err().to_string();
        assert!(e.contains(&launcher), "{e}");
        // A process's own name can hold anything.
        fs::remove_file(h.dirs.root.join(&launcher)).unwrap();
        let script = h.dirs.root.join("a\x1bb");
        fs::write(&script, "#!/bin/sh\nread x\n").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = std::process::Command::new(&script)
            .env("WINEPREFIX", &h.dirs.prefix)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let e = h.open().map(drop).unwrap_err().to_string();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(e.contains("still running") && !e.contains('\x1b'), "{e:?}");
        h.write(&launcher, start);
        // Started while the files were copied.
        fs::remove_file(h.dirs.root.join(&launcher)).unwrap();
        let mut r = h.open().unwrap();
        fs::create_dir_all(r.new_game().unwrap()).unwrap();
        h.write(&launcher, start);
        running(r.switch(Some("Name")));
        assert_eq!(h.read("game/save").as_deref(), Some("mine"));
        fs::remove_file(h.dirs.root.join(&launcher)).unwrap();
        r.undo(&mut |_| {});
        // Killed with the old files aside, then started by hand: not settled under it.
        h.kill("old-aside", Home::depot);
        h.write(&launcher, start);
        running(settle(ID, true).map(drop));
        assert_eq!(h.read("game/save"), None);
        fs::remove_file(h.dirs.root.join(&launcher)).unwrap();
        settle(ID, false).unwrap();
        h.old_is_in_place();

        // Nothing is renamed through a linked `C:\GOG`.
        let gog = h.dirs.prefix.join("drive_c/GOG");
        let elsewhere = h.dirs.root.join("elsewhere");
        fs::rename(&gog, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &gog).unwrap();
        let e = h.open().map(drop).unwrap_err().to_string();
        assert!(e.contains("is a link"), "{e}");
        fs::rename(&elsewhere, &gog).ok();
        fs::remove_file(&gog).unwrap();
        fs::rename(&elsewhere, &gog).unwrap();
        // Linked while the files were copied.
        let mut r = h.open().unwrap();
        fs::create_dir_all(r.new_game().unwrap()).unwrap();
        fs::rename(&gog, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &gog).unwrap();
        let e = r.switch(Some("Name")).unwrap_err().to_string();
        assert!(e.contains("is a link"), "{e}");
        assert!(elsewhere.join("Name/save").is_file());
        r.undo(&mut |_| {});
        fs::remove_file(&gog).unwrap();

        fs::rename(&h.dirs.game, elsewhere.join("game")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("game"), &h.dirs.game).unwrap();
        let e = h.open().map(drop).unwrap_err().to_string();
        assert!(e.contains("is a link"), "{e}");
    }

    #[test]
    fn a_rebuild_without_room_for_both_changes_nothing() {
        let h = Home::new();
        h.write("game.old-20260102T030405/save", "older");
        let tree = h.dirs.root.join("elsewhere");
        fs::create_dir_all(&tree).unwrap();
        h.stop("space:10");
        let r = h.open().unwrap();
        let e = r.check_space(&tree, 100).unwrap_err();
        assert!(matches!(&e, MacAppError::Io(io) if io.kind() == io::ErrorKind::StorageFull));
        let e = e.to_string();
        assert!(e.contains("Nothing was changed"), "{e}");
        assert!(e.contains("game.old-20260102T030405 (5 B)"), "{e}");
        assert!(e.contains("may hold saves"), "{e}");
        h.write("prefix/drive_c/GOG/\x1b[2J.old-20260102T030405/save", "");
        let lines = kept_lines(&h.dirs.root).join("\n");
        assert!(
            lines.contains("[2J") && !lines.contains('\x1b'),
            "{lines:?}"
        );
        r.check_space(&tree, 10).unwrap();
        // A size that can't be read isn't shown as nothing.
        use std::os::unix::fs::PermissionsExt as _;
        let locked = h.dirs.root.join("game.old-20260102T030405/locked");
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
        let lines = kept_lines(&h.dirs.root).join("\n");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(lines.contains("030405 (?)"), "{lines}");
        // A first build has no old files to stand beside.
        fs::remove_dir_all(&h.dirs.game).unwrap();
        r.check_space(&tree, 100).unwrap();
    }
}
