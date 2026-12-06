//! Where state.json really is (`docs/design/06` §2): resolved once per read or save,
//! under the state lock, and then used through a directory handle, so a link or a
//! directory swapped meanwhile can't send a read or the rename somewhere else.
//!
//! A state.json that is a symlink (a dotfile manager's) is followed only when it
//! can't be someone else's doing: every link on the way belongs to the user (or
//! root, for `/home -> var/home` and the like) and sits in a directory that only the
//! user or root can change (not group- or other-writable, sticky doesn't count). That
//! holds for links in a path too, not only the last one: the path is walked one
//! component at a time, never by pathname. Anyone else who could create names in such
//! a directory could otherwise point state.json at a file of the user's and have the
//! next save replace it. The same goes for a plain directory the walk looks a name up
//! in and goes on from, except that a sticky one the user or root owns (`/tmp`) will
//! do for a directory of the user's or root's. The directory that holds the file itself
//! is not checked: linking state.json into a shared directory hands its contents to
//! whoever can write there.
//!
//! The state dir itself is reached the same way ([`StateDir`]): its path is walked
//! once, a link on the way is followed only when it can be trusted, and the folder
//! at the end must belong to the user and be closed to group and others. The lock, the
//! read, the temp file and the rename then all go through that one handle, so
//! someone who can create names in a shared parent (say `/tmp`) can't point the path
//! at a folder of the user's.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

use super::{State, about_the_process, state_dir, unreadable};

/// Links followed before giving up (a loop, or a silly chain).
const MAX_HOPS: usize = 40;

const PERMS: Mode = Mode::RWXU.union(Mode::RWXG).union(Mode::RWXO);

/// The file a read or save works on: `name` in `dir`, not a link.
pub(super) struct Store {
    pub dir: OwnedFd,
    pub name: OsString,
    /// The temp file of a save, in `dir` too (a rename never crosses a device).
    /// For a link's target it is a name nothing else would use, so removing a
    /// leftover can't touch another file.
    pub tmp: OsString,
    /// There is a regular file by that name.
    pub exists: bool,
    /// Its permission bits, if it exists: a save keeps them.
    pub mode: Option<Mode>,
}

fn io_err(e: Errno) -> anyhow::Error {
    let e = std::io::Error::from(e);
    if about_the_process(&e) {
        e.into()
    } else {
        unreadable(format!("could not be read ({e})"))
    }
}

/// state.json is a link that gogo won't follow, and how to put that right.
fn refused(why: &str) -> anyhow::Error {
    anyhow::Error::new(super::Unreadable(format!(
        "{} is a link, and gogo follows one only when every link is yours and the folders \
         on the way are private to you ({why}). Make the folder private (`chmod 700`) or \
         replace the link with the file itself; `gogo verify --rebuild --reset-records` \
         moves the link aside",
        State::path().display()
    )))
}

fn mine(uid: u32) -> bool {
    // In a user namespace (a sandboxed test run) root's directories show as the
    // overflow uid; the tests count it as root, which production never does.
    #[cfg(test)]
    if uid == 65534 {
        return true;
    }
    uid == rustix::process::geteuid().as_raw() || uid == 0
}

/// What `dir` lets others do to the names in it.
#[derive(Clone, Copy)]
pub(super) struct Holder {
    pub uid: u32,
    pub gid: u32,
    pub mode: Mode,
}

impl Holder {
    fn of(dir: &OwnedFd) -> Result<Self, Errno> {
        let d = rustix::fs::fstat(dir)?;
        Ok(Self {
            uid: d.st_uid,
            gid: d.st_gid,
            mode: Mode::from_raw_mode(d.st_mode),
        })
    }

    /// Only the user (or root) can change it: owned by one of them, not group- or
    /// other-writable. A sticky bit doesn't count: others could still add a link.
    pub(super) fn private(self) -> bool {
        mine(self.uid) && !self.mode.intersects(Mode::WGRP | Mode::WOTH)
    }

