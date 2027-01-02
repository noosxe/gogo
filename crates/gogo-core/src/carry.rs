//! A player's files, brought from a game's old files into its new ones (#1220, design 16
//! §6.1): what the build shipped is recorded, so the next one can tell what the game or
//! the player added or changed. Only [`empty`] deletes a file of the old game (#1240), and
//! links are never followed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use unicode_normalization::UnicodeNormalization as _;

use crate::gog::lay::{plain, symlinked_parent};
use crate::gog::materialize::{self, Reflink};
use crate::macapp::{build_record, guarded, launch};

/// The record, in the game's own folder: it is about these files and moves with them.
pub const RECORD: &str = ".gogo-files.json";
/// gogo's own files in a game's folder: about that folder, so never another one's.
const OWN: [&str; 2] = [RECORD, build_record::FILE];
const SCHEMA: u32 = 1;
const MAX_RECORD: u64 = 64 << 20;
/// How many of gogo's records of a game stay known.
const SEALS: usize = 64;

type Time = (i64, i64);

/// A file as it was when gogo looked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Stat {
    size: u64,
    mtime: Time,
    ctime: Time,
    #[serde(default)]
    link: bool,
}

impl Stat {
    fn of(m: &fs::Metadata) -> Stat {
        Stat {
            size: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
            link: m.is_symlink(),
        }
    }

