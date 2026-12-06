//! Where state.json really is (`docs/design/06` §2): resolved once per read or save,
//! under the state lock, and then used through a directory handle, so a link or a
//! directory swapped meanwhile can't send a read or the rename somewhere else.
//!
//! A state.json that is a symlink (a dotfile manager's) is followed only when it
//! can't be someone else's doing: gogo's state dir is private to the user (not
//! group- or other-writable) and every link on the way belongs to the user. Anyone
//! else who can create names in the state dir could otherwise point state.json at a
//! file of the user's and have the next save replace it.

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
        "{} is a link, and gogo follows one only when its folder {} is private to you and \
         every link is yours ({why}). Make the folder private (`chmod 700`) or replace the \
         link with the file itself; `gogo verify --rebuild --reset-records` moves the link \
         aside",
        State::path().display(),
        state_dir().display()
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

impl Store {
    /// Resolve state.json. A missing file is `exists: false` in the state dir.
    /// The caller holds the state lock (which keeps other gogo processes out; it
    /// is advisory, so everything after this goes through `dir`).
    pub(super) fn resolve() -> anyhow::Result<Self> {
        let euid = rustix::process::geteuid().as_raw();
        let mut dir = rustix::fs::openat(
            rustix::fs::CWD,
            state_dir(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io_err)?;
        let mut name = State::path().file_name().unwrap_or_default().to_os_string();
        let mut hops = 0usize;
        loop {
            let st = match rustix::fs::statat(&dir, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(st) => st,
                Err(Errno::NOENT) if hops == 0 => return Ok(Self::new(dir, name, hops, None)),
                Err(Errno::NOENT | Errno::NOTDIR) => {
                    return Err(unreadable("is a link to nothing"));
                }
                Err(e) => return Err(io_err(e)),
            };
            match FileType::from_raw_mode(st.st_mode) {
                FileType::RegularFile => {
                    let mode = Mode::from_raw_mode(st.st_mode) & PERMS;
                    return Ok(Self::new(dir, name, hops, Some(mode)));
                }
                FileType::Symlink => {}
                _ => return Err(unreadable("is not a regular file")),
            }
            if hops == 0 {
                let d = rustix::fs::fstat(&dir).map_err(io_err)?;
                if d.st_uid != euid
                    || Mode::from_raw_mode(d.st_mode).intersects(Mode::WGRP | Mode::WOTH)
                {
                    return Err(refused("the folder can be changed by others"));
                }
            }
            hops += 1;
            if hops > MAX_HOPS {
                return Err(unreadable("is a chain of too many links"));
            }
            if st.st_uid != euid {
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
            let Some(file) = target.file_name() else {
                return Err(unreadable(
                    "is a link to something that is not a regular file",
                ));
            };
            name = file.to_os_string();
            // Relative to the link's own directory; an absolute target ignores it.
            if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
                dir = open_dir(&dir, parent).map_err(|e| match e {
                    Errno::NOENT | Errno::NOTDIR => unreadable("is a link to nothing"),
                    e => io_err(e),
                })?;
            }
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
    /// 0600, never through a link. A leftover from an interrupted save is removed
    /// once (an unlink never follows a link; a directory is refused) and the create
    /// retried once. The caller holds the state lock.
    pub(super) fn create_temp(&self) -> anyhow::Result<std::fs::File> {
        let shown = std::path::Path::new(&self.tmp).display();
        let open = || {
            rustix::fs::openat(
                &self.dir,
                self.tmp.as_os_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
        };
        let fd = match open() {
            Err(Errno::EXIST) => {
                rustix::fs::unlinkat(&self.dir, self.tmp.as_os_str(), AtFlags::empty()).map_err(
                    |e| {
                        anyhow::anyhow!(
                            "could not remove the leftover {shown} ({})",
                            std::io::Error::from(e)
                        )
                    },
                )?;
                open()
            }
            other => other,
        }
        .map_err(|e| anyhow::anyhow!("could not create {shown} ({})", std::io::Error::from(e)))?;
        if let Some(mode) = self.mode {
            rustix::fs::fchmod(&fd, mode).map_err(std::io::Error::from)?;
        }
        Ok(fd.into())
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