    /// A plain directory `entry_uid` owns is looked up here and walked into. Besides
    /// a private holder, these will do:
    /// - a sticky one the user or root owns (`/tmp`): others can add names there, but
    ///   can't move or remove a directory that isn't theirs;
    /// - one the user owns that only the user's own group can write: a umask of 002
    ///   (Fedora, Gentoo) makes every `~/.local` that way. Anyone else in that group
    ///   is trusted as much as the user, as the group is theirs.
    pub(super) fn keeps(self, entry_uid: u32) -> bool {
        if self.private() {
            return true;
        }
        if mine(self.uid) && self.mode.contains(Mode::SVTX) && mine(entry_uid) {
            return true;
        }
        self.uid == rustix::process::geteuid().as_raw()
            && self.gid == rustix::process::getegid().as_raw()
            && !self.mode.contains(Mode::WOTH)
    }
}

fn check_holder(dir: &OwnedFd, goal: Goal, why: &str) -> anyhow::Result<()> {
    Holder::of(dir)
        .map_err(|e| goal.io(e))?
        .private()
        .then_some(())
        .ok_or_else(|| goal.refused(why))
}

fn open_dir(at: impl AsFd, path: &std::path::Path) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(
        at,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

/// Create the temp file `name` in `dir`: new (`O_EXCL`), mode 0600 (then `mode`, if
/// given), never through a link (`O_NOFOLLOW`). A leftover from an interrupted save
/// is removed once (an unlink never follows a link; a directory is refused) and the
/// create retried once; a second failure is an error.
pub(super) fn create_temp_in(
    dir: impl std::os::fd::AsFd + Copy,
    name: &std::ffi::OsStr,
    mode: Option<Mode>,
) -> anyhow::Result<std::fs::File> {
    let shown = std::path::Path::new(name).display();
    let open = || {
        rustix::fs::openat(
            dir,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
    };
    let fd = match open() {
        Err(Errno::EXIST) => {
            rustix::fs::unlinkat(dir, name, AtFlags::empty()).map_err(|e| {
                anyhow::anyhow!(
                    "could not remove the leftover {shown} ({})",
                    std::io::Error::from(e)
                )
            })?;
            open()
        }
        other => other,
    }
    .map_err(|e| anyhow::anyhow!("could not create {shown} ({})", std::io::Error::from(e)))?;
    if let Some(mode) = mode {
        rustix::fs::fchmod(&fd, mode).map_err(std::io::Error::from)?;
    }
    Ok(fd.into())
}

/// What a walk is after, and how its failures read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Goal {
    /// state.json, in the state dir: the file a read or save works on.
    Records,
    /// The state dir itself, made (0700) when it is missing and `create`.
    StateDir { create: bool },
}

impl Goal {
    fn io(self, e: Errno) -> anyhow::Error {
        match self {
            Goal::Records => io_err(e),
            Goal::StateDir { .. } => anyhow::anyhow!(
                "could not open {} ({})",
                state_dir().display(),
                std::io::Error::from(e)
            ),
        }
    }

    /// The path is not one that can be walked (a loop, a link to nothing).
    fn bad(self, why: &str) -> anyhow::Error {
        match self {
            Goal::Records => unreadable(why),
            Goal::StateDir { .. } => anyhow::anyhow!("{} {why}", state_dir().display()),
        }
    }

    fn refused(self, why: &str) -> anyhow::Error {
        match self {
            Goal::Records => refused(why),
            Goal::StateDir { .. } => anyhow::anyhow!(
                "{} is reached in a way someone else could redirect ({why}). gogo keeps its \
                 records in a folder only you can change: make the folders on its way private \
                 (`chmod 700`), or point GOGO_HOME or XDG_STATE_HOME somewhere that is",
                state_dir().display()
            ),
        }
    }
}

/// Where a walk ended.
enum Walked {
    /// state.json: its folder, name and mode.
    Entry(Store),
    /// The state dir, not yet vetted.
    Dir(OwnedFd),
    /// The state dir is not there (and was not to be made).
    Missing,
}

/// Walk `parts` from `start`, one component at a time, never by pathname. A link is
/// followed only when it is the user's (or root's) and its folder is closed to others,
/// and so is every folder a name is looked up in on the way to the next component (see
/// [`Holder::keeps`]); the folder at the end is for the caller to vet.
fn walk(start: OwnedFd, parts: Vec<OsString>, goal: Goal) -> anyhow::Result<Walked> {
    let mut dir = start;
    // The components still to walk, and whether each came from a link's target.
    let mut todo: VecDeque<(OsString, bool)> = parts.into_iter().map(|p| (p, false)).collect();
    let mut hops = 0usize;
    while let Some((name, from_link)) = todo.pop_front() {
        let last = todo.is_empty();
        // `/` and `..` are walked as names of their own (a name never has a `/`).
        if name == "/" {
            dir = open_dir(&dir, std::path::Path::new("/")).map_err(|e| goal.io(e))?;
            continue;
        }
        let st = match rustix::fs::statat(&dir, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) if goal == Goal::Records && hops == 0 => {
                return Ok(Walked::Entry(Store::new(dir, name, hops, None)));
            }
            Err(Errno::NOENT) if !from_link && matches!(goal, Goal::StateDir { create: true }) => {
                match rustix::fs::mkdirat(&dir, name.as_os_str(), Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(goal.io(e)),
                }
                todo.push_front((name, from_link));
                continue;
            }
            Err(Errno::NOENT) if !from_link && matches!(goal, Goal::StateDir { .. }) => {
                return Ok(Walked::Missing);
            }
            Err(Errno::NOENT | Errno::NOTDIR) => {
                return Err(goal.bad("is a link to nothing"));
            }
            Err(e) => return Err(goal.io(e)),
        };
        match FileType::from_raw_mode(st.st_mode) {
            FileType::RegularFile if last && goal == Goal::Records => {
                let mode = Mode::from_raw_mode(st.st_mode) & PERMS;
                return Ok(Walked::Entry(Store::new(dir, name, hops, Some(mode))));
            }
            FileType::Directory => {
                if !last {
                    // Looking a name up here and going on: someone who can change
                    // this folder could swap in another of the user's directories.
                    if !Holder::of(&dir).map_err(|e| goal.io(e))?.keeps(st.st_uid) {
                        return Err(goal.refused("a folder on the way can be changed by others"));
                    }
                } else if goal == Goal::Records {
                    return Err(unreadable("is not a regular file"));
                }
                dir = rustix::fs::openat(
                    &dir,
                    name.as_os_str(),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| match e {
                    Errno::LOOP | Errno::NOENT | Errno::NOTDIR => {
                        goal.refused("a folder changed while it was read")
                    }
                    e => goal.io(e),
                })?;
                if last {
                    return Ok(Walked::Dir(dir));
                }
                continue;
            }
            FileType::Symlink => {}
            _ if goal == Goal::Records => return Err(unreadable("is not a regular file")),
            _ => return Err(goal.refused("it is not a folder")),
        }
        // A link: the folder that holds it must be one only we (or root) can
        // change, and the link must be ours, or someone could have put it there.
        check_holder(
            &dir,
            goal,
            "a folder holding a link can be changed by others",
        )?;
        hops += 1;
        if hops > MAX_HOPS {
            return Err(goal.bad("is a chain of too many links"));
        }
        if !mine(st.st_uid) {
            return Err(goal.refused("a link belongs to someone else"));
        }
        let raw =
            rustix::fs::readlinkat(&dir, name.as_os_str(), Vec::new()).map_err(|e| goal.io(e))?;
        // The link read is the one that was checked.
        let again = rustix::fs::statat(&dir, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| goal.io(e))?;
        if (again.st_dev, again.st_ino, again.st_uid) != (st.st_dev, st.st_ino, st.st_uid) {
            return Err(goal.refused("a link changed while it was read"));
        }
        let parts = parts_of(&PathBuf::from(OsString::from_vec(raw.into_bytes())));
        if parts.last().is_none_or(|l| l == "/" || l == "..") && goal == Goal::Records {
            return Err(unreadable(
                "is a link to something that is not a regular file",
            ));
        }
        if parts.is_empty() {
            return Err(goal.refused("a link is empty"));
        }
        for part in parts.into_iter().rev() {
            todo.push_front((part, true));
        }
    }
    match goal {
        // Only a `/` was left: the root itself.
        Goal::StateDir { .. } => Ok(Walked::Dir(dir)),
        Goal::Records => Err(unreadable("is not a regular file")),
    }
}

