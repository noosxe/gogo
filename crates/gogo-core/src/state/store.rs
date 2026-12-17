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

use super::{about_the_process, state_dir, unreadable};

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
    /// Which file the walk looked at (device, inode): what is opened is checked against it.
    ident: Option<(u64, u64)>,
}

fn io_err(e: Errno) -> anyhow::Error {
    let e = std::io::Error::from(e);
    if about_the_process(&e) {
        e.into()
    } else {
        unreadable(format!("could not be read ({e})"))
    }
}

/// A file that is a link that gogo won't follow, and how to put that right.
fn refused(shown: &std::path::Path, state_json: bool, why: &str) -> anyhow::Error {
    let rest = if state_json {
        "`gogo verify --rebuild --reset-records` moves the link aside"
    } else {
        "or remove the link and let gogo write the file again"
    };
    let msg = format!(
        "{} is a link, and gogo follows one only when every link is yours and the folders \
         on the way are private to you ({why}). Make the folder private (`chmod 700`, or at \
         least `chmod go-w`) or replace the link with the file itself; {rest}",
        shown.display()
    );
    if state_json {
        anyhow::Error::new(super::Unreadable(msg))
    } else {
        anyhow::anyhow!(msg)
    }
}

/// Who is asking: the user's ids, and which uid is root's in disguise.
#[derive(Clone, Copy)]
pub(super) struct Me {
    pub euid: u32,
    /// The real primary group (what `sg` and `newgrp` don't change).
    pub gid: u32,
    /// What root's files show as when this runs in a user namespace.
    pub overflow: Option<u32>,
}

/// The uid root's files show as in a user namespace whose map isn't the identity
/// (Flatpak, bubblewrap, the Nix build sandbox), from the text of `/proc/self/uid_map`
/// and of `/proc/sys/kernel/overflowuid`. On a normal host `None`: a real `nobody` is
/// not root.
#[cfg(any(test, target_os = "linux", target_os = "android"))]
pub(super) fn overflow_in_userns(uid_map: &str, overflow: Option<&str>) -> Option<u32> {
    let mut entries = Vec::new();
    for line in uid_map.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<u64> = line
            .split_whitespace()
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        entries.push(<[u64; 3]>::try_from(f).ok()?);
    }
    if entries.is_empty() || entries == [[0, 0, u32::MAX as u64]] {
        return None;
    }
    Some(
        overflow
            .and_then(|o| o.trim().parse().ok())
            .unwrap_or(65534),
    )
}

impl Me {
    pub(super) fn get() -> Self {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        static OVERFLOW: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let overflow = *OVERFLOW.get_or_init(|| {
            let map = std::fs::read_to_string("/proc/self/uid_map").ok()?;
            let o = std::fs::read_to_string("/proc/sys/kernel/overflowuid").ok();
            overflow_in_userns(&map, o.as_deref())
        });
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let overflow = None;
        Self {
            euid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            overflow,
        }
    }

    /// The user, or root: who may own a folder on the way. In a user namespace the
    /// overflow uid is every uid that isn't mapped, other users' too, so it counts only
    /// here, for the folders (`/`, `/home`) that are root's outside the namespace.
    fn mine(self, uid: u32) -> bool {
        self.real_mine(uid) || Some(uid) == self.overflow
    }

    /// The user, or real root: who may own a link, or a folder walked into from a
    /// sticky one, where someone else can put names. Never the overflow uid.
    fn real_mine(self, uid: u32) -> bool {
        uid == self.euid || uid == 0
    }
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
    ///
    /// The overflow uid (root's, in a user namespace, but every other user's too) owns a
    /// private folder only without the sticky bit: a sticky one is a shared folder
    /// (`/tmp`) that others can add names to, and it has its own rule in [`Holder::keeps`].
    pub(super) fn private(self, me: Me) -> bool {
        let owner = me.real_mine(self.uid)
            || (Some(self.uid) == me.overflow && !self.mode.contains(Mode::SVTX));
        owner && !self.mode.intersects(Mode::WGRP | Mode::WOTH)
    }

    /// The user's, and only the user's own group can write it: a umask of 002 (Fedora,
    /// Gentoo) makes every `~/.local` that way. That group is the user's alone only when
    /// it is the real primary group and a per-user one (its number is the user's), so
    /// `newgrp` and a shared `users` group don't count. `entry_uid` is the owner of the
    /// name looked up in it (a link, or the folder walked into): it must be the user's.
    fn own_group(self, me: Me, entry_uid: u32) -> bool {
        self.uid == me.euid
            && self.gid == me.gid
            && me.gid == me.euid
            && !self.mode.contains(Mode::WOTH)
            && entry_uid == me.euid
    }

