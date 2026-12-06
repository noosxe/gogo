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
//! next save replace it. The directory that holds the file itself is not checked:
//! linking state.json into a shared directory hands its contents to whoever can write
//! there.

use std::ffi::OsString;
use std::os::fd::OwnedFd;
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
        "{} is a link, and gogo follows one only when every link is yours and the folder \
         holding it is private to you ({why}). Make the folder private (`chmod 700`) or \
         replace the link with the file itself; `gogo verify --rebuild --reset-records` \
         moves the link aside",
        State::path().display()
    )))
}

fn open_dir(at: &OwnedFd, path: &std::path::Path) -> Result<OwnedFd, Errno> {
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

impl Store {
    /// Resolve state.json. A missing file is `exists: false` in the state dir.
    /// The caller holds the state lock (which keeps other gogo processes out; it
    /// is advisory, so everything after this goes through `dir`).
    pub(super) fn resolve() -> anyhow::Result<Self> {
        use std::collections::VecDeque;
        use std::path::Component;

        let euid = rustix::process::geteuid().as_raw();
        let mine = |uid: u32| uid == euid || uid == 0;
        let mut dir = rustix::fs::openat(
            rustix::fs::CWD,
            state_dir(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_err)?;
        let first = State::path().file_name().unwrap_or_default().to_os_string();
        // The components still to walk; a link's target goes in front of them.
        let mut todo: VecDeque<OsString> = VecDeque::from([first]);
        let mut hops = 0usize;
        while let Some(name) = todo.pop_front() {
            let last = todo.is_empty();
            // `/` and `..` are walked as names of their own (a name never has a `/`).
            if name == "/" {
                dir = open_dir(&dir, std::path::Path::new("/")).map_err(io_err)?;
                continue;
            }
            let st = match rustix::fs::statat(&dir, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) => st,
                Err(Errno::NOENT) if hops == 0 => return Ok(Self::new(dir, name, hops, None)),
                Err(Errno::NOENT | Errno::NOTDIR) => {
                    return Err(unreadable("is a link to nothing"));
                }
                Err(e) => return Err(io_err(e)),
            };
            match FileType::from_raw_mode(st.st_mode) {
                FileType::RegularFile if last => {
                    let mode = Mode::from_raw_mode(st.st_mode) & PERMS;
                    return Ok(Self::new(dir, name, hops, Some(mode)));
                }
                FileType::Directory if !last => {
                    dir = rustix::fs::openat(
                        &dir,
                        name.as_os_str(),
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(|e| match e {
                        Errno::LOOP | Errno::NOENT | Errno::NOTDIR => {
                            refused("a folder changed while it was read")
                        }
                        e => io_err(e),
                    })?;
                    continue;
                }
                FileType::Symlink => {}
                _ => return Err(unreadable("is not a regular file")),
            }
            // A link: the folder that holds it must be one only we (or root) can
            // change, and the link must be ours, or someone could have put it there.
            let d = rustix::fs::fstat(&dir).map_err(io_err)?;
            if !mine(d.st_uid) || Mode::from_raw_mode(d.st_mode).intersects(Mode::WGRP | Mode::WOTH)
            {
                return Err(refused("a folder holding a link can be changed by others"));
            }
            hops += 1;
            if hops > MAX_HOPS {
                return Err(unreadable("is a chain of too many links"));
            }
            if !mine(st.st_uid) {
                return Err(refused("a link belongs to someone else"));
            }
            let raw = rustix::fs::readlinkat(&dir, name.as_os_str(), Vec::new()).map_err(io_err)?;
            // The link read is the one that was checked.
            let again = rustix::fs::statat(&dir, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW)
                .map_err(io_err)?;
            if (again.st_dev, again.st_ino, again.st_uid) != (st.st_dev, st.st_ino, st.st_uid) {
                return Err(refused("a link changed while it was read"));
            }
            let target = PathBuf::from(OsString::from_vec(raw.into_bytes()));
            let parts: Vec<OsString> = target
                .components()
                .filter_map(|c| match c {
                    Component::RootDir => Some(OsString::from("/")),
                    Component::ParentDir => Some(OsString::from("..")),
                    Component::Normal(n) => Some(n.to_os_string()),
                    _ => None,
                })
                .collect();
            if parts.last().is_none_or(|l| l == "/" || l == "..") {
                return Err(unreadable(
                    "is a link to something that is not a regular file",
                ));
            }
            for part in parts.into_iter().rev() {
                todo.push_front(part);
            }
        }
        Err(unreadable("is not a regular file"))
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