fn parts_of(path: &std::path::Path) -> Vec<OsString> {
    use std::path::Component;
    path.components()
        .filter_map(|c| match c {
            Component::RootDir => Some(OsString::from("/")),
            Component::ParentDir => Some(OsString::from("..")),
            Component::Normal(n) => Some(n.to_os_string()),
            _ => None,
        })
        .collect()
}

/// The state dir must be the user's and closed to group and others.
fn vet(shown: &str, uid: u32, mode: Mode, euid: u32) -> anyhow::Result<()> {
    if uid != euid {
        anyhow::bail!(
            "{shown} belongs to another user, and gogo keeps its records only in a folder \
             that is yours: point GOGO_HOME or XDG_STATE_HOME at one that is"
        );
    }
    if mode.intersects(Mode::WGRP | Mode::WOTH) {
        anyhow::bail!(
            "{shown} can be changed by your group or by others, and gogo keeps its records \
             only in a folder that is yours alone. Run `chmod 700 {shown}`"
        );
    }
    Ok(())
}

/// The state dir, opened once: every operation on the records (the lock, the read,
/// the temp file, the rename, the move aside) goes through this handle.
pub(super) struct StateDir {
    fd: OwnedFd,
}

impl StateDir {
    /// Walk to the state dir and vet it. `create` makes it (and any missing parent,
    /// 0700) when it is not there; without it a missing one is `None`.
    pub(super) fn open(create: bool) -> anyhow::Result<Option<Self>> {
        let path = state_dir();
        let shown = path.display();
        let start = open_dir(rustix::fs::CWD, std::path::Path::new("."))
            .map_err(|e| anyhow::anyhow!("could not open {shown} ({})", std::io::Error::from(e)))?;
        let fd = match walk(start, parts_of(&path), Goal::StateDir { create })? {
            Walked::Dir(fd) => fd,
            Walked::Missing => return Ok(None),
            Walked::Entry(_) => unreachable!("a state dir walk ends at a folder"),
        };
        let st = rustix::fs::fstat(&fd)
            .map_err(|e| anyhow::anyhow!("could not open {shown} ({})", std::io::Error::from(e)))?;
        vet(
            &shown.to_string(),
            st.st_uid,
            Mode::from_raw_mode(st.st_mode),
            rustix::process::geteuid().as_raw(),
        )?;
        Ok(Some(Self { fd }))
    }