    /// The folder a link is in is one nobody else can add links to.
    pub(super) fn holds_link(self, me: Me, link_uid: u32) -> bool {
        me.real_mine(link_uid) && (self.private(me) || self.own_group(me, link_uid))
    }

    /// A file the user owns is looked up here: nobody else can put a file of their own at
    /// its name (a private folder, or a sticky one the user or root owns, where only its
    /// owner can replace it).
    ///
    /// Stricter than [`Holder::keeps`]: whoever owns the folder can rename or remove any
    /// name in it, so for a secret its owner must be the user or real root, never the
    /// overflow uid (which in a user namespace is any other user too).
    pub(super) fn holds_file(self, me: Me, file_uid: u32) -> bool {
        // The folder's owner is the user or real root, never the overflow uid.
        file_uid == me.euid
            && me.real_mine(self.uid)
            && (!self.mode.intersects(Mode::WGRP | Mode::WOTH)
                || self.mode.contains(Mode::SVTX)
                || self.own_group(me, file_uid))
    }

    /// A plain directory `entry_uid` owns is looked up here and walked into. Besides
    /// a private holder, these will do:
    /// - a sticky one the user or root owns (`/tmp`): others can add names there, but
    ///   can't move or remove a directory that isn't theirs;
    /// - the user's own private group's (see [`Holder::own_group`]).
    pub(super) fn keeps(self, me: Me, entry_uid: u32) -> bool {
        self.private(me)
            || (me.mine(self.uid) && self.mode.contains(Mode::SVTX) && me.real_mine(entry_uid))
            || self.own_group(me, entry_uid)
    }
}

/// Flags to open a folder that is only walked through: on Linux `O_PATH`, which
/// needs no read permission (a 0711 folder is searchable but not readable).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn walk_flags() -> OFlags {
    OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn walk_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC
}

fn open_dir(at: impl AsFd, path: &std::path::Path, flags: OFlags) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(at, path, flags, Mode::empty())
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

/// Which of gogo's folders a walk is after: the rules are the same, the advice in a
/// refusal differs.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    /// The state dir, and the folders beside it that hold what is private.
    Private,
    /// A cache: nothing secret, so group and others may read it.
    Cache,
}

impl Kind {
    /// The variables that move such a folder.
    fn movers(self) -> &'static str {
        match self {
            Kind::Private => "GOGO_HOME or XDG_STATE_HOME",
            // With `GOGO_HOME` set, every cache is under it whatever the XDG one says.
            Kind::Cache if super::gogo_home().is_some() => "GOGO_HOME",
            Kind::Cache => "GOGO_HOME or XDG_CACHE_HOME",
        }
    }

    /// What such a folder is called where no path is to be named.
    fn subject(self) -> &'static str {
        match self {
            Kind::Private => "gogo's folder",
            Kind::Cache => "the gogo cache folder",
        }
    }

    /// [`Kind::close`] where no path is to be named.
    fn close_it(self) -> &'static str {
        match self {
            Kind::Private => "`chmod 700` on it",
            Kind::Cache => "`chmod 755` on it (700 works too)",
        }
    }

    /// The command that closes the folder `shown` to group and others' writes.
    fn close(self, shown: &str) -> String {
        match self {
            Kind::Private => format!("`chmod 700 {shown}`"),
            Kind::Cache => format!("`chmod 755 {shown}` (700 works too)"),
        }
    }
}

/// A folder gogo will not use, or could not open. It reads with the paths in it;
/// `pathless` says the same for a report that names none (a purge's).
#[derive(Debug)]
pub(crate) struct FolderError {
    full: String,
    pub(crate) pathless: String,
}

impl std::fmt::Display for FolderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.full)
    }
}

impl std::error::Error for FolderError {}

pub(super) fn folder_error(full: String, pathless: String) -> anyhow::Error {
    anyhow::Error::new(FolderError { full, pathless })
}

/// What a walk is after, and how its failures read.
#[derive(Clone, Copy)]
enum Goal<'a> {
    /// A file in a folder, resolved through the links on the way: `shown` is the
    /// file. state.json (`state_json`) reads its failures as [`super::Unreadable`].
    Records {
        shown: &'a std::path::Path,
        state_json: bool,
    },
    /// A folder (the state dir, or another private one), made (0700) when it is
    /// missing and `create`. `shown` is its path.
    Folder {
        create: bool,
        /// Apply every refusal a creating walk would, but make nothing (a missing
        /// folder is then `Missing`).
        check: bool,
        shown: &'a std::path::Path,
        kind: Kind,
    },
}