    /// Whether `now` is this file, untouched. `moved`: every change time is new, as after
    /// a copy to another disk, and says nothing.
    fn untouched(&self, now: &Stat, moved: bool) -> bool {
        (self.size, self.mtime, self.link) == (now.size, now.mtime, now.link)
            && (moved || self.ctime == now.ctime)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Laid {
    #[serde(flatten)]
    stat: Stat,
    /// Size and time of the file it was copied from: whether two builds ship the same one.
    source: Option<(u64, Time)>,
    /// GOG shipped it: it was copied from what gogo downloaded. A folder the build was
    /// made from can have saves in it. Records from before this was told lack it (#1246).
    #[serde(default)]
    shipped: bool,
}

/// What a build put in the game's folder, by [`key`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    schema: u32,
    laid: BTreeMap<String, Laid>,
    /// What GOG's support installer wrote.
    support: BTreeMap<String, Stat>,
    /// What it or the player wrote, when a kill left nobody to tell.
    #[serde(default)]
    either: BTreeMap<String, Stat>,
}

/// `rel` as the game finds it: without regard to case or Unicode form.
fn key(rel: &str) -> String {
    rel.nfc().collect::<String>().to_lowercase().nfc().collect()
}

fn is_info(key: &str) -> bool {
    key.starts_with("goggame-") && key.ends_with(".info") && !key.contains('/')
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// A file or a link.
    File,
    Dir,
    /// A pipe, a socket, or a name that is no text.
    Odd,
}

struct Entry {
    rel: String,
    kind: Kind,
    stat: Stat,
}

/// Everything under `dir`. What can't be read is an error: it could be a save.
fn walk(dir: &Path) -> io::Result<Vec<Entry>> {
    let at = |p: &Path, e: io::Error| {
        let shown = crate::fmt::visible(&p.to_string_lossy());
        io::Error::new(e.kind(), format!("{shown}: {e}"))
    };
    let mut out = Vec::new();
    let mut stack = vec![String::new()];
    while let Some(under) = stack.pop() {
        let from = dir.join(&under);
        for e in fs::read_dir(&from).map_err(|e| at(&from, e))? {
            let e = e.map_err(|e| at(&from, e))?;
            let meta = e.metadata().map_err(|err| at(&e.path(), err))?;
            let name = e.file_name();
            let slash = if under.is_empty() { "" } else { "/" };
            let rel = format!("{under}{slash}{}", name.to_string_lossy());
            let kind = match meta.file_type() {
                _ if name.to_str().is_none() => Kind::Odd,
                t if t.is_dir() => Kind::Dir,
                t if t.is_file() || t.is_symlink() => Kind::File,
                _ => Kind::Odd,
            };
            if kind == Kind::Dir {
                stack.push(rel.clone());
            }
            let stat = Stat::of(&meta);
            out.push(Entry { rel, kind, stat });
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

/// The names in a folder by [`key`], as they are spelled there.
struct Names(BTreeMap<String, String>);

impl Names {
    fn of(entries: &[Entry]) -> Names {
        Names(
            entries
                .iter()
                .map(|e| (key(&e.rel), e.rel.clone()))
                .collect(),
        )
    }

    /// `rel` in the spelling of this folder, as far as it has one.
    fn place(&self, rel: &str) -> String {
        let mut at = String::new();
        for part in rel.split('/') {
            let slash = if at.is_empty() { "" } else { "/" };
            let next = format!("{at}{slash}{part}");
            at = self.0.get(&key(&next)).cloned().unwrap_or(next);
        }
        at
    }
}

fn there(p: &Path) -> bool {
    p.symlink_metadata().is_ok()
}

fn is_dir(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.is_dir())
}

/// Whether two files have the same content, or two links the same target.
pub fn same(a: &Path, b: &Path) -> io::Result<bool> {
    let (am, bm) = (a.symlink_metadata()?, b.symlink_metadata()?);
    if am.is_symlink() && bm.is_symlink() {
        return Ok(fs::read_link(a)? == fs::read_link(b)?);
    }
    if !am.is_file() || !bm.is_file() || am.len() != bm.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut x, mut y) = (vec![0; 1 << 17], vec![0; 1 << 17]);
    loop {
        let n = a.read(&mut x)?;
        if n == 0 {
            return Ok(b.read(&mut y)? == 0);
        }
        match b.read_exact(&mut y[..n]) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            other => other?,
        }
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// Locked in Finder, or by the system: a clone would be too, and could be neither renamed
/// nor deleted.
#[cfg(target_os = "macos")]
fn is_locked(m: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt as _;
    const IMMUTABLE_OR_APPEND: u32 = 0x0006_0006;
    m.st_flags() & IMMUTABLE_OR_APPEND != 0
}

/// Copy the file or link `src` to `dst`, which isn't there: a clone where the disk can.
/// The copy is never locked.
fn copy(src: &Path, dst: &Path, clone: bool) -> io::Result<()> {
    let m = src.symlink_metadata()?;
    if !m.is_file() && !m.is_symlink() {
        return Err(io::Error::other("not a regular file"));
    }
    #[cfg(target_os = "macos")]
    if clone && m.is_file() && !is_locked(&m) {
        let flags = rustix::fs::CloneFlags::empty();
        if rustix::fs::fclonefileat(fs::File::open(src)?, rustix::fs::CWD, dst, flags).is_ok() {
            return Ok(());
        }
    }
    let how = if clone { Reflink::Try } else { Reflink::Never };
    materialize::clone_file(src, dst, how).map(|_| ())
}

/// Put what `make` makes at the path it is given to `dst`, which is whole at any time. The
/// game can have anything under any name, so that path is a free one.
fn whole(dst: &Path, make: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let name = |n: u32| dst.with_file_name(format!(".gogo-tmp-{n}"));
    let tmp = (1..).map(name).find(|p| !there(p)).expect("a free name");
    make(&tmp)
        .and_then(|()| fs::rename(&tmp, dst))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
}

/// Copy `src` over `dst`.
fn replace(src: &Path, dst: &Path) -> io::Result<()> {
    whole(dst, |tmp| copy(src, tmp, true)).map_err(|e| {
        let shown = crate::fmt::visible(&src.to_string_lossy());
        io::Error::new(e.kind(), format!("{shown}: {e}"))
    })
}

/// Make the folders `rel` needs under `root`. `false`: a link or a file is in the way,
/// or a folder at `rel` itself.
fn way(root: &Path, rel: &str) -> io::Result<bool> {
    let mut at = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        at.push(part);
        let meta = at.symlink_metadata();
        if parts.peek().is_none() {
            return Ok(!meta.is_ok_and(|m| m.is_dir()));
        }
        match meta {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&at)?,
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// Copy `src` to `aside/<name>/<rel>`, or to `<name>.2` and so on when something else is
/// there or in the way. Where it is now, and whether it wasn't yet.
fn put_aside(src: &Path, aside: &Path, name: &str, rel: &str) -> io::Result<(PathBuf, bool)> {
    fs::create_dir_all(aside)?;
    for n in 1.. {
        let to = match n {
            1 => format!("{name}/{rel}"),
            n => format!("{name}.{n}/{rel}"),
        };
        if !way(aside, &to)? {
            continue;
        }
        let to = aside.join(to);
        if !there(&to) {
            return replace(src, &to).map(|()| (to, true));
        }
        if same(src, &to)? {
            return Ok((to, false));
        }
    }
    unreachable!("a free name")
}

/// Copy what is at `at` aside as what was written over the player's `rel`; a folder goes,
/// so that a link can take its place. How many files that were; `None`: it has something
/// that can't be copied.
fn clear(at: &Path, aside: &Path, rel: &str) -> io::Result<Option<usize>> {
    let m = at.symlink_metadata()?;
    if !m.is_dir() {
        if !m.is_file() && !m.is_symlink() {
            return Ok(None);
        }
        put_aside(at, aside, OVERWRITTEN, rel)?;
        return Ok(Some(1));
    }
    let inside = walk(at)?;
    if inside.iter().any(|e| e.kind == Kind::Odd) {
        return Ok(None);
    }
    let files = || inside.iter().filter(|e| e.kind == Kind::File);
    for e in files() {
        put_aside(
            &at.join(&e.rel),
            aside,
            OVERWRITTEN,
            &format!("{rel}/{}", e.rel),
        )?;
    }
    materialize::remove_tree(at)?;
    Ok(Some(files().count()))
}

impl Record {
    /// What is in `game`, just laid there from `sources`, the later ones over the earlier.
    /// `shipped`: whether a file of theirs is as GOG ships it.
    pub fn of(
        game: &Path,
        sources: &[PathBuf],
        shipped: &dyn Fn(&Path) -> bool,
    ) -> io::Result<Record> {
        let source = |rel: &str| {
            let find = |s: &PathBuf| {
                s.join(rel)
                    .symlink_metadata()
                    .ok()
                    .map(|m| (s.join(rel), m))
            };
            let (path, m) = sources.iter().rev().find_map(find)?;
            let stat = Stat::of(&m);
            Some(((stat.size, stat.mtime), shipped(&path)))
        };
        let laid = walk(game)?
            .into_iter()
            .filter(|e| e.kind == Kind::File)
            .map(|e| {
                let from = source(&e.rel);
                (
                    key(&e.rel),
                    Laid {
                        stat: e.stat,
                        source: from.map(|(stat, _)| stat),
                        shipped: from.is_some_and(|(_, shipped)| shipped),
                    },
                )
            })
            .collect();
        Ok(Record {
            schema: SCHEMA,
            laid,
            ..Record::default()
        })
    }

    /// Add what GOG's support installer wrote in `game`, now that `put` is done: when it
    /// `ran` everything new that isn't the player's, else what an earlier run had written.
    pub fn add_support(&mut self, game: &Path, ran: bool, put: &Put) -> io::Result<()> {
        let new = self.new_in(game, put)?;
        let its = new
            .into_iter()
            .filter(|(k, _)| ran || put.brought.contains(k));
        self.support.extend(its);
        Ok(())
    }

    /// The files of `game` that were neither laid nor are among the player's.
    fn new_in(&self, game: &Path, put: &Put) -> io::Result<Vec<(String, Stat)>> {
        Ok(walk(game)?
            .into_iter()
            .filter(|e| e.kind == Kind::File)
            .map(|e| (key(&e.rel), e.stat))
            .filter(|(k, stat)| {
                !OWN.contains(&k.as_str()) && !put.theirs.contains(k) && !self.is_laid(k, stat)
            })
            .collect())
    }

    /// Whether the file at `key` is as the build laid it.
    fn is_laid(&self, key: &str, now: &Stat) -> bool {
        (self.laid.get(key)).is_some_and(|l| l.stat.untouched(now, false))
    }

    /// Write it into `game`, and its checksum to `seals`, out of the game's reach: only a
    /// record gogo wrote is believed. One too large to be read again isn't written.
    pub fn write(&self, game: &Path, seals: &Path) -> io::Result<()> {
        let path = game.join(RECORD);
        let text = serde_json::to_string(self).map_err(io::Error::other)?;
        if text.len() as u64 > MAX_RECORD {
            return match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let mut known = read_seals(seals);
        known.push(seal(text.as_bytes()));
        let old = known.len().saturating_sub(SEALS);
        let list = known[old..].join("\n");
        launch::write_atomic(seals, &list).map_err(io::Error::other)?;
        whole(&path, |tmp| fs::write(tmp, &text))
    }

    /// The record in `game`, if gogo wrote it.
    fn read(game: &Path, seals: &Path) -> Option<Record> {
        let raw = guarded::read_up_to(&game.join(RECORD), MAX_RECORD).ok()?;
        if !read_seals(seals).contains(&seal(&raw)) {
            return None;
        }
        let record: Record = serde_json::from_slice(&raw).ok()?;
        (record.schema == SCHEMA).then_some(record)
    }
}

fn seal(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

fn read_seals(path: &Path) -> Vec<String> {
    let raw = guarded::read(path).unwrap_or_default();
    let text = String::from_utf8_lossy(&raw);
    text.lines().map(str::to_string).collect()
}

/// A game's old files.
pub struct Old<'a> {
    pub dir: &'a Path,
    /// Where the checksums of its records are.
    pub seals: &'a Path,
    /// When the build was done, for a game without a record.
    pub built: Option<Time>,
    /// Whether this file, or link (`true`), is never made active: it is at a place gogo
    /// writes itself, or would change which program starts.
    pub placed: &'a dyn Fn(&str, bool) -> bool,
}

/// Files of the old game that wait until the support installer has run in the new one, as
/// paths in the old one. A journal can hold them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Later {
    /// [`put_back`] isn't done.
    pub open: bool,
    /// The player's, in the new game already: what the installer does to them is undone.
    kept: Vec<String>,
    /// The player's links. The installer would write through them.
    links: Vec<String>,
    /// An earlier support installer's: brought over if this one writes none.
    late: Vec<String>,
    /// The same, but made from another shipped file: put aside then.
    stale: Vec<String>,
    /// An earlier installer's or the player's: brought over if this one writes none, else
    /// put aside.
    either: Vec<String>,
}

impl Later {
    fn lists(&self) -> [&Vec<String>; 5] {
        [
            &self.kept,
            &self.links,
            &self.late,
            &self.stale,
            &self.either,
        ]
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.lists().into_iter().flatten()
    }

    /// Whether every name stays in the game's folder.
    pub fn check(&self) -> bool {
        self.names().all(|rel| plain(rel))
    }
}

/// What to do with the old files that aren't simply the build's, as paths in the old folder.
#[derive(Debug, Default)]
struct Plan {
    /// `kept` is still to be copied.
    later: Later,
    /// Theirs, but the new build's version is used.
    changed: Vec<String>,
    /// Nobody can tell.
    unsure: Vec<String>,
    /// Can't be copied.
    odd: Vec<String>,
    seen: Look,
}

/// Tell the files of `old` apart; `record` is the one of the files in `new`.
fn compare(old: &Old<'_>, new: &Path, record: &Record) -> io::Result<Plan> {
    let files = walk(old.dir)?;
    let names = Names::of(&walk(new)?);
    let known = Record::read(old.dir, old.seals);
    // GOG's own info files, which nothing rewrites, vouch for the change times.
    let mut infos = files.iter().filter(|e| is_info(&key(&e.rel))).peekable();
    let vouched = match &known {
        Some(r) => infos.any(|e| {
            let laid = r.laid.get(&key(&e.rel));
            laid.is_some_and(|l| l.stat.ctime == e.stat.ctime)
        }),
        None => infos.peek().is_some() && infos.all(|e| Some(e.stat.ctime) <= old.built),
    };
    let mut plan = Plan {
        seen: Look::of(&files),
        ..Plan::default()
    };
    // On a disk that tells case apart two can have one name for the game.
    let mut taken = BTreeSet::new();
    for e in files {
        let k = key(&e.rel);
        if e.kind == Kind::Dir || OWN.contains(&k.as_str()) {
            continue;
        }
        if e.kind == Kind::Odd {
            plan.odd.push(e.rel);
            continue;
        }
        let laid = known.as_ref().and_then(|r| r.laid.get(&k));
        let at_new = names.0.get(&k).map(|n| new.join(n));
        if let Some(l) = laid.filter(|l| l.stat.untouched(&e.stat, !vouched)) {
            // Else it can be a save that was in the folder the game was built from.
            let known = l.shipped
                || match &at_new {
                    Some(p) => same(&old.dir.join(&e.rel), p)?,
                    None => false,
                };
            if !known {
                plan.unsure.push(e.rel);
            }
            continue;
        }
        let source = laid.and_then(|l| l.source);
        let same_original =
            source.is_some() && source == record.laid.get(&k).and_then(|l| l.source);
        let fits = at_new.is_none() || same_original;
        let is = |list: fn(&Record) -> &BTreeMap<String, Stat>| {
            let stat = known.as_ref().and_then(|r| list(r).get(&k));
            stat.is_some_and(|s| s.untouched(&e.stat, !vouched))
        };
        let later = &mut plan.later;
        let to = if is(|r| &r.support) {
            if fits {
                &mut later.late
            } else {
                &mut later.stale
            }
        } else {
            if let Some(p) = &at_new
                && same(&old.dir.join(&e.rel), p)?
            {
                continue;
            }
            let theirs = known.is_some() || (vouched && Some(e.stat.ctime) > old.built);
            if !theirs {
                &mut plan.unsure
            } else if !fits || (old.placed)(&e.rel, e.stat.link) || !taken.insert(k.clone()) {
                &mut plan.changed
            } else if e.stat.link {
                &mut later.links
            } else if is(|r| &r.either) {
                &mut later.either
            } else {
                &mut later.kept
            }
        };
        to.push(e.rel);
    }
    Ok(plan)
}

/// What [`carry_over`] did.
#[derive(Debug, Default)]
pub struct Carried {
    /// For [`put_back`].
    pub later: Later,
    /// How many were put aside, and their size: those the new build has its version of, and
    /// those gogo can't tell about.
    pub changed: (usize, u64),
    pub unsure: (usize, u64),
    /// Not copied at all: pipes and the like.
    pub odd: Vec<String>,
    /// The old game, before anything was copied from it.
    pub seen: Look,
}

/// Bring the game's and the player's files from `old` into `new`, which `record` is of and
/// no game has run from yet. The others that aren't the build's are copied to `aside`.
pub fn carry_over(old: &Old<'_>, new: &Path, record: &Record, aside: &Path) -> io::Result<Carried> {
    let mut plan = compare(old, new, record)?;
    let names = Names::of(&walk(new)?);
    let keep = std::mem::take(&mut plan.later.kept);
    let mut out = Carried {
        later: plan.later,
        odd: plan.odd,
        seen: plan.seen,
        ..Carried::default()
    };
    out.later.open = true;
    let mut changed = plan.changed;
    for rel in keep {
        let to = names.place(&rel);
        if way(new, &to)? {
            replace(&old.dir.join(&rel), &new.join(to))?;
            out.later.kept.push(rel);
        } else {
            changed.push(rel);
        }
    }
    for (list, name, sum) in [
        (changed, CHANGED, &mut out.changed),
        (plan.unsure, UNSURE, &mut out.unsure),
    ] {
        for rel in list {
            let from = old.dir.join(&rel);
            put_aside(&from, aside, name, &rel)?;
            *sum = (sum.0 + 1, sum.1 + from.symlink_metadata()?.len());
        }
    }
    Ok(out)
}

/// The folder in the one put aside for the player's versions of files the game has its own of.
const CHANGED: &str = "game";
/// For those gogo can't tell about.
const UNSURE: &str = "unsure";
/// And for what was written over the player's files while the support installer ran.
const OVERWRITTEN: &str = "overwritten";

/// What [`put_back`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Put {
    /// The player's files in the game, by [`key`].
    theirs: BTreeSet<String>,
    /// An earlier support installer's that were brought over.
    brought: BTreeSet<String>,
    /// This run's own copies in the game, the player's and the installer's, as they were
    /// when their content was the old file's.
    ours: BTreeMap<String, Stat>,
    /// How many files were put aside that had taken the place of the player's.
    pub overwritten: usize,
    /// How many old ones were put aside, as something else is in their place.
    pub old: usize,
}

impl Put {
    pub fn kept(&self) -> usize {
        self.theirs.len()
    }
}

/// Once the support installer ran in `game`, whose files `record` knows as they were laid:
/// do what [`Later`] says with the files of `old`. `played`: after a stop, so `game` may
/// have newer saves. Then nothing there is replaced but what is as it was laid; the old
/// version goes aside instead.
pub fn put_back(
    old: &Path,
    game: &Path,
    later: &Later,
    record: Option<&Record>,
    aside: &Path,
    played: bool,
) -> io::Result<Put> {
    let names = Names::of(&walk(game)?);
    let mut put = Put::default();
    let [kept, links, late, stale, either] = later.lists();
    for (list, rels) in [kept, links, late, stale, either].into_iter().enumerate() {
        for rel in rels {
            let from = old.join(rel);
            // The names can come from a journal.
            if !plain(rel) || !is_dir(old) || symlinked_parent(old, rel).is_some() || !there(&from)
            {
                continue;
            }
            let (to, k) = (names.place(rel), key(rel));
            let at = game.join(&to);
            let reached = symlinked_parent(game, &to).is_none();
            let now = at.symlink_metadata().ok().filter(|_| reached);
            let laid = |m| record.is_some_and(|r| r.is_laid(&k, &Stat::of(m)));
            // Something is there that didn't come with the build.
            let written = now.as_ref().is_some_and(|m| !laid(m));
            let folder = now.as_ref().is_some_and(|m| m.is_dir());
            if let Some(now) = now.as_ref().filter(|_| !folder)
                && same(&from, &at)?
            {
                put.ours.insert(k.clone(), Stat::of(now));
                if list < 2 {
                    put.theirs.insert(k);
                }
                continue;
            }
            let goes = match list {
                0 => !(played && written) && !folder,
                1 => !(played && written),
                2 if written && !folder && record.is_some() => continue,
                3 if written && record.is_some() => continue,
                3 => false,
                _ => !written,
            };
            // A folder is only cleared away for a link.
            let free = goes && (folder || way(game, &to)?);
            let cleared = match free && written {
                true => clear(&at, aside, rel)?,
                false => free.then_some(0),
            };
            let Some(cleared) = cleared else {
                put_aside(&from, aside, CHANGED, rel)?;
                put.old += 1;
                continue;
            };
            put.overwritten += usize::from(cleared > 0);
            replace(&from, &at)?;
            if let Some(now) = state(&at)
                && same(&from, &at)?
            {
                put.ours.insert(k.clone(), now);
            }
            match list {
                2 => put.brought.insert(k),
                _ => put.theirs.insert(k),
            };
        }
    }
    Ok(put)
}

/// [`put_back`] after a stop, for the next rebuild to go on from `game`. Who wrote what is
/// new there, the installer or the player, can't be told any more, and is recorded so. What
/// is at the name of a file brought along stays the player's.
pub fn recover(
    old: &Path,
    game: &Path,
    later: &Later,
    aside: &Path,
    seals: &Path,
) -> io::Result<()> {
    if !later.open {
        return Ok(());
    }
    let mut record = Record::read(game, seals);
    let mut put = put_back(old, game, later, record.as_ref(), aside, true)?;
    put.theirs.extend(later.kept.iter().map(|rel| key(rel)));
    if let Some(record) = &mut record {
        record.either = record.new_in(game, &put)?.into_iter().collect();
        record.write(game, seals)?;
    }
    Ok(())
}

/// Every file and link in a folder as it was when gogo looked, by its path there.
#[derive(Debug, Default)]
pub struct Look(BTreeMap<String, Stat>);

impl Look {
    pub fn at(dir: &Path) -> io::Result<Look> {
        Ok(Look::of(&walk(dir)?))
    }

    fn of(entries: &[Entry]) -> Look {
        let files = entries.iter().filter(|e| e.kind == Kind::File);
        Look(files.map(|e| (e.rel.clone(), e.stat.clone())).collect())
    }
}

/// What a rebuild that worked knows, to save what changed in the old game meanwhile.
pub struct Late<'a> {
    /// The old game when it was compared.
    pub old: &'a Look,
    /// The new one, with everything brought into it: whether a file was there.
    pub new: &'a Look,
    pub record: &'a Record,
    pub put: &'a Put,
    pub aside: &'a Path,
    /// As in [`Old`].
    pub placed: &'a dyn Fn(&str, bool) -> bool,
    /// Whether the new game runs: then nothing in it is replaced.
    pub runs: &'a dyn Fn() -> bool,
}

/// A file that needn't be kept.
#[derive(Debug)]
struct Spare {
    rel: String,
    stat: Stat,
    /// Why, unless it came with the build: this file has the same content.
    copy: Option<(PathBuf, Stat)>,
}

/// What [`empty`] may delete.
#[derive(Debug, Default)]
pub struct Surplus {
    spare: Vec<Spare>,
    /// Changed in the old game since the comparison, and brought along.
    pub brought: usize,
    /// Put aside just now.
    pub aside: usize,
    /// Neither, though they should have been, and why: `dir` has the only copy.
    pub failed: Vec<(String, String)>,
}

fn state(p: &Path) -> Option<Stat> {
    p.symlink_metadata().ok().map(|m| Stat::of(&m))
}

/// `copy` as what the file `src` can be deleted for: the same content, safe on the disk
/// once its folders are too.
fn proof(src: &Path, copy: PathBuf) -> io::Result<Option<(PathBuf, Stat)>> {
    // Before the comparison: a later change shows.
    let Some(stat) = state(&copy) else {
        return Ok(None);
    };
    if !same(src, &copy)? {
        return Ok(None);
    }
    if !stat.link {
        fs::File::open(&copy)?.sync_all()?;
    }
    Ok(Some((copy, stat)))
}

/// Find the files of `dir`, an earlier version of `game`, that needn't be kept: they came
/// with its build, or are in `game`, or, with `late`, are brought there or put aside now.
/// Nothing is deleted yet. `None`: gogo has no record of what came with that build.
pub fn surplus(
    dir: &Path,
    seals: &Path,
    game: &Path,
    late: Option<&Late<'_>>,
) -> io::Result<Option<Surplus>> {
    let Some(known) = Record::read(dir, seals) else {
        return Ok(None);
    };
    let mut files = walk(dir)?;
    files.retain(|e| e.kind == Kind::File && !OWN.contains(&e.rel.as_str()));
    let names = Names::of(&walk(game)?);
    let mut twins = BTreeMap::new();
    for e in &files {
        *twins.entry(key(&e.rel)).or_insert(0) += 1;
    }
    let there: BTreeSet<String> = late
        .iter()
        .flat_map(|l| l.new.0.keys().map(|rel| key(rel)))
        .collect();
    let late = late.map(|l| (l, &there));
    let mut out = Surplus::default();
    for e in files {
        let alone = twins[&key(&e.rel)] == 1;
        match spare(dir, &e, &known, (game, &names), late, alone, &mut out) {
            Ok(Some(copy)) => out.spare.push(Spare {
                rel: e.rel,
                stat: e.stat,
                copy,
            }),
            Ok(None) => {}
            Err(why) => out.failed.push((e.rel, why.to_string())),
        }
    }
    // The folders the copies are in can be new, up to the one for all games put aside.
    let top = late.and_then(|(l, _)| l.aside.ancestors().nth(3));
    let mut dirs = BTreeSet::new();
    for (copy, _) in out.spare.iter().filter_map(|s| s.copy.as_ref()) {
        let inside = |d: &&Path| d.starts_with(game) || top.is_some_and(|t| d.starts_with(t));
        dirs.extend(copy.ancestors().skip(1).take_while(inside));
    }
    let sync = |dir: &Path| fs::File::open(dir)?.sync_all();
    if dirs.iter().any(|dir| sync(dir).is_err()) {
        out.spare.retain(|s| s.copy.is_none());
    }
    Ok(Some(out))
}

/// A copy that was just made must be the file's.
fn settled(copy: Option<(PathBuf, Stat)>) -> io::Result<Option<Option<(PathBuf, Stat)>>> {
    let changed = || io::Error::other("it changed while it was copied");
    copy.map(|c| Some(Some(c))).ok_or_else(changed)
}

/// Whether the file `e` of `dir` needn't be kept, and which copy it is that says so. With
/// `late` come the names in the new game as [`key`] makes them.
#[allow(clippy::type_complexity)]
fn spare(
    dir: &Path,
    e: &Entry,
    known: &Record,
    (game, names): (&Path, &Names),
    late: Option<(&Late<'_>, &BTreeSet<String>)>,
    alone: bool,
    out: &mut Surplus,
) -> io::Result<Option<Option<(PathBuf, Stat)>>> {
    let (from, k, to) = (dir.join(&e.rel), key(&e.rel), names.place(&e.rel));
    let laid = known.laid.get(&k);
    let untouched = known.is_laid(&k, &e.stat);
    if untouched && laid.is_some_and(|l| l.shipped) {
        return Ok(Some(None));
    }
    let at = game.join(&to);
    let reached = symlinked_parent(game, &to).is_none();
    if reached && let Some(copy) = proof(&from, at.clone())? {
        return Ok(Some(Some(copy)));
    }
    // The installer's, as far as gogo knows, but a save made while it ran is recorded so
    // too. And in a folder that was copied, nothing tells what came with the build.
    let built = laid.map(|l| &l.stat).filter(|_| !untouched);
    let recorded = [built, known.support.get(&k), known.either.get(&k)];
    if recorded
        .iter()
        .flatten()
        .any(|s| s.untouched(&e.stat, true))
    {
        return Ok(None);
    }
    let Some((late, there)) = late else {
        return Ok(None);
    };
    let now = state(&at);
    let source = |r: &Record| r.laid.get(&k).and_then(|l| l.source);
    let free = match &now {
        // One that was there and is gone was deleted since.
        None => !there.contains(&k) && !late.record.laid.contains_key(&k),
        // Only what this build put there: anything else can be a newer save.
        Some(now) => {
            let same_original = source(known).is_some() && source(known) == source(late.record);
            let ours = late.put.ours.get(&k) == Some(now);
            reached && (ours || (same_original && late.record.is_laid(&k, now)))
        }
    };
    let changed = late.old.0.get(&e.rel) != Some(&e.stat);
    if changed && alone && free && !(late.placed)(&e.rel, e.stat.link) && way(game, &to)? {
        let brought = whole(&at, |tmp| {
            copy(&from, tmp, true)?;
            match !(now.is_some() && (late.runs)()) && state(&at) == now {
                true => Ok(()),
                false => Err(io::Error::other("in use, or changed meanwhile")),
            }
        });
        if brought.is_ok() {
            out.brought += 1;
            return settled(proof(&from, at)?);
        }
    }
    // What the build was made from, unchanged, is there already.
    let name = if untouched { UNSURE } else { CHANGED };
    let (copy, new) = put_aside(&from, late.aside, name, &e.rel)?;
    out.aside += usize::from(new);
    settled(proof(&from, copy)?)
}

/// Delete from `dir` what `surplus` found, if neither it nor the copy it has elsewhere
/// changed since, then the folders that are empty, and `dir` itself when nothing is left.
/// How many files were deleted. `before` is told each name first.
pub fn empty(dir: &Path, surplus: &Surplus, mut before: impl FnMut(&str)) -> usize {
    let mut deleted = 0;
    for Spare { rel, stat, copy } in &surplus.spare {
        before(rel);
        let path = dir.join(rel);
        let safe = symlinked_parent(dir, rel).is_none()
            && (copy.as_ref()).is_none_or(|(copy, stat)| state(copy).as_ref() == Some(stat))
            && state(&path).as_ref() == Some(stat);
        deleted += usize::from(safe && fs::remove_file(path).is_ok());
    }
    let left = walk(dir).unwrap_or_default();
    // Each refuses unless it is empty.
    for e in left.iter().rev().filter(|e| e.kind == Kind::Dir) {
        let _ = fs::remove_dir(dir.join(&e.rel));
    }
    let mut files = left.iter().filter(|e| e.kind != Kind::Dir);
    if files.all(|e| e.kind == Kind::File && OWN.contains(&e.rel.as_str())) {
        for own in OWN {
            let _ = fs::remove_file(dir.join(own));
        }
    }
    let _ = fs::remove_dir(dir);
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game's old folder, the depot copy the new one comes from, and the new one.
    struct Rig {
        tmp: tempfile::TempDir,
        record: Record,
    }

    impl Rig {
        fn new(old: &[(&str, &str)], new: &[(&str, &str)]) -> Rig {
            let tmp = tempfile::tempdir().unwrap();
            let r = Rig {
                tmp,
                record: Record::default(),
            };
            for (dir, files) in [("old", old), ("new", new), ("depot", new)] {
                fs::create_dir(r.at(dir)).unwrap();
                for (rel, text) in [("goggame-1.info", "{}")].iter().chain(files) {
                    r.put(&format!("{dir}/{rel}"), text);
                }
            }
            r
        }

        fn at(&self, rel: &str) -> PathBuf {
            self.tmp.path().join(rel)
        }

        fn put(&self, rel: &str, text: &str) {
            fs::create_dir_all(self.at(rel).parent().unwrap()).unwrap();
            fs::write(self.at(rel), text).unwrap();
        }

        fn link(&self, target: &str, rel: &str) {
            std::os::unix::fs::symlink(target, self.at(rel)).unwrap();
        }

        /// Record the old folder, as its build did.
        fn recorded(self) -> Rig {
            let record = Record::of(&self.at("old"), &[self.at("old")], &|_| true).unwrap();
            record.write(&self.at("old"), &self.at("seals")).unwrap();
            self
        }

        /// Carried over, and put back with no support installer in between.
        fn carry(&mut self) -> (Carried, Vec<String>) {
            self.record = Record::of(&self.at("new"), &[self.at("depot")], &|_| true).unwrap();
            let old = Old {
                dir: &self.at("old"),
                seals: &self.at("seals"),
                built: None,
                placed: &|_, _| false,
            };
            let done = carry_over(&old, &self.at("new"), &self.record, &self.at("aside"));
            let done = done.unwrap();
            let put = self.put_back(&done.later, false);
            (done, put.theirs.into_iter().collect())
        }

        fn put_back(&self, later: &Later, played: bool) -> Put {
            let (old, new, record) = (self.at("old"), self.at("new"), Some(&self.record));
            put_back(&old, &new, later, record, &self.at("aside"), played).unwrap()
        }

        fn read(&self, rel: &str) -> Option<String> {
            fs::read_to_string(self.at(rel)).ok()
        }
    }

    /// What the record's file is to a gogo from before it: a file the build laid that GOG
    /// didn't ship. Here under a name this gogo doesn't know either.
    #[test]
    fn a_later_gogos_own_file_is_neither_lost_nor_carried() {
        let mut r = Rig::new(&[("a.dat", "1")], &[("a.dat", "1")]);
        r.put("old/.gogo-later.toml", "old");
        let record = Record::of(&r.at("old"), &[r.at("depot")], &|_| true).unwrap();
        record.write(&r.at("old"), &r.at("seals")).unwrap();
        r.put("old/one.sav", "mine");
        assert_eq!(r.carry().1, ["one.sav"]);
        assert_eq!(r.read("new/one.sav").as_deref(), Some("mine"));
        assert_eq!(r.read("new/.gogo-later.toml"), None);
        let aside = r.read("aside/unsure/.gogo-later.toml");
        assert_eq!(aside.as_deref(), Some("old"));
    }

    #[test]
    fn gogos_own_records_are_not_carried() {
        let mut r = Rig::new(&[], &[]);
        r.put("new/.gogo-content.toml", "new");
        // Of a game without a list of its files, where nobody can tell whose one is.
        r.put("old/.gogo-content.toml", "old");
        r.put("old/one.sav", "mine");
        r.carry();
        assert_eq!(r.read("new/.gogo-content.toml").as_deref(), Some("new"));
        assert_eq!(r.read("aside/unsure/one.sav").as_deref(), Some("mine"));
        assert!(!there(&r.at("aside/unsure/.gogo-content.toml")));
    }

    #[test]
    fn the_same_size_and_time_do_not_hide_a_change() {
        let mut r = Rig::new(&[("a.sav", "one"), ("b.sav", "one")], &[]).recorded();
        let time = fs::metadata(r.at("old/a.sav")).unwrap().modified().unwrap();
        r.put("old/a.sav", "two");
        let file = fs::File::options().append(true).open(r.at("old/a.sav"));
        file.unwrap().set_modified(time).unwrap();
        assert_eq!(r.carry().1, ["a.sav"]);
        assert_eq!(r.read("new/a.sav").as_deref(), Some("two"));
        // Copied to another disk every change time is new, GOG's own file's too.
        let copied = r.at("copied");
        materialize::materialize_tree(&r.at("old"), &copied, Reflink::Never).unwrap();
        let meta = fs::metadata(r.at("old/b.sav")).unwrap();
        let file = fs::File::options().append(true).open(copied.join("b.sav"));
        file.unwrap()
            .set_modified(meta.modified().unwrap())
            .unwrap();
        fs::remove_dir_all(r.at("old")).unwrap();
        fs::rename(&copied, r.at("old")).unwrap();
        assert!(!r.carry().1.contains(&"b.sav".to_string()));
    }

    #[test]
    fn links_are_carried_and_never_followed() {
        let old = [("in/mod.pak", "mod"), ("shipped", "v1")];
        let mut r = Rig::new(&old, &[("taken", "v2")]).recorded();
        r.put("away/file", "not the game's");
        r.put("old/in/mod.pak", "my mod");
        r.link("../away", "old/dir");
        r.link("../away/file", "old/taken");
        // The new build has a link where the old one had a folder.
        r.link("../away", "new/in");
        let (_, kept) = r.carry();
        assert_eq!(kept, ["dir"]);
        assert_eq!(
            fs::read_link(r.at("new/dir")).unwrap(),
            Path::new("../away")
        );
        assert_eq!(r.read("new/taken").as_deref(), Some("v2"));
        assert!(r.at("aside/game/taken").is_symlink());
        assert_eq!(r.read("aside/game/in/mod.pak").as_deref(), Some("my mod"));
        assert_eq!(fs::read_dir(r.at("away")).unwrap().count(), 1);
        // Nor when the names come from a journal, or the folder is a link by now.
        r.link("../away", "old/late");
        let names = ["late/file", "x/../../away/file"]
            .map(String::from)
            .to_vec();
        for list in ["kept", "links", "late", "stale", "either"] {
            let later = serde_json::json!({ list: names });
            let later: Later = serde_json::from_value(later).unwrap();
            assert!(!later.check());
            assert_eq!(r.put_back(&later, false), Put::default(), "{list}");
        }
        assert!(!r.at("new/late").exists() && !r.at("new/x").exists());
        assert_eq!(fs::read_dir(r.at("away")).unwrap().count(), 1);
    }

    #[test]
    fn names_are_compared_as_the_game_does() {
        let new = [("Data/caf\u{e9}.ini", "v2"), ("Data/x", "x")];
        let mut r = Rig::new(&[("DATA/CAFE\u{301}.ini", "v1")], &new).recorded();
        r.put("old/DATA/CAFE\u{301}.ini", "mine");
        r.put("old/DATA/Slot.sav", "mine");
        let (done, kept) = r.carry();
        assert_eq!(kept, ["data/slot.sav"]);
        assert_eq!(done.changed.0, 1);
        let dirs = fs::read_dir(r.at("new")).unwrap();
        assert_eq!(dirs.flatten().filter(|e| e.path().is_dir()).count(), 1);
        assert_eq!(r.read("new/Data/Slot.sav").as_deref(), Some("mine"));
        assert_eq!(r.read("new/Data/caf\u{e9}.ini").as_deref(), Some("v2"));
    }

    #[test]
    fn a_folder_or_a_pipe_in_the_way_is_no_error() {
        let mut r = Rig::new(&[], &[("saves/readme", "x")]).recorded();
        r.put("old/saves", "a file");
        r.put("old/readme/one", "mine");
        r.put("new/readme", "a file");
        let made = std::process::Command::new("mkfifo")
            .arg(r.at("old/pipe"))
            .status();
        assert!(made.unwrap().success());
        let (done, kept) = r.carry();
        assert!(kept.is_empty());
        assert_eq!(done.odd, ["pipe"]);
        assert_eq!(r.read("aside/game/saves").as_deref(), Some("a file"));
        assert_eq!(r.read("aside/game/readme/one").as_deref(), Some("mine"));
    }

    #[test]
    fn a_copy_is_the_same_with_and_without_a_clone() {
        use std::os::unix::fs::PermissionsExt as _;
        let r = Rig::new(&[("a", "text")], &[]);
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let file = fs::File::options().append(true).open(r.at("old/a"));
        file.unwrap().set_modified(time).unwrap();
        fs::set_permissions(r.at("old/a"), fs::Permissions::from_mode(0o640)).unwrap();
        for clone in [true, false] {
            let to = r.at(&format!("copy-{clone}"));
            copy(&r.at("old/a"), &to, clone).unwrap();
            let m = fs::metadata(&to).unwrap();
            assert!(same(&r.at("old/a"), &to).unwrap());
            assert_eq!(m.modified().unwrap(), time);
            assert_eq!(m.permissions().mode() & 0o777, 0o640);
            assert!(copy(&r.at("old/a"), &to, clone).is_err());
        }
    }

    #[test]
    fn what_is_put_aside_never_replaces_or_follows_anything() {
        let r = Rig::new(&[("a", "text"), ("b", "other")], &[]);
        for from in ["old/a", "old/b", "old/a"] {
            put_aside(&r.at(from), &r.at("aside"), "x", "in/a").unwrap();
        }
        assert_eq!(r.read("aside/x/in/a").as_deref(), Some("text"));
        assert_eq!(r.read("aside/x.2/in/a").as_deref(), Some("other"));
        assert!(!r.at("aside/x.3").exists());
        // A link put aside earlier, where another disk has a folder of that name.
        fs::create_dir(r.at("away")).unwrap();
        r.link("../../away", "aside/x/dir");
        put_aside(&r.at("old/a"), &r.at("aside"), "x", "dir/a").unwrap();
        assert_eq!(fs::read_dir(r.at("away")).unwrap().count(), 0);
        assert_eq!(r.read("aside/x.2/dir/a").as_deref(), Some("text"));
    }

    /// Only on a disk that tells case apart, as most are on Linux.
    #[test]
    fn two_names_that_are_one_for_the_game_are_both_kept_somewhere() {
        let mut r = Rig::new(&[("a.sav", "v1")], &[("a.sav", "v1")]).recorded();
        if r.at("old/A.SAV").exists() {
            return;
        }
        // The new build has the same original.
        fs::remove_dir_all(r.at("depot")).unwrap();
        std::os::unix::fs::symlink(r.at("old"), r.at("depot")).unwrap();
        let source = fs::metadata(r.at("old/a.sav")).unwrap();
        let time = source.modified().unwrap();
        r.record = Record::of(&r.at("new"), &[r.at("old")], &|_| true).unwrap();
        r.put("old/a.sav", "lower");
        r.put("old/A.sav", "upper");
        fs::remove_file(r.at("depot")).unwrap();
        r.put("depot/a.sav", "v1");
        let file = fs::File::options().append(true).open(r.at("depot/a.sav"));
        file.unwrap().set_modified(time).unwrap();
        r.carry();
        assert_eq!(r.read("new/a.sav").as_deref(), Some("upper"));
        assert_eq!(r.read("aside/game/a.sav").as_deref(), Some("lower"));
    }

    #[test]
    fn a_link_takes_the_place_of_any_folder() {
        let r = Rig::new(&[], &[("Saves/x/one", "default")]);
        fs::create_dir(r.at("new/Empty")).unwrap();
        let links = ["Saves", "Empty"].map(String::from).to_vec();
        for rel in &links {
            r.link("../away", &format!("old/{rel}"));
        }
        let later = Later {
            links,
            ..Later::default()
        };
        let put = r.put_back(&later, false);
        assert!(r.at("new/Saves").is_symlink() && r.at("new/Empty").is_symlink());
        // Nothing of the empty one was put aside.
        assert_eq!((put.kept(), put.overwritten, put.old), (2, 1, 0));
        let aside = r.read("aside/overwritten/Saves/x/one");
        assert_eq!(aside.as_deref(), Some("default"));
    }

    /// A rebuild that is done, and what it knew at its end.
    struct Done {
        r: Rig,
        seen: Look,
        put: Put,
        settled: Look,
    }

    impl Done {
        fn of(mut r: Rig) -> Done {
            r.record = Record::of(&r.at("new"), &[r.at("depot")], &|_| true).unwrap();
            let old = Old {
                dir: &r.at("old"),
                seals: &r.at("seals"),
                built: None,
                placed: &|_, _| false,
            };
            let done = carry_over(&old, &r.at("new"), &r.record, &r.at("aside")).unwrap();
            let put = r.put_back(&done.later, false);
            let settled = Look::at(&r.at("new")).unwrap();
            Done {
                seen: done.seen,
                put,
                settled,
                r,
            }
        }

        fn surplus(&self) -> Surplus {
            self.surplus_while(&|| false)
        }

        fn surplus_while(&self, runs: &dyn Fn() -> bool) -> Surplus {
            let r = &self.r;
            let late = Late {
                old: &self.seen,
                new: &self.settled,
                record: &r.record,
                put: &self.put,
                aside: &r.at("aside"),
                placed: &|rel, _| rel == "barred",
                runs,
            };
            let found = surplus(&r.at("old"), &r.at("seals"), &r.at("new"), Some(&late));
            found.unwrap().unwrap()
        }

        /// What is left in the old folder after it was cleaned.
        fn left(&self) -> Vec<String> {
            empty(&self.r.at("old"), &self.surplus(), |_| {});
            let left = walk(&self.r.at("old")).unwrap_or_default();
            left.into_iter().map(|e| e.rel).collect()
        }
    }

    #[test]
    fn an_old_game_goes_when_everything_in_it_is_safe() {
        let old = [("ship", "v1"), ("in/gone", "v1"), ("set.ini", "v1")];
        let r = Rig::new(&old, &[("ship", "v2"), ("set.ini", "v2")]).recorded();
        r.put("old/set.ini", "mine");
        r.put("old/in/a.sav", "mine");
        fs::create_dir(r.at("old/empty")).unwrap();
        r.link("../away", "old/link");
        r.put("away/file", "not the game's");
        let done = Done::of(r);
        assert_eq!(done.left(), [""; 0]);
        assert!(!there(&done.r.at("old")));
        assert_eq!(done.r.read("new/in/a.sav").as_deref(), Some("mine"));
        assert_eq!(done.r.read("aside/game/set.ini").as_deref(), Some("mine"));
        assert_eq!(done.r.read("away/file").as_deref(), Some("not the game's"));
    }

    #[test]
    fn late_changes_never_replace_what_changed_in_the_new_game() {
        let names = ["free", "again", "both", "deleted", "barred", "taken", "Low"];
        let r = Rig::new(&[], &[("dir", "a file")]).recorded();
        r.put("old/dir/unchanged", "early");
        for name in ["again", "both", "deleted"] {
            r.put(&format!("old/{name}"), "early");
        }
        let done = Done::of(r);
        let r = &done.r;
        for name in names {
            r.put(&format!("old/{name}"), "late save");
        }
        r.put("new/both", "played");
        r.put("new/taken", "played");
        fs::remove_file(r.at("new/deleted")).unwrap();
        // What was put aside for want of a place isn't late.
        fs::remove_file(r.at("new/dir")).unwrap();
        let found = done.surplus();
        assert_eq!((found.brought, found.aside), (3, 4));
        for (name, new, aside) in [
            ("free", Some("late save"), None),
            ("again", Some("late save"), None),
            ("Low", Some("late save"), None),
            ("both", Some("played"), Some("late save")),
            ("taken", Some("played"), Some("late save")),
            ("deleted", None, Some("late save")),
            ("barred", None, Some("late save")),
        ] {
            assert_eq!(r.read(&format!("new/{name}")).as_deref(), new, "{name}");
            let put = r.read(&format!("aside/game/{name}"));
            assert_eq!(put.as_deref(), aside, "{name}");
        }
        assert!(!there(&r.at("new/dir/unchanged")));
        assert_eq!(done.left(), [""; 0]);
    }

    #[test]
    fn what_changes_before_its_deletion_stays() {
        let r = Rig::new(&[("ship", "v1")], &[]).recorded();
        for name in ["a.sav", "b.sav", "c.sav", "dir/d.sav"] {
            r.put(&format!("old/{name}"), "mine");
        }
        let done = Done::of(r);
        let (r, found) = (&done.r, done.surplus());
        empty(&r.at("old"), &found, |rel| match rel {
            "a.sav" => r.put("old/a.sav", "even newer"),
            // The copy it relies on.
            "b.sav" => r.put("new/b.sav", "played"),
            "c.sav" => fs::remove_file(r.at("new/c.sav")).unwrap(),
            "dir/d.sav" => {
                fs::rename(r.at("old/dir"), r.at("away")).unwrap();
                r.link("../away", "old/dir");
            }
            "ship" => r.put("old/ship", "v1"),
            _ => {}
        });
        for (name, text) in [
            ("old/a.sav", "even newer"),
            ("old/b.sav", "mine"),
            ("old/c.sav", "mine"),
            ("away/d.sav", "mine"),
            ("old/ship", "v1"),
        ] {
            assert_eq!(r.read(name).as_deref(), Some(text), "{name}");
        }
    }

    #[test]
    fn what_gogo_cant_be_sure_of_stays() {
        let r = Rig::new(&[("ship", "v1"), ("locked", "v1")], &[("in/x", "x")]).recorded();
        r.put("old/its", "save");
        r.put("old/either", "save");
        let mut known = Record::read(&r.at("old"), &r.at("seals")).unwrap();
        let stat = |rel: &str| state(&r.at(rel)).unwrap();
        known.support.insert("its".into(), stat("old/its"));
        known.either.insert("either".into(), stat("old/either"));
        known.write(&r.at("old"), &r.at("seals")).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(r.at("old/pipe"))
            .status();
        assert!(made.unwrap().success());
        let done = Done::of(r);
        let r = &done.r;
        // The new game has others of them by now, and a link that leads to the old one.
        r.put("new/its", "other");
        r.put("new/either", "other");
        fs::remove_dir_all(r.at("new/in")).unwrap();
        r.link("../old/in", "new/in");
        r.put("old/in/x", "late");
        let chflags = |flag: &str, rel: &str| {
            let mut run = std::process::Command::new("/usr/bin/chflags");
            assert!(run.arg(flag).arg(r.at(rel)).status().unwrap().success());
        };
        if cfg!(target_os = "macos") {
            chflags("uchg", "old/locked");
        }
        let mut left = done.left();
        if cfg!(target_os = "macos") {
            chflags("nouchg", "old/locked");
            assert_eq!(left.remove(3), "locked");
        }
        assert_eq!(left, [RECORD, "either", "its", "pipe"]);
        // Not taken for its own copy: a real one was made.
        assert_eq!(r.read("aside/game/in/x").as_deref(), Some("late"));
    }

    #[test]
    fn a_late_save_replaces_only_this_builds_own_copy() {
        let shipped = [("x", "v1"), ("y", "v1"), ("gone", "v1")];
        let mut r = Rig::new(&shipped, &shipped);
        // The same originals, for both builds.
        fs::remove_dir_all(r.at("depot")).unwrap();
        fs::rename(r.at("old"), r.at("depot")).unwrap();
        for dir in ["old", "new"] {
            let _ = fs::remove_dir_all(r.at(dir));
            materialize::materialize_tree(&r.at("depot"), &r.at(dir), Reflink::Never).unwrap();
        }
        let seals = r.at("seals");
        r.record = Record::of(&r.at("old"), &[r.at("depot")], &|_| true).unwrap();
        r.put("old/its", "installed");
        let stat = state(&r.at("old/its")).unwrap();
        r.record.support.insert("its".into(), stat);
        r.record.write(&r.at("old"), &seals).unwrap();
        r.put("old/theirs", "early");
        let mut done = Done::of(r);
        let r = &done.r;
        assert_eq!(r.read("new/its").as_deref(), Some("installed"));
        // Played before the rebuild was done, so it is as the rebuild left it.
        r.put("new/x", "newest");
        fs::remove_file(r.at("new/gone")).unwrap();
        r.put("new/Written", "by the installer");
        done.settled = Look::at(&r.at("new")).unwrap();
        fs::remove_file(r.at("new/Written")).unwrap();
        for name in ["x", "y", "gone", "its", "theirs", "written"] {
            r.put(&format!("old/{name}"), "late save");
        }
        let found = done.surplus();
        assert_eq!((found.brought, found.aside), (3, 3));
        for name in ["y", "its", "theirs"] {
            let text = r.read(&format!("new/{name}"));
            assert_eq!(text.as_deref(), Some("late save"), "{name}");
        }
        assert_eq!(r.read("new/x").as_deref(), Some("newest"));
        assert!(!there(&r.at("new/gone")) && !there(&r.at("new/written")));
        for name in ["x", "gone", "written"] {
            let text = r.read(&format!("aside/game/{name}"));
            assert_eq!(text.as_deref(), Some("late save"), "{name}");
        }
    }

    #[test]
    fn a_late_save_replaces_nothing_in_a_game_that_was_started() {
        for running in [true, false] {
            let r = Rig::new(&[], &[]).recorded();
            r.put("old/a.sav", "early");
            let done = Done::of(r);
            let r = &done.r;
            r.put("old/a.sav", "late save");
            r.put("old/new.sav", "late save");
            // Or it was, and quit again, and saved.
            let found = done.surplus_while(&|| {
                if !running {
                    r.put("new/a.sav", "newest");
                }
                running
            });
            assert_eq!((found.brought, found.aside), (1, 1));
            let now = if running { "early" } else { "newest" };
            assert_eq!(r.read("new/a.sav").as_deref(), Some(now));
            assert_eq!(r.read("new/new.sav").as_deref(), Some("late save"));
            assert_eq!(r.read("aside/game/a.sav").as_deref(), Some("late save"));
        }
    }

    #[test]
    fn a_late_save_that_cant_be_copied_is_named_and_stays() {
        let done = Done::of(Rig::new(&[], &[]).recorded());
        let r = &done.r;
        r.put("old/a.sav", "late save");
        r.put("new/a.sav", "played");
        r.put("aside", "a file where the folder has to be");
        let found = done.surplus();
        assert_eq!(found.failed.len(), 1);
        assert_eq!(found.failed[0].0, "a.sav");
        assert_eq!(done.left(), [RECORD, "a.sav"]);
    }

    #[test]
    fn what_a_build_was_made_from_goes_only_with_a_copy() {
        let mut r = Rig::new(&[("a.sav", "mine"), ("same", "v1")], &[("same", "v1")]);
        r.record = Record::of(&r.at("old"), &[r.at("old")], &|_| false).unwrap();
        r.record.write(&r.at("old"), &r.at("seals")).unwrap();
        let done = Done::of(r);
        let r = &done.r;
        assert_eq!(r.read("aside/unsure/a.sav").as_deref(), Some("mine"));
        assert_eq!(done.surplus().aside, 0);
        // A failed rebuild's files are never put aside: then it stays.
        let (old, seals) = (r.at("old"), r.at("seals"));
        let found = surplus(&old, &seals, &r.at("new"), None).unwrap().unwrap();
        assert!(!found.spare.iter().any(|s| s.rel == "a.sav"));
        assert_eq!(done.left(), [""; 0]);
    }

    #[test]
    fn a_copied_old_game_is_not_taken_for_the_builds() {
        let r = Rig::new(&[("ship", "v1")], &[]).recorded();
        let done = Done::of(r);
        let r = &done.r;
        materialize::materialize_tree(&r.at("old"), &r.at("copy"), Reflink::Never).unwrap();
        fs::remove_dir_all(r.at("old")).unwrap();
        fs::rename(r.at("copy"), r.at("old")).unwrap();
        assert_eq!(done.left(), [RECORD, "ship"]);
        assert!(!there(&r.at("aside")));
    }

    /// Only on a disk that tells case apart.
    #[test]
    fn late_twins_are_both_kept_somewhere() {
        let r = Rig::new(&[], &[]).recorded();
        r.put("old/a.sav", "lower");
        if r.at("old/A.SAV").exists() {
            return;
        }
        let done = Done::of(r);
        let r = &done.r;
        r.put("old/A.sav", "upper");
        r.put("old/a.sav", "lower again");
        assert_eq!(done.left(), [""; 0]);
        assert_eq!(r.read("new/a.sav").as_deref(), Some("lower"));
        assert_eq!(r.read("aside/game/A.sav").as_deref(), Some("upper"));
        assert_eq!(r.read("aside/game/a.sav").as_deref(), Some("lower again"));
    }
}