    pub(super) fn fd(&self) -> &OwnedFd {
        &self.fd
    }
}

impl Store {
    /// Resolve state.json in `state`. A missing file is `exists: false`. The caller
    /// holds the state lock (which keeps other gogo processes out; it is advisory,
    /// so everything after this goes through `dir`).
    pub(super) fn resolve(state: &StateDir) -> anyhow::Result<Self> {
        let start = state.fd().try_clone()?;
        let first = super::State::path()
            .file_name()
            .unwrap_or_default()
            .to_os_string();
        match walk(start, vec![first], Goal::Records)? {
            Walked::Entry(store) => Ok(store),
            _ => unreachable!("a records walk ends at the file"),
        }
    }

    fn new(dir: OwnedFd, name: OsString, hops: usize, mode: Option<Mode>) -> Self {
        let mut tmp = OsString::new();
        if hops == 0 {
            tmp.push(&name);
            tmp.push(".tmp");
        } else {
            tmp.push(".");
            tmp.push(&name);
            tmp.push(".gogo-tmp");
        }
        Self {
            dir,
            name,
            tmp,
            exists: mode.is_some(),
            mode,
        }
    }

    /// Open the file for reading without waiting (a FIFO that took its place
    /// never blocks) and without following a link that took its place.
    pub(super) fn open(&self) -> anyhow::Result<Option<std::fs::File>> {
        match rustix::fs::openat(
            &self.dir,
            self.name.as_os_str(),
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => Ok(Some(fd.into())),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(io_err(e)),
        }
    }