impl Goal<'_> {
    fn records(self) -> bool {
        matches!(self, Goal::Records { .. })
    }

    /// The records walk of state.json.
    fn state_json(self) -> bool {
        matches!(
            self,
            Goal::Records {
                state_json: true,
                ..
            }
        )
    }

    /// A folder walk that makes what is missing.
    fn makes(self) -> bool {
        matches!(self, Goal::Folder { create: true, .. })
    }

    /// A folder walk that vets as a creating one would, without making anything.
    fn checks(self) -> bool {
        matches!(self, Goal::Folder { check: true, .. })
    }

    /// A folder walk that only looks.
    fn looks(self) -> bool {
        matches!(
            self,
            Goal::Folder {
                create: false,
                check: false,
                ..
            }
        )
    }

    fn io(self, e: Errno) -> anyhow::Error {
        match self {
            Goal::Records {
                state_json: true, ..
            } => io_err(e),
            Goal::Records { shown, .. } => {
                let e = std::io::Error::from(e);
                if about_the_process(&e) {
                    e.into()
                } else {
                    anyhow::anyhow!("{} could not be read ({e})", shown.display())
                }
            }
            Goal::Folder { shown, kind, .. } => {
                let e = std::io::Error::from(e);
                folder_error(
                    format!("could not open {} ({e})", shown.display()),
                    format!("could not open {} ({e})", kind.subject()),
                )
            }
        }
    }

    /// The path is not one that can be walked (a loop, a link to nothing).
    fn bad(self, why: &str) -> anyhow::Error {
        match self {
            Goal::Records {
                state_json: true, ..
            } => unreadable(why),
            Goal::Records { shown, .. } => anyhow::anyhow!("{} {why}", shown.display()),
            Goal::Folder { shown, kind, .. } => folder_error(
                format!("{} {why}", shown.display()),
                format!("{} {why}", kind.subject()),
            ),
        }
    }

    /// Refused at `folder`, with how to put it right.
    fn refused(self, why: &str, folder: &std::path::Path) -> anyhow::Error {
        match self {
            Goal::Records { shown, state_json } => {
                refused(shown, state_json, &format!("{why}: {}", folder.display()))
            }
            Goal::Folder { shown, kind, .. } => folder_error(
                format!(
                    "{} is reached in a way someone else could redirect ({why}: {}). gogo keeps \
                     its files in a folder only you can change: run `chmod go-w {}`, or point {} \
                     somewhere that is private",
                    shown.display(),
                    folder.display(),
                    folder.display(),
                    kind.movers()
                ),
                format!(
                    "{} is reached in a way someone else could redirect ({why}). Run \
                     `chmod go-w` on the folders on the way to it",
                    kind.subject()
                ),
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

/// Walk `parts` from `start` (which is at `at`, for messages), one component at a
/// time, never by pathname. A link is followed only when it is the user's (or root's)
/// and its folder is closed to others, and so is every folder a name is looked up in
/// on the way to the next component (see [`Holder::keeps`]); for the state dir that
/// includes the folder it is a name in. The folder at the end is for the caller to vet.
fn walk(
    start: OwnedFd,
    mut at: PathBuf,
    parts: Vec<OsString>,
    goal: Goal,
) -> anyhow::Result<Walked> {
    let me = Me::get();
    let mut dir = start;
    // The components still to walk, and whether each came from a link's target.
    let mut todo: VecDeque<(OsString, bool)> = parts.into_iter().map(|p| (p, false)).collect();
    let mut hops = 0usize;
    let mut made = 0usize;
    while let Some((name, from_link)) = todo.pop_front() {
        let last = todo.is_empty();
        // `/` and `..` are walked as names of their own (a name never has a `/`).
        if name == "/" {
            dir =
                open_dir(&dir, std::path::Path::new("/"), walk_flags()).map_err(|e| goal.io(e))?;
            at = PathBuf::from("/");
            continue;
        }
        let st = match rustix::fs::statat(&dir, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) if goal.records() && hops == 0 => {
                return Ok(Walked::Entry(Store::new(dir, name, hops, None, None)));
            }
            Err(Errno::NOENT) if !from_link && (goal.makes() || goal.checks()) => {
                // Only in a folder that keeps what is made in it (checked before
                // anything is made), and a few times at most.
                if !Holder::of(&dir).map_err(|e| goal.io(e))?.keeps(me, me.euid) {
                    return Err(
                        goal.refused("a folder to make one in can be changed by others", &at)
                    );
                }
                if !goal.makes() {
                    return Ok(Walked::Missing);
                }
                made += 1;
                if made > 8 {
                    return Err(goal.bad("keeps changing while it is made"));
                }
                match rustix::fs::mkdirat(&dir, name.as_os_str(), Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(goal.io(e)),
                }
                todo.push_front((name, from_link));
                continue;
            }
            Err(Errno::NOENT) if !from_link && !goal.records() => {
                return Ok(Walked::Missing);
            }
            // A link to nothing: for a load, no state dir yet.
            Err(Errno::NOENT | Errno::NOTDIR) if from_link && goal.looks() => {
                return Ok(Walked::Missing);
            }
            Err(Errno::NOENT | Errno::NOTDIR) => {
                let hint = if goal.records() && !goal.state_json() {
                    ": remove the link or create the file it points to"
                } else {
                    ""
                };
                return Err(goal.bad(&format!("is a link to nothing{hint}")));
            }
            Err(e) => return Err(goal.io(e)),
        };
        match FileType::from_raw_mode(st.st_mode) {
            FileType::RegularFile if last && goal.records() => {
                // The file a link led to, for a file that isn't state.json (a secret):
                // someone who can change its folder could plant their own, and gogo
                // would use it as the user's.
                if hops > 0
                    && !goal.state_json()
                    && !Holder::of(&dir)
                        .map_err(|e| goal.io(e))?
                        .holds_file(me, st.st_uid)
                {
                    return Err(goal.refused(
                        "the file a link points to is not the user's, or its folder can be changed by others",
                        &at,
                    ));
                }
                let mode = Mode::from_raw_mode(st.st_mode) & PERMS;
                return Ok(Walked::Entry(Store::new(
                    dir,
                    name,
                    hops,
                    Some(mode),
                    Some((st.st_dev as u64, st.st_ino as u64)),
                )));
            }
            FileType::Directory => {
                if goal.records() && last {
                    return Err(goal.bad("is not a regular file"));
                }
                // Looking a name up here and going on (and, for the state dir, the
                // lookup of the state dir itself): someone who can change this folder
                // could swap in another of the user's directories.
                let checked = !last || !goal.records();
                if checked
                    && !Holder::of(&dir)
                        .map_err(|e| goal.io(e))?
                        .keeps(me, st.st_uid)
                {
                    return Err(goal.refused("a folder on the way can be changed by others", &at));
                }
                let flags = if last {
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC
                } else {
                    walk_flags()
                };
                let next = rustix::fs::openat(
                    &dir,
                    name.as_os_str(),
                    flags | OFlags::NOFOLLOW,
                    Mode::empty(),
                )
                .map_err(|e| match e {
                    Errno::LOOP | Errno::NOENT | Errno::NOTDIR => {
                        goal.refused("a folder changed while it was read", &at)
                    }
                    e => goal.io(e),
                })?;
                // What was opened is what was looked at.
                let now = rustix::fs::fstat(&next).map_err(|e| goal.io(e))?;
                if (now.st_dev, now.st_ino, now.st_uid) != (st.st_dev, st.st_ino, st.st_uid) {
                    return Err(goal.refused("a folder changed while it was read", &at));
                }
                dir = next;
                made = 0;
                at.push(&name);
                if last {
                    return Ok(Walked::Dir(dir));
                }
                continue;
            }
            FileType::Symlink => {}
            _ if goal.records() => return Err(goal.bad("is not a regular file")),
            _ => return Err(goal.refused("it is not a folder", &at)),
        }
        // A link: the folder that holds it must be one nobody else can add links
        // to, and the link must be ours, or someone could have put it there.
        if !Holder::of(&dir)
            .map_err(|e| goal.io(e))?
            .holds_link(me, st.st_uid)
        {
            return Err(goal.refused("a folder holding a link can be changed by others", &at));
        }
        hops += 1;
        if hops > MAX_HOPS {
            return Err(goal.bad("is a chain of too many links"));
        }
        if !me.real_mine(st.st_uid) {
            return Err(goal.refused("a link belongs to someone else", &at));
        }
        let raw =
            rustix::fs::readlinkat(&dir, name.as_os_str(), Vec::new()).map_err(|e| goal.io(e))?;
        // The link read is the one that was checked.
        let again = rustix::fs::statat(&dir, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|e| goal.io(e))?;
        if (again.st_dev, again.st_ino, again.st_uid) != (st.st_dev, st.st_ino, st.st_uid) {
            return Err(goal.refused("a link changed while it was read", &at));
        }
        let parts = parts_of(&PathBuf::from(OsString::from_vec(raw.into_bytes())));
        if parts.last().is_none_or(|l| l == "/" || l == "..") && goal.records() {
            return Err(goal.bad("is a link to something that is not a regular file"));
        }
        if parts.is_empty() {
            return Err(goal.refused("a link is empty", &at));
        }
        for part in parts.into_iter().rev() {
            todo.push_front((part, true));
        }
    }
    match goal {
        // Only a `/` was left: the root itself.
        Goal::Folder { .. } => Ok(Walked::Dir(dir)),
        Goal::Records { .. } => Err(goal.bad("is not a regular file")),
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

/// Whether `what` was not said yet in this process.
pub(super) fn unsaid(what: &str) -> bool {
    static SAID: std::sync::Mutex<Option<std::collections::HashSet<String>>> =
        std::sync::Mutex::new(None);
    SAID.lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_or_insert_default()
        .insert(what.to_string())
}

/// [`vet`] the folder open at `fd`. With `tighten` (a cache folder), one of the user's
/// that group or others can write has just those bits removed first, through this
/// handle, and is then used; one that can't be changed is refused like any other.
pub(super) fn vet_folder(
    fd: &OwnedFd,
    shown: &str,
    what: &str,
    euid: u32,
    kind: Kind,
    tighten: bool,
) -> anyhow::Result<()> {
    let st = rustix::fs::fstat(fd).map_err(|e| {
        let e = std::io::Error::from(e);
        folder_error(
            format!("could not open {shown} ({e})"),
            format!("could not open {what} ({e})"),
        )
    })?;
    let mut mode = Mode::from_raw_mode(st.st_mode);
    let others = Mode::WGRP | Mode::WOTH;
    if tighten
        && st.st_uid == euid
        && mode.intersects(others)
        && rustix::fs::fchmod(fd, mode.difference(others)).is_ok()
    {
        // Some mounts (FUSE, SMB, vfat) take a chmod and change nothing: what the
        // folder now says is what counts.
        if let Ok(now) = rustix::fs::fstat(fd) {
            mode = Mode::from_raw_mode(now.st_mode);
        }
        if !mode.intersects(others) && unsaid(&format!("tightened: {shown}")) {
            tracing::warn!(
                "{shown} could be changed by your group or by others; gogo has removed \
                 that permission"
            );
        }
    }
    vet(shown, what, st.st_uid, mode, euid, kind)
}

/// The folder must be the user's and closed to group and others. `what` is what it is
/// called where its path is not to be named.
pub(super) fn vet(
    shown: &str,
    what: &str,
    uid: u32,
    mode: Mode,
    euid: u32,
    kind: Kind,
) -> anyhow::Result<()> {
    if uid != euid {
        // A cache can be thrown away, and one run of `sudo gogo` leaves it root's.
        let (or, alone) = match kind {
            Kind::Private => ("", ""),
            Kind::Cache => (
                ", or `chown` it back to yourself, or remove it",
                ". `chown` it back to yourself, or remove it",
            ),
        };
        return Err(folder_error(
            format!(
                "{shown} belongs to another user, and gogo keeps its files only in a folder \
                 that is yours: point {} at one that is{or}",
                kind.movers()
            ),
            format!("{what} belongs to another user{alone}"),
        ));
    }
    if mode.intersects(Mode::WGRP | Mode::WOTH) {
        return Err(folder_error(
            format!(
                "{shown} can be changed by your group or by others, and gogo keeps its files \
                 only in a folder that is yours alone. Run {}",
                kind.close(shown)
            ),
            format!(
                "{what} can be changed by your group or by others. Run {}",
                kind.close_it()
            ),
        ));
    }
    Ok(())
}

/// Walk to the folder at `path` and vet it: reached by component from `/` (or the
/// working directory, for a relative path), links followed only when trusted, the
/// folder at the end the user's and closed to group and others. `create` makes it
/// (and any missing parent, 0700) when it is not there; without it a missing one is
/// `None`. The handle is the only way in: nothing after this uses the path.
pub(super) fn open_folder(path: &std::path::Path, create: bool) -> anyhow::Result<Option<OwnedFd>> {
    open_folder_as(path, create, false)
}

/// [`open_folder`], or with `check`: nothing is made, but a missing folder is refused
/// where a creating walk would refuse it (a link to nothing on the way, a parent others
/// can change), so a save that follows can't fail for those.
pub(super) fn open_folder_as(
    path: &std::path::Path,
    create: bool,
    check: bool,
) -> anyhow::Result<Option<OwnedFd>> {
    open_folder_of(path, create, check, Kind::Private)
}

/// [`open_folder_as`] for a folder of `kind`.
pub(super) fn open_folder_of(
    path: &std::path::Path,
    create: bool,
    check: bool,
    kind: Kind,
) -> anyhow::Result<Option<OwnedFd>> {
    let shown = path.display();
    // An absolute path starts at `/`, whatever the working directory is.
    let (from, at) = if path.is_absolute() {
        ("/", PathBuf::from("/"))
    } else {
        (".", PathBuf::new())
    };
    let goal = Goal::Folder {
        create,
        check,
        shown: path,
        kind,
    };
    let start = open_dir(rustix::fs::CWD, std::path::Path::new(from), walk_flags())
        .map_err(|e| goal.io(e))?;
    let fd = match walk(start, at, parts_of(path), goal)? {
        Walked::Dir(fd) => fd,
        Walked::Missing => return Ok(None),
        Walked::Entry(_) => unreachable!("a folder walk ends at a folder"),
    };
    // The state dir keeps its own rule and advice, and is never changed, also where
    // a cache has it for a parent (the covers' under `GOGO_HOME`).
    let kind = if path == state_dir() {
        Kind::Private
    } else {
        kind
    };
    vet_folder(
        &fd,
        &shown.to_string(),
        kind.subject(),
        Me::get().euid,
        kind,
        matches!(kind, Kind::Cache),
    )?;
    Ok(Some(fd))
}

/// The state dir, opened once: every operation on the records (the lock, the read,
/// the temp file, the rename, the move aside) goes through this handle.
pub(super) struct StateDir {
    fd: OwnedFd,
}

impl StateDir {
    /// Walk to the state dir and vet it (see [`open_folder`]).
    pub(super) fn open(create: bool) -> anyhow::Result<Option<Self>> {
        Ok(open_folder(&state_dir(), create)?.map(|fd| Self { fd }))
    }

    /// There is a state dir (that can be trusted: one that can't is an error).
    pub(super) fn exists() -> anyhow::Result<bool> {
        Ok(Self::open(false)?.is_some())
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
        let path = super::State::path();
        Self::resolve_in(state.fd(), &state_dir(), &path, true)
    }

    /// Resolve the file `shown` (its folder is `dir`, at `at`) through the links on the
    /// way, by the same rules. `state_json` reads its failures as an unreadable
    /// state.json. A missing file is `exists: false`.
    pub(super) fn resolve_in(
        dir: &OwnedFd,
        at: &std::path::Path,
        shown: &std::path::Path,
        state_json: bool,
    ) -> anyhow::Result<Self> {
        let start = dir.try_clone()?;
        let first = shown.file_name().unwrap_or_default().to_os_string();
        let goal = Goal::Records { shown, state_json };
        match walk(start, at.to_path_buf(), vec![first], goal)? {
            Walked::Entry(mut store) => {
                // A folder walked through was opened to search, not to read: the
                // one holding the file is reopened, for the fsync of a save (if it
                // can't be read, the save is just not made durable).
                if let Ok(fd) = open_dir(
                    &store.dir,
                    std::path::Path::new("."),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                ) {
                    store.dir = fd;
                }
                Ok(store)
            }
            _ => unreachable!("a records walk ends at the file"),
        }
    }

    fn new(
        dir: OwnedFd,
        name: OsString,
        hops: usize,
        mode: Option<Mode>,
        ident: Option<(u64, u64)>,
    ) -> Self {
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
            ident,
        }
    }

    /// Open the file for reading without waiting (a FIFO that took its place
    /// never blocks) and without following a link that took its place.
    pub(super) fn open(&self) -> anyhow::Result<Option<std::fs::File>> {
        self.open_raw().map_err(io_err)
    }

    /// [`Store::open`] with the errno left to the caller (a file that isn't state.json
    /// words its own errors).
    pub(super) fn open_raw(&self) -> Result<Option<std::fs::File>, Errno> {
        self.open_with(OFlags::RDONLY)
    }

    /// [`Store::open_raw`] for writing, to empty the file through the handle. Opening
    /// changes nothing: the caller checks what was opened before it writes.
    pub(super) fn open_write_raw(&self) -> Result<Option<std::fs::File>, Errno> {
        self.open_with(OFlags::WRONLY)
    }

    fn open_with(&self, access: OFlags) -> Result<Option<std::fs::File>, Errno> {
        match rustix::fs::openat(
            &self.dir,
            self.name.as_os_str(),
            access | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => {
                // What was opened is what the walk looked at (the lock is advisory).
                let now = rustix::fs::fstat(&fd)?;
                if self.ident != Some((now.st_dev as u64, now.st_ino as u64)) {
                    return Err(Errno::STALE);
                }
                Ok(Some(fd.into()))
            }
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e),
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

    fn me(euid: u32, gid: u32) -> Me {
        Me {
            euid,
            gid,
            overflow: None,
        }
    }

    fn holder(uid: u32, gid: u32, mode: rustix::fs::RawMode) -> Holder {
        Holder {
            uid,
            gid,
            mode: Mode::from_raw_mode(mode),
        }
    }

    #[test]
    fn the_state_dir_must_be_the_users_and_closed() {
        let ok = |uid, mode| {
            vet(
                "/s",
                "it",
                uid,
                Mode::from_raw_mode(mode),
                1000,
                Kind::Private,
            )
        };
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
        let m = me(1000, 1000);
        for mode in [0o700, 0o755, 0o750] {
            assert!(holder(1000, 5, mode).private(m) && holder(0, 0, mode).private(m));
            assert!(!holder(4242, 5, mode).private(m), "someone else's");
        }
        for mode in [0o770, 0o707, 0o777, 0o1777, 0o1770] {
            assert!(!holder(1000, 1000, mode).private(m), "{mode:o} is shared");
        }
        // Sticky and ours (or root's): fine for a directory that is ours or root's.
        assert!(holder(0, 0, 0o1777).keeps(m, 1000));
        assert!(holder(1000, 5, 0o1777).keeps(m, 0));
        assert!(
            !holder(0, 0, 0o1777).keeps(m, 4242),
            "their directory in /tmp"
        );
        assert!(!holder(0, 0, 0o777).keeps(m, 1000), "shared, not sticky");
        assert!(
            !holder(4242, 5, 0o1777).keeps(m, 1000),
            "their sticky directory"
        );
        assert!(
            holder(1000, 5, 0o700).keeps(m, 4242),
            "private: nothing else to check"
        );
    }

    #[test]
    fn a_file_a_link_leads_to_must_be_the_users_in_a_folder_that_keeps_it() {
        let m = me(1000, 1000);
        assert!(holder(1000, 5, 0o700).holds_file(m, 1000));
        assert!(
            holder(0, 0, 0o1777).holds_file(m, 1000),
            "sticky /tmp, their own file"
        );
        assert!(
            !holder(1000, 5, 0o700).holds_file(m, 4242),
            "someone else's file"
        );
        assert!(
            !holder(1000, 5, 0o700).holds_file(m, 0),
            "root's file is not a secret of the user's"
        );
        assert!(
            !holder(0, 0, 0o777).holds_file(m, 1000),
            "shared, not sticky"
        );
        assert!(
            !holder(4242, 5, 0o1777).holds_file(m, 1000),
            "someone else's sticky folder"
        );
    }

    #[test]
    fn a_secret_in_a_sticky_folder_needs_a_real_owner_of_the_folder() {
        let ns = Me {
            overflow: Some(65534),
            ..me(1000, 1000)
        };
        // The overflow uid may own /tmp for the walk, but not hold a secret in it.
        assert!(holder(65534, 0, 0o1777).keeps(ns, 1000));
        assert!(!holder(65534, 0, 0o1777).holds_file(ns, 1000));
        assert!(holder(0, 0, 0o1777).holds_file(ns, 1000));
        assert!(holder(1000, 0, 0o1777).holds_file(ns, 1000));
        // Nor a plain private one: the overflow uid never owns a folder holding a secret.
        assert!(
            holder(65534, 0, 0o755).private(ns) && !holder(65534, 0, 0o755).holds_file(ns, 1000)
        );
        assert!(
            holder(0, 0, 0o755).holds_file(ns, 1000) && holder(1000, 0, 0o700).holds_file(ns, 1000)
        );
        assert!(
            !holder(0, 0, 0o777).holds_file(ns, 1000),
            "shared, not sticky"
        );
    }

    #[test]
    fn only_a_per_user_group_may_write_a_folder_on_the_way() {
        // A umask of 002 with a per-user group: group number = user number.
        let m = me(1000, 1000);
        assert!(holder(1000, 1000, 0o775).keeps(m, 1000));
        assert!(holder(1000, 1000, 0o775).holds_link(m, 1000));
        assert!(!holder(1000, 1000, 0o775).private(m));
        // Another user's entry in it, other-writable, or someone else's folder.
        assert!(!holder(1000, 1000, 0o775).keeps(m, 4242));
        assert!(!holder(1000, 1000, 0o775).holds_link(m, 0));
        assert!(!holder(1000, 1000, 0o777).keeps(m, 1000));
        assert!(!holder(4242, 1000, 0o775).keeps(m, 1000));
        // A shared primary group (`users`): not the user's alone.
        let shared = me(1000, 100);
        assert!(!holder(1000, 100, 0o775).keeps(shared, 1000));
        assert!(!holder(1000, 100, 0o775).holds_link(shared, 1000));
        // The folder's group is one the user only holds for a while (`newgrp`).
        assert!(!holder(1000, 77, 0o775).keeps(m, 1000));
    }

    #[test]
    fn root_in_a_user_namespace_is_the_overflow_uid() {
        let id = "         0          0 4294967295\n";
        let overflow = Some("65534\n");
        assert_eq!(overflow_in_userns(id, overflow), None, "a normal host");
        assert_eq!(overflow_in_userns("1000 1000 1\n", overflow), Some(65534));
        assert_eq!(
            overflow_in_userns("0 1000 1\n", Some("12345\n")),
            Some(12345)
        );
        assert_eq!(overflow_in_userns("0 100000 65536\n", None), Some(65534));
        // Two lines, or a partial identity map, are not the identity.
        assert_eq!(
            overflow_in_userns("0 0 1000\n2000 2000 1\n", overflow),
            Some(65534)
        );
        assert_eq!(overflow_in_userns("0 0 1000\n", overflow), Some(65534));
        // Nothing to go by: no trust.
        assert_eq!(overflow_in_userns("", overflow), None);
        assert_eq!(overflow_in_userns("garbage", overflow), None);
        assert_eq!(overflow_in_userns("1 2\n", overflow), None);
        // `mine` counts it only when it was found.
        let ns = Me {
            overflow: Some(65534),
            ..me(1000, 1000)
        };
        assert!(ns.mine(65534) && ns.mine(0) && ns.mine(1000) && !ns.mine(4242));
        assert!(
            !me(1000, 1000).mine(65534),
            "a real nobody on a normal host"
        );
    }

    #[test]
    fn the_overflow_uid_owns_folders_but_never_links_or_names_in_a_sticky_one() {
        // In a user namespace every unmapped uid, other users' too, is 65534.
        let ns = Me {
            overflow: Some(65534),
            ..me(1000, 1000)
        };
        // `/` and `/home` (root's outside): fine as owners of a plain folder.
        assert!(holder(65534, 0, 0o755).private(ns));
        assert!(holder(65534, 0, 0o755).keeps(ns, 1000));
        // Sticky and overflow-owned (1755): other users' too, so not private.
        assert!(!holder(65534, 0, 0o1755).private(ns));
        assert!(!holder(65534, 0, 0o1755).holds_link(ns, 1000));
        assert!(holder(65534, 0, 0o1755).keeps(ns, 1000));
        assert!(!holder(65534, 0, 0o1755).keeps(ns, 65534));
        // The user's and root's own sticky folders are still private without write bits.
        assert!(holder(1000, 0, 0o1755).private(ns) && holder(0, 0, 0o1755).private(ns));
        // Sticky `/tmp` (overflow-owned): the user's and root's entries only.
        assert!(holder(65534, 0, 0o1777).keeps(ns, 1000));
        assert!(holder(65534, 0, 0o1777).keeps(ns, 0));
        assert!(
            !holder(65534, 0, 0o1777).keeps(ns, 65534),
            "someone's folder in /tmp"
        );
        // A link: never the overflow uid's, not even in a private folder.
        assert!(holder(1000, 1000, 0o700).holds_link(ns, 1000));
        assert!(holder(1000, 1000, 0o700).holds_link(ns, 0));
        assert!(!holder(1000, 1000, 0o700).holds_link(ns, 65534));
        assert!(!holder(65534, 0, 0o755).holds_link(ns, 65534));
        assert!(ns.mine(65534) && !ns.real_mine(65534));
    }
}