    /// The temp file of a save: new (`O_EXCL`), mode of the file it replaces or
    /// 0600, never through a link. See [`create_temp_in`]. The caller holds the
    /// state lock.
    pub(super) fn create_temp(&self) -> anyhow::Result<std::fs::File> {
        create_temp_in(&self.dir, &self.tmp, self.mode)
    }

    /// Put the temp file in place, and (best effort) make the rename durable.
    pub(super) fn commit(&self) -> anyhow::Result<()> {
        rustix::fs::renameat(
            &self.dir,
            self.tmp.as_os_str(),
            &self.dir,
            self.name.as_os_str(),
        )
        .map_err(std::io::Error::from)?;
        let _ = rustix::fs::fsync(&self.dir);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holder(uid: u32, mode: u32) -> Holder {
        Holder {
            uid,
            gid: rustix::process::getegid().as_raw(),
            mode: Mode::from_raw_mode(mode),
        }
    }

    #[test]
    fn the_state_dir_must_be_the_users_and_closed() {
        let ok = |uid, mode| vet("/s", uid, Mode::from_raw_mode(mode), 1000);
        assert!(ok(1000, 0o700).is_ok() && ok(1000, 0o755).is_ok() && ok(1000, 0o500).is_ok());
        for mode in [0o770, 0o707, 0o1777, 0o2770] {
            let e = ok(1000, mode).unwrap_err().to_string();
            assert!(e.contains("chmod 700 /s"), "{e}");
        }
        let e = ok(1001, 0o700).unwrap_err().to_string();
        assert!(e.contains("another user"), "{e}");
        assert!(ok(0, 0o700).is_err(), "root's is not the user's");
    }

    #[test]
    fn who_may_hold_a_directory_on_the_way() {
        let me = rustix::process::geteuid().as_raw();
        let other = if me == 4242 { 4243 } else { 4242 };
        for mode in [0o700, 0o755, 0o750] {
            assert!(holder(me, mode).private() && holder(0, mode).private());
            assert!(!holder(other, mode).private(), "someone else's");
        }
        for mode in [0o770, 0o707, 0o777, 0o1777, 0o1770] {
            assert!(!holder(me, mode).private(), "{mode:o} is shared");
        }
        // Sticky and ours (or root's): fine for a directory that is ours or root's.
        // A umask of 002 makes folders of the user's own group's: fine to walk through,
        // for the user's. Anyone else's group, or other-writable, is not.
        assert!(holder(me, 0o775).keeps(me));
        assert!(!holder(me, 0o775).private());
        assert!(!holder(me, 0o777).keeps(me));
        assert!(!holder(other, 0o775).keeps(me));
        let foreign = Holder {
            gid: rustix::process::getegid().as_raw() + 1,
            ..holder(me, 0o775)
        };
        assert!(!foreign.keeps(me), "a group that is not the user's");
        assert!(holder(0, 0o1777).keeps(me));
        assert!(holder(me, 0o1777).keeps(0));
        assert!(!holder(0, 0o1777).keeps(other), "their directory in /tmp");
        assert!(!holder(0, 0o777).keeps(me), "shared, not sticky");
        assert!(!holder(other, 0o1777).keeps(me), "their sticky directory");
        assert!(
            holder(me, 0o700).keeps(other),
            "private: nothing else to check"
        );
    }
}
