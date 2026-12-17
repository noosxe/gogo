//! A private folder of gogo's, reached the way the state dir is (`docs/design/06` §2):
//! its path is walked once, by component, from `/` (links followed only when they can
//! be trusted), the folder at the end must be the user's and closed to group and
//! others, and every read, write, lock and removal after that goes through the one
//! handle by name, never through the path again. Someone who can create names in a
//! shared parent (`/tmp`) can then not point the path at a folder of the user's.
//!
//! Used for the files that live beside the records (the saved sign-in, the desktop
//! app's own settings) and for the caches.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

use super::store::{
    Kind, Store, folder_error, open_folder, open_folder_as, open_folder_of, unsaid, vet_folder,
};

/// How many names a write tries for its temp file before it gives up.
const TEMP_TRIES: u32 = 8;

/// How many folders below its top [`PrivateDir::remove_tree`] goes into.
const MAX_DEPTH: usize = 64;

/// A folder that is the user's, closed to group and others, and reached by a walk
/// that someone else could not redirect. See the module's docs.
pub struct PrivateDir {
    fd: OwnedFd,
    shown: PathBuf,
    kind: Kind,
}

impl PrivateDir {
    /// Walk to `path` and vet it. `create` makes it (and any missing parent, 0700)
    /// when it is not there; without it a missing folder is `None`. A folder that
    /// can't be trusted is an error that says how to put it right.
    pub fn open(path: &Path, create: bool) -> anyhow::Result<Option<Self>> {
        let path = folder_path(path);
        Ok(open_folder(path, create)?.map(|fd| Self {
            fd,
            shown: path.to_path_buf(),
            kind: Kind::Private,
        }))
    }

    /// [`PrivateDir::open`] for a cache folder: the same walk and the same vet, with
    /// advice that fits a cache. One of the user's that group or others can write is
    /// closed to them and used, unless it is the state dir.
    pub fn open_cache(path: &Path, create: bool) -> anyhow::Result<Option<Self>> {
        let path = folder_path(path);
        Ok(
            open_folder_of(path, create, false, Kind::Cache)?.map(|fd| Self {
                fd,
                shown: path.to_path_buf(),
                kind: Kind::Cache,
            }),
        )
    }

    /// The folder `name` in this one, through this handle: never through a link, and
    /// vetted like the folder at the end of a walk (the user's, closed to group and
    /// others; a cache's is closed by gogo where it is the user's). Whoever can write in
    /// it can swap a file in it for one of their own, and gogo would read that as what it
    /// saved. `create` makes it (0700) when it is not there; without it a missing one is
    /// `None`.
    pub fn sub(&self, name: &str, create: bool) -> anyhow::Result<Option<Self>> {
        let shown = self.shown.join(name);
        // Without a path: the name in the folder above is not one.
        let what = match self.kind {
            Kind::Cache => format!("the `{name}` folder of the gogo cache"),
            Kind::Private => format!("the `{name}` folder of gogo's"),
        };
        let failed = |e: Errno| {
            let e = io::Error::from(e);
            folder_error(
                format!("could not open {} ({e})", shown.display()),
                format!("could not open {what} ({e})"),
            )
        };
        single_name(name)?;
        if create {
            match rustix::fs::mkdirat(&self.fd, name, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(failed(e)),
            }
        }
        let fd = match open_below(&self.fd, name) {
            Ok(fd) => fd,
            Err(Errno::NOENT) if !create => return Ok(None),
            Err(Errno::NOTDIR | Errno::LOOP) => {
                let why = "is a link or not a folder, and gogo will not follow it. Remove it and \
                           run again";
                return Err(folder_error(
                    format!("{} {why}", shown.display()),
                    format!("{what} {why}"),
                ));
            }
            Err(e) => return Err(failed(e)),
        };
        vet_folder(
            &fd,
            &shown.display().to_string(),
            &what,
            rustix::process::geteuid().as_raw(),
            self.kind,
            matches!(self.kind, Kind::Cache),
        )?;
        Ok(Some(Self {
            fd,
            shown,
            kind: self.kind,
        }))
    }

    /// The names in this folder, those that are text.
    pub fn names(&self) -> io::Result<Vec<String>> {
        Ok(entries(&self.fd)?
            .into_iter()
            .filter_map(|n| n.into_string().ok())
            .collect())
    }

    /// When the regular file `name` was last written; `None` when there is none (a
    /// link is not one). Needs no permission to read it.
    pub fn modified(&self, name: &str) -> Option<std::time::SystemTime> {
        let st = rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        let wide = Mode::from_raw_mode(st.st_mode).intersects(Mode::WGRP | Mode::WOTH);
        if !rustix::fs::FileType::from_raw_mode(st.st_mode).is_file()
            || !self.takes(st.st_uid, wide, rustix::process::geteuid().as_raw())
        {
            return None;
        }
        // The fields' types differ between platforms.
        let since = Duration::new(
            u64::try_from(st.st_mtime as i64).ok()?,
            st.st_mtime_nsec as u32,
        );
        UNIX_EPOCH.checked_add(since)
    }

    /// Whether a file here, `uid`'s and `wide` (group or others can write it), is
    /// read as what gogo saved. In a cache it must be the user's and closed to the
    /// others: they could have rewritten it, or may still hold it open (so closing it
    /// now would not do). The next save puts a new file in its place. Elsewhere the
    /// walk's rules stand alone.
    fn takes(&self, uid: u32, wide: bool, me: u32) -> bool {
        !matches!(self.kind, Kind::Cache) || (uid == me && !wide)
    }

    /// Remove `name` and everything in it. Nothing is followed: a link or a file at
    /// `name`, or anywhere below, is removed itself. A folder on another filesystem
    /// than `name`'s (a mount), or more than [`MAX_DEPTH`] folders down, is left and
    /// reported. No entry is no error. The first failure is returned after the rest
    /// were tried.
    pub fn remove_tree(&self, name: &str) -> io::Result<()> {
        single_name(name).map_err(io::Error::other)?;
        let name = CString::new(name)?;
        remove_below(&self.fd, &name, None, 0)
    }

    /// Vet `path` as [`PrivateDir::open`] with `create` would, but make nothing: a
    /// missing folder is `None` only where a save could make it (a link to nothing on
    /// the way, or a parent others can change, is refused as a save would).
    pub fn check(path: &Path) -> anyhow::Result<Option<Self>> {
        let path = folder_path(path);
        Ok(open_folder_as(path, false, true)?.map(|fd| Self {
            fd,
            shown: path.to_path_buf(),
            kind: Kind::Private,
        }))
    }

    /// The path this was opened at (for messages; nothing is opened by it).
    pub fn shown(&self) -> &Path {
        &self.shown
    }

    /// The first `max` bytes of the regular file `name`, `None` when there is none.
    /// A link, or anything that is not a regular file (a FIFO never blocks), is an
    /// error. In a cache, a file someone else could have written is `None` too
    /// ([`PrivateDir::takes`]).
    pub fn read_head(&self, name: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
        self.read_head_of(name, max, rustix::process::geteuid().as_raw())
    }

    /// [`PrivateDir::read_head`] by the user `me`.
    fn read_head_of(&self, name: &str, max: usize, me: u32) -> io::Result<Option<Vec<u8>>> {
        Ok(self.read_head_dated_of(name, max, me)?.map(|(raw, _)| raw))
    }

    /// [`PrivateDir::read_head`] with the file's modification time, both from the one
    /// open file: the date is that of the bytes read, whatever happens to the name.
    /// (Writers replace a file by renaming a new one over it, never in place, so an
    /// open file keeps the bytes and the date it had.)
    pub fn read_head_dated(
        &self,
        name: &str,
        max: usize,
    ) -> io::Result<Option<(Vec<u8>, std::time::SystemTime)>> {
        self.read_head_dated_of(name, max, rustix::process::geteuid().as_raw())
    }

    fn read_head_dated_of(
        &self,
        name: &str,
        max: usize,
        me: u32,
    ) -> io::Result<Option<(Vec<u8>, std::time::SystemTime)>> {
        let fd = match rustix::fs::openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let file = std::fs::File::from(fd);
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{name} is not a regular file"),
            ));
        }
        if !self.takes(meta.uid(), meta.mode() & 0o022 != 0, me) {
            return Ok(None);
        }
        let modified = meta.modified()?;
        let mut raw = Vec::new();
        file.take(max as u64).read_to_end(&mut raw)?;
        Ok(Some((raw, modified)))
    }

    /// Replace the file `name` with `bytes`, atomically: see [`write_atomic_in`].
    pub fn write_atomic(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        write_atomic_in(&self.fd, OsStr::new(name), bytes)
    }

    /// [`PrivateDir::write_atomic`] with the file's modification time set to `mtime`
    /// before it is put in place (a cached copy that dates from a given moment).
    pub fn write_atomic_with(
        &self,
        name: &str,
        bytes: &[u8],
        mtime: std::time::SystemTime,
    ) -> io::Result<()> {
        let name = OsStr::new(name);
        write_atomic_named(&self.fd, name, bytes, Some(mtime), || temp_name(name))
    }

    /// Set the modification time of the regular file `name` to `mtime`, through this
    /// handle: a link at `name` is not followed (an error), and so is anything that is
    /// not a regular file. No file is an error of kind `NotFound`.
    pub fn touch(&self, name: &str, mtime: std::time::SystemTime) -> io::Result<()> {
        // Setting a time by `futimens` needs the user the file belongs to, not write
        // access, so a read-only (0400) file opened for reading can be dated. A file
        // that can't be read (0200) is opened for writing instead, and so is one whose
        // system wants write access for it. The second open may reach a different file
        // than the first (a name swapped in between), which is safe: both are `openat`
        // on the vetted folder's handle with `O_NOFOLLOW`, the time is set only through
        // the handle that was checked to be a regular file, and an explicit time
        // requires that the file is the user's own. When both fail, the error of a
        // refused time (the more specific one) is returned over that of a refused open.
        let mut last = None;
        for access in [OFlags::RDONLY, OFlags::WRONLY] {
            let fd = match rustix::fs::openat(
                &self.fd,
                name,
                access | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => fd,
                Err(Errno::ACCESS) => {
                    last.get_or_insert_with(|| io::Error::from(Errno::ACCESS));
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let file = std::fs::File::from(fd);
            if !file.metadata()?.is_file() {
                return Err(io::Error::other(format!("{name} is not a regular file")));
            }
            match file.set_modified(mtime) {
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => last = Some(e),
                done => return done,
            }
        }
        Err(last.unwrap_or_else(|| io::Error::from(Errno::ACCESS)))
    }

    /// Sync the folder itself, so that a file [`write_atomic`](Self::write_atomic)
    /// replaced is replaced on disk too: for a write that must be on disk before
    /// something else is done.
    pub fn sync(&self) -> io::Result<()> {
        rustix::fs::fsync(&self.fd).map_err(io::Error::from)
    }

    /// Remove the entry `name` (a link is removed itself). No entry is no error.
    pub fn remove_file(&self, name: &str) -> io::Result<()> {
        match rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// `name` is a link (not followed).
    pub fn is_link(&self, name: &str) -> bool {
        rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|st| rustix::fs::FileType::from_raw_mode(st.st_mode).is_symlink())
    }

    /// `name` is a folder, or a link to one (to choose a message: nothing is read or
    /// written through the answer).
    pub fn is_folder_following(&self, name: &str) -> bool {
        rustix::fs::statat(&self.fd, name, AtFlags::empty())
            .is_ok_and(|st| rustix::fs::FileType::from_raw_mode(st.st_mode).is_dir())
    }

    /// `name` is a folder (not a link to one).
    pub fn is_folder(&self, name: &str) -> bool {
        rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|st| rustix::fs::FileType::from_raw_mode(st.st_mode).is_dir())
    }

    /// Remove the plain files in this folder that the user owns and `ours` names.
    /// Nothing is followed and nothing below the folder is entered; a link or a file
    /// of someone else's stays. The first failure is returned after the rest were tried.
    pub fn remove_own_files(&self, ours: impl Fn(&str) -> bool) -> io::Result<()> {
        self.remove_own_files_by(ours, |name| {
            rustix::fs::unlinkat(&self.fd, name, AtFlags::empty())
        })
    }

    /// [`PrivateDir::remove_own_files`] with the removal given (for the tests).
    fn remove_own_files_by(
        &self,
        ours: impl Fn(&str) -> bool,
        mut unlink: impl FnMut(&str) -> Result<(), Errno>,
    ) -> io::Result<()> {
        let euid = rustix::process::geteuid().as_raw();
        let mut failed = Ok(());
        for name in &self.names()? {
            if !ours(name) {
                continue;
            }
            let Ok(st) = rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            if rustix::fs::FileType::from_raw_mode(st.st_mode) != rustix::fs::FileType::RegularFile
                || st.st_uid != euid
            {
                continue;
            }
            match unlink(name) {
                Ok(()) | Err(Errno::NOENT) => {}
                Err(e) => failed = failed.and(Err(e.into())),
            }
        }
        failed
    }

    /// The first `max` bytes of the file `name`, which may be a link: followed only
    /// when it can be trusted (the rules of state.json). `None` when there is no file;
    /// one larger than `max`, or that is not a regular file, is an error. Its
    /// failures are plain errors that name the file.
    ///
    /// The file is a secret: one of the user's that group or others can read is closed to
    /// them through the open handle, never by path ([`close_secret`]), and said once;
    /// where that can't be done it is said once and the file is still read.
    pub(crate) fn read_linked(&self, name: &str, max: u64) -> anyhow::Result<Option<Vec<u8>>> {
        self.read_linked_of(name, max, rustix::process::geteuid().as_raw())
    }

    /// [`PrivateDir::read_linked`] by the user `me`.
    fn read_linked_of(&self, name: &str, max: u64, me: u32) -> anyhow::Result<Option<Vec<u8>>> {
        let shown = self.shown.join(name);
        // A save in another process may rename a new file in between the walk and the
        // open (the read takes no lock): the file is then not the one looked at. Look
        // again once.
        let mut tries = 0;
        let (store, file) = loop {
            let store = self.resolve(name)?;
            if !store.exists {
                return Ok(None);
            }
            match store.open_raw() {
                Ok(Some(file)) => break (store, file),
                Ok(None) => return Ok(None),
                Err(Errno::STALE) if tries == 0 => tries += 1,
                Err(e) => {
                    return Err(anyhow::anyhow!(
                        "{} could not be read ({})",
                        shown.display(),
                        io::Error::from(e)
                    ));
                }
            }
        };
        drop(store);
        let too_big = || anyhow::anyhow!("{} is larger than {max} bytes", shown.display());
        let meta = file.metadata()?;
        anyhow::ensure!(meta.is_file(), "{} is not a regular file", shown.display());
        match close_secret(&file, me) {
            Ok(Closed::Done) if unsaid(&format!("closed: {}", shown.display())) => {
                tracing::warn!(
                    "{} could be read by your group or by others; gogo has removed that \
                     permission",
                    shown.display()
                );
            }
            Ok(Closed::Left) if unsaid(&format!("open: {}", shown.display())) => {
                tracing::warn!(
                    "{} can be read by your group or by others, and gogo can't change that: \
                     run `chmod 600` on it",
                    shown.display()
                );
            }
            Ok(Closed::Linked) if unsaid(&format!("linked: {}", shown.display())) => {
                tracing::warn!(
                    "{} can be read by your group or by others, and it has more than one name, \
                     so gogo did not change its permissions: remove the extra name, or copy \
                     the tokens to a file of their own",
                    shown.display()
                );
            }
            _ => {}
        }
        if meta.len() > max {
            return Err(too_big());
        }
        let mut raw = Vec::new();
        file.take(max + 1).read_to_end(&mut raw)?;
        if raw.len() as u64 > max {
            return Err(too_big());
        }
        Ok(Some(raw))
    }

    /// Empty the file `name`, which may be a link followed only when it can be trusted
    /// (the rules of [`PrivateDir::read_linked`]): the file's contents are cut to nothing
    /// through the open handle, and only when it is a regular file of the user's with no
    /// other name. Nothing else is touched; the link itself stays for the caller to
    /// remove. A link that can't be trusted is an error and nothing is opened.
    pub(crate) fn empty_linked(&self, name: &str, max: u64) -> anyhow::Result<Emptied> {
        self.empty_linked_of(name, max, rustix::process::geteuid().as_raw())
    }

    /// Where the link `name` points, as written in it (not followed); `None` when `name`
    /// is not a link. For a message: nothing is read or written through the answer.
    pub(crate) fn link_target(&self, name: &str) -> Option<PathBuf> {
        let target = rustix::fs::readlinkat(&self.fd, name, Vec::new()).ok()?;
        let target = PathBuf::from(OsString::from_vec(target.into_bytes()));
        Some(self.shown.join(target))
    }

    /// [`PrivateDir::empty_linked`] by the user `me`.
    fn empty_linked_of(&self, name: &str, max: u64, me: u32) -> anyhow::Result<Emptied> {
        let shown = self.shown.join(name);
        let mut tries = 0;
        let file = loop {
            let store = self.resolve(name)?;
            if !store.exists {
                return Ok(Emptied::Missing);
            }
            match store.open_write_raw() {
                Ok(Some(file)) => break file,
                Ok(None) => return Ok(Emptied::Missing),
                Err(Errno::STALE) if tries == 0 => tries += 1,
                // A FIFO nobody reads, or a device with nothing behind it: not a file.
                Err(Errno::NXIO) => return Ok(Emptied::NotTheirs),
                // Not writable to the user (a read-only file or mount): left as it is.
                Err(Errno::ACCESS | Errno::PERM | Errno::ROFS) => return Ok(Emptied::Left),
                Err(e) => {
                    return Err(anyhow::anyhow!(
                        "{} could not be opened ({})",
                        shown.display(),
                        io::Error::from(e)
                    ));
                }
            }
        };
        let st = rustix::fs::fstat(&file)?;
        if !rustix::fs::FileType::from_raw_mode(st.st_mode).is_file() || st.st_uid != me {
            return Ok(Emptied::NotTheirs);
        }
        if st.st_nlink != 1 {
            return Ok(Emptied::MoreNames);
        }
        // Something much bigger than what gogo keeps there is not its file.
        if u64::try_from(st.st_size).is_ok_and(|n| n > max) {
            return Ok(Emptied::TooBig);
        }
        match rustix::fs::ftruncate(&file, 0) {
            Ok(()) => {
                // On disk before the caller removes the link (best effort).
                let _ = rustix::fs::fsync(&file);
                Ok(Emptied::Done)
            }
            Err(Errno::ACCESS | Errno::PERM | Errno::ROFS) => Ok(Emptied::Left),
            Err(e) => Err(anyhow::anyhow!(
                "{} could not be emptied ({})",
                shown.display(),
                io::Error::from(e)
            )),
        }
    }

    /// Replace the file `name` with `bytes`, atomically ([`write_atomic_in`]): when
    /// `name` is a link that can be trusted it stays one and its target gets the write.
    /// The new file is 0600 whatever the old one was; `true` when the old one was open
    /// to group or others.
    pub(crate) fn write_linked(&self, name: &str, bytes: &[u8]) -> anyhow::Result<bool> {
        let store = self.resolve(name)?;
        let wider = store.mode.is_some_and(|m| m.bits() & 0o077 != 0);
        write_atomic_in(&store.dir, &store.name, bytes).map_err(|e| {
            anyhow::anyhow!(
                "{} could not be written ({e})",
                self.shown.join(name).display()
            )
        })?;
        Ok(wider)
    }

    /// Resolve `name` as a read or write would, and refuse what they would refuse (a link
    /// that can't be trusted, one to nothing); a missing file is fine. Reads and writes
    /// nothing.
    pub(crate) fn check_file(&self, name: &str) -> anyhow::Result<()> {
        self.resolve(name).map(|_| ())
    }

    fn resolve(&self, name: &str) -> anyhow::Result<Store> {
        Store::resolve_in(&self.fd, &self.shown, &self.shown.join(name), false)
    }

    /// The lock file `name` here (see [`lock_file_in`]).
    pub(crate) fn lock_file(&self, name: &str) -> anyhow::Result<std::fs::File> {
        lock_file_in(&self.fd, name, &self.shown.join(name))
    }
}

/// `name` is one entry of a folder, not a path.
pub(super) fn single_name(name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !matches!(name, "" | "." | "..") && !name.contains('/'),
        "{name:?} is not a file name"
    );
    Ok(())
}

/// Open the folder `name` in `dir`, not through a link.
fn open_below(dir: &OwnedFd, name: impl rustix::path::Arg) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

/// The names in `dir`, read through a fresh handle: a dup of `dir` would share its
/// read position, and a second read would be handed a stream already consumed.
fn entries(dir: &OwnedFd) -> io::Result<Vec<CString>> {
    let fresh = open_below(dir, ".")?;
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::new(fresh)? {
        let entry = entry?;
        let name = entry.file_name();
        if name != c"." && name != c".." {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// [`PrivateDir::remove_tree`] of `name` in `parent`, `depth` folders below the top of
/// the tree, which is on the device `dev` (`None` at the top itself).
fn remove_below(parent: &OwnedFd, name: &CStr, dev: Option<u64>, depth: usize) -> io::Result<()> {
    let unlink = |flags| match rustix::fs::unlinkat(parent, name, flags) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(io::Error::from(e)),
    };
    let dir = match open_below(parent, name) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(()),
        Err(Errno::NOTDIR | Errno::LOOP) => return unlink(AtFlags::empty()),
        Err(e) => return Err(e.into()),
    };
    let here = rustix::fs::fstat(&dir)?.st_dev as u64;
    let left = |why: &str| {
        Err(io::Error::other(format!(
            "{} {why}, so it is left",
            name.to_string_lossy()
        )))
    };
    if dev.is_some_and(|dev| dev != here) {
        return left("is on another filesystem");
    }
    if depth > MAX_DEPTH {
        return left("is nested too deeply");
    }
    let mut failed = Ok(());
    for entry in entries(&dir)? {
        let done = remove_below(&dir, &entry, Some(here), depth + 1);
        failed = failed.and(done);
    }
    failed.and(unlink(AtFlags::REMOVEDIR))
}

/// What [`PrivateDir::empty_linked`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Emptied {
    /// The file is empty now.
    Done,
    /// There was no file (a link to nothing).
    Missing,
    /// Not a regular file of the user's: left as it is.
    NotTheirs,
    /// The file has another name too (a hard link), which would be emptied with it:
    /// left as it is.
    MoreNames,
    /// The user may not write it (read-only file or mount): left as it is.
    Left,
    /// Larger than the most gogo keeps there: left as it is.
    TooBig,
}

/// What [`close_secret`] found.
#[derive(Debug, PartialEq, Eq)]
enum Closed {
    /// Group and others had no access.
    Already,
    /// They had some, and it was removed.
    Done,
    /// They have some, and it could not be removed (not the user's file, a read-only or
    /// foreign mount).
    Left,
    /// They have some, and the file has another name too (a hard link): its mode is
    /// the other name's as well, so it was not changed.
    Linked,
}

/// Remove the group and other permissions of the open file when it is the user `me`'s,
/// through the handle (`fchmod`): nothing is looked up by path, so a swap of the name
/// meanwhile can't send the change elsewhere. What the file now says is what counts
/// (some mounts take a chmod and change nothing). A file with more than one name is left:
/// someone who can make names in a shared folder could otherwise hard-link a file of the
/// user's to the secret's place and have gogo change its mode.
fn close_secret(file: &std::fs::File, me: u32) -> io::Result<Closed> {
    let wide = Mode::RWXG | Mode::RWXO;
    let st = rustix::fs::fstat(file)?;
    let mode = Mode::from_raw_mode(st.st_mode);
    if !mode.intersects(wide) {
        return Ok(Closed::Already);
    }
    // Another name for the file (a hard link someone made in a folder they can write):
    // the mode belongs to whatever else is linked, so it is not changed.
    // Whose file it is comes first: one of someone else's is theirs to close, whatever
    // names it has.
    if st.st_uid != me {
        return Ok(Closed::Left);
    }
    if st.st_nlink != 1 {
        return Ok(Closed::Linked);
    }
    if rustix::fs::fchmod(file, mode.difference(wide)).is_err() {
        return Ok(Closed::Left);
    }
    let now = Mode::from_raw_mode(rustix::fs::fstat(file)?.st_mode);
    Ok(if now.intersects(wide) {
        Closed::Left
    } else {
        Closed::Done
    })
}

/// A bare file name has the working directory for a parent: `""` is `.`.
fn folder_path(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

/// A name for the temp file of a write of `name`: `.name.<pid>-<n>-<random>.tmp`. The
/// counter is per process and the pid tells processes apart, so no two writes of gogo
/// make the same name; the random part (62 random bits from the system's random source,
/// through `uuid`'s v4: the low half, less its two fixed variant bits) keeps another user from creating every name a write would try in a folder
/// they can write in (a `tokens.json` linked into `/tmp`), which would fail the save.
fn temp_name(name: &OsStr) -> OsString {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let random = uuid::Uuid::new_v4().as_u128() as u64;
    let mut tmp = Vec::with_capacity(name.len() + 48);
    tmp.push(b'.');
    tmp.extend_from_slice(name.as_bytes());
    tmp.extend_from_slice(
        format!(
            ".{}-{}-{random:016x}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
        .as_bytes(),
    );
    OsString::from_vec(tmp)
}

/// Replace `name` in `dir` with `bytes`, atomically: a temp file beside it that nobody
/// else uses (a unique name, new with `O_EXCL`, mode 0600, never through a link; a name
/// that is taken is skipped, never removed, since it may be another process's live
/// write), then fsync and a rename through the same handle, and a best-effort fsync of
/// the folder. A write that fails after the temp file was made removes it.
pub(super) fn write_atomic_in(dir: &OwnedFd, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
    write_atomic_named(dir, name, bytes, None, || temp_name(name))
}

/// [`write_atomic_in`] with the temp names given (for the tests).
fn write_atomic_named(
    dir: &OwnedFd,
    name: &OsStr,
    bytes: &[u8],
    mtime: Option<std::time::SystemTime>,
    mut next_name: impl FnMut() -> OsString,
) -> io::Result<()> {
    let shown = Path::new(name).display();
    let (tmp, fd) = (0..TEMP_TRIES)
        .find_map(|_| {
            let tmp = next_name();
            match rustix::fs::openat(
                dir,
                &tmp,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Err(Errno::EXIST) => None,
                other => Some(other.map(|fd| (tmp, fd))),
            }
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("no free temp name for {shown}"),
            )
        })??;
    let mut file = std::fs::File::from(fd);
    let written = file
        .write_all(bytes)
        .and_then(|()| mtime.map_or(Ok(()), |t| file.set_modified(t)))
        .and_then(|()| file.sync_all())
        .and_then(|()| rustix::fs::renameat(dir, &tmp, dir, name).map_err(io::Error::from));
    if let Err(e) = written {
        // There may be nothing to remove; the first error is the one to report.
        let _ = rustix::fs::unlinkat(dir, &tmp, AtFlags::empty());
        return Err(e);
    }
    if let Err(e) = rustix::fs::fsync(dir) {
        tracing::warn!("{shown} is saved, but its folder was not synced: {e}");
    }
    Ok(())
}

/// The lock file `name` in `dir` (`shown` is its path, for messages): made 0600, not
/// truncated, never through a link, and without waiting on a FIFO that took its place.
/// Anyone who can open it can hold the lock (even read-only) and stall every writer,
/// so one of the user's that is wider is closed again.
pub(super) fn lock_file_in(
    dir: &impl AsFd,
    name: &str,
    shown: &Path,
) -> anyhow::Result<std::fs::File> {
    let fd = rustix::fs::openat(
        dir,
        name,
        OFlags::WRONLY
            | OFlags::CREATE
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::NOCTTY
            | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|e| match e {
        Errno::LOOP => anyhow::anyhow!(
            "{} is a link: gogo will not follow it. Remove it and run again",
            shown.display()
        ),
        Errno::NXIO => anyhow::anyhow!(
            "{} is not a regular file. Remove it and run again",
            shown.display()
        ),
        e => anyhow::Error::from(io::Error::from(e)),
    })?;
    let file = std::fs::File::from(fd);
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "{} is not a regular file. Remove it and run again",
        shown.display()
    );
    if close_wide_lock(&file)? {
        // A handle that someone opened while it was wider stays valid: closing the
        // file doesn't take it back, closing the folder keeps new ones out.
        tracing::warn!(
            "{} was open to group or others; it is closed now, but a handle opened \
             before stays valid. Run `chmod 700 {}` to keep others out of the folder",
            shown.display(),
            shown.parent().unwrap_or(shown).display()
        );
    }
    Ok(file)
}

/// Close a lock of the user's that group or others can open (a 0644 one, as older
/// versions made it). `true` when it was wider.
pub(super) fn close_wide_lock(file: &std::fs::File) -> anyhow::Result<bool> {
    let meta = file.metadata()?;
    if meta.mode() & 0o077 == 0 || meta.uid() != rustix::process::geteuid().as_raw() {
        return Ok(false);
    }
    rustix::fs::fchmod(file, Mode::RUSR | Mode::WUSR).map_err(io::Error::from)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{Captured, private_tmp};
    use std::os::unix::fs::PermissionsExt as _;

    fn chmod(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode_of(p: &Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn open(path: &Path) -> PrivateDir {
        PrivateDir::open(path, true).unwrap().unwrap()
    }

    #[test]
    fn a_folder_is_made_private_and_a_missing_one_is_not_made_by_a_look() {
        let area = private_tmp();
        let dir = area.path().join("a").join("b");
        assert!(PrivateDir::open(&dir, false).unwrap().is_none());
        assert!(!area.path().join("a").exists());
        open(&dir);
        assert_eq!(mode_of(&dir), 0o700);
        assert_eq!(mode_of(dir.parent().unwrap()), 0o700);
        // A folder that exists is left as it is, and one others can write is refused.
        chmod(&dir, 0o755);
        assert!(PrivateDir::open(&dir, true).is_ok());
        assert_eq!(mode_of(&dir), 0o755);
        chmod(&dir, 0o775);
        let e = PrivateDir::open(&dir, true).err().unwrap().to_string();
        assert!(e.contains("chmod 700"), "{e}");
    }

    #[test]
    fn a_link_in_a_shared_parent_does_not_redirect_the_folder() {
        let area = private_tmp();
        let victim = area.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        chmod(&victim, 0o700);
        let shared = area.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::os::unix::fs::symlink(&victim, shared.join("gui")).unwrap();
        chmod(&shared, 0o777);
        assert!(PrivateDir::open(&shared.join("gui"), true).is_err());
        assert!(PrivateDir::open(&shared.join("gui"), false).is_err());
        assert!(names(&victim).is_empty());
        // Where nobody else can make a name, the link is followed.
        chmod(&shared, 0o700);
        open(&shared.join("gui")).write_atomic("x", b"1").unwrap();
        assert_eq!(std::fs::read(victim.join("x")).unwrap(), b"1");
    }

    #[test]
    fn a_write_is_atomic_private_and_leaves_nothing_behind() {
        let area = private_tmp();
        let d = open(area.path());
        d.write_atomic("f", b"one").unwrap();
        d.write_atomic("f", b"two").unwrap();
        assert_eq!(std::fs::read(area.path().join("f")).unwrap(), b"two");
        assert_eq!(mode_of(&area.path().join("f")), 0o600);
        assert_eq!(names(area.path()), ["f"]);
        // A failed rename (a folder is at the name) removes its temp file.
        std::fs::create_dir(area.path().join("dir")).unwrap();
        assert!(d.write_atomic("dir", b"x").is_err());
        assert_eq!(names(area.path()), ["dir", "f"]);
    }

    #[test]
    fn temp_names_are_unique_and_a_planted_name_is_never_touched_or_followed() {
        let area = private_tmp();
        let d = open(area.path());
        let (a, b) = (temp_name(OsStr::new("f")), temp_name(OsStr::new("f")));
        assert_ne!(a, b);
        assert!(a.to_string_lossy().starts_with(".f."));
        // Links at the old fixed names, and at a name this write could pick next.
        let victim = area.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        for name in ["f.tmp", ".f.tmp", ".f.gogo-tmp"] {
            std::os::unix::fs::symlink(&victim, area.path().join(name)).unwrap();
        }
        d.write_atomic("f", b"new").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert_eq!(std::fs::read(area.path().join("f")).unwrap(), b"new");
        assert!(area.path().join("f.tmp").is_symlink());
    }

    #[test]
    fn a_touch_needs_no_write_access() {
        let area = private_tmp();
        let d = open(area.path());
        let then = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let later = then + Duration::from_secs(3600);
        d.write_atomic_with("ro", b"one", then).unwrap();
        chmod(&area.path().join("ro"), 0o400);
        d.touch("ro", later).unwrap();
        let m = std::fs::metadata(area.path().join("ro"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(m, later);
        // Not even readable: still dated.
        chmod(&area.path().join("ro"), 0o200);
        d.touch("ro", then).unwrap();
        assert_eq!(
            std::fs::metadata(area.path().join("ro"))
                .unwrap()
                .modified()
                .unwrap(),
            then
        );
    }

    #[test]
    fn a_file_read_with_its_date_is_one_file() {
        let area = private_tmp();
        let d = open(area.path());
        let then = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        d.write_atomic_with("f", b"body", then).unwrap();
        let (raw, at) = d.read_head_dated("f", 100).unwrap().unwrap();
        assert_eq!((raw.as_slice(), at), (b"body".as_slice(), then));
        assert!(d.read_head_dated("none", 100).unwrap().is_none());
        let victim = area.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, area.path().join("link")).unwrap();
        assert!(d.read_head_dated("link", 100).is_err());
    }

    #[test]
    fn a_secret_with_another_name_is_left_alone_and_said_apart() {
        let area = private_tmp();
        let f = area.path().join("f");
        std::fs::write(&f, "s").unwrap();
        chmod(&f, 0o644);
        let me = rustix::process::geteuid().as_raw();
        let file = std::fs::File::open(&f).unwrap();
        // One name: closed.
        assert_eq!(close_secret(&file, me).unwrap(), Closed::Done);
        chmod(&f, 0o644);
        std::fs::hard_link(&f, area.path().join("g")).unwrap();
        assert_eq!(close_secret(&file, me).unwrap(), Closed::Linked);
        assert_eq!(
            mode_of(&f),
            0o644,
            "the mode of a file with two names is left"
        );
        // Someone else's file can't be closed, with another name or without: `Left`.
        assert_eq!(close_secret(&file, me + 1).unwrap(), Closed::Left);
        std::fs::remove_file(area.path().join("g")).unwrap();
        assert_eq!(close_secret(&file, me + 1).unwrap(), Closed::Left);
    }

    #[test]
    fn a_write_can_date_the_file_and_a_touch_never_follows_a_link() {
        let area = private_tmp();
        let d = open(area.path());
        let then = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let later = then + Duration::from_secs(3600);
        let mtime = |n: &str| {
            std::fs::symlink_metadata(area.path().join(n))
                .unwrap()
                .modified()
                .unwrap()
        };
        d.write_atomic_with("f", b"one", then).unwrap();
        assert_eq!(mtime("f"), then);
        assert_eq!(std::fs::read(area.path().join("f")).unwrap(), b"one");
        assert_eq!(mode_of(&area.path().join("f")), 0o600);
        d.touch("f", later).unwrap();
        assert_eq!(mtime("f"), later);
        assert_eq!(std::fs::read(area.path().join("f")).unwrap(), b"one");
        // Nothing there is `NotFound`; a folder and a link are errors, the link's target is
        // left as it is.
        assert_eq!(
            d.touch("none", later).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::create_dir(area.path().join("dir")).unwrap();
        assert!(d.touch("dir", later).is_err());
        let victim = area.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, area.path().join("link")).unwrap();
        let before = std::fs::metadata(&victim).unwrap().modified().unwrap();
        assert!(d.touch("link", later).is_err());
        assert_eq!(
            std::fs::metadata(&victim).unwrap().modified().unwrap(),
            before
        );
        // A dated write over a link replaces the link, never its target.
        d.write_atomic_with("link", b"new", then).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert!(!area.path().join("link").is_symlink());
        assert_eq!(std::fs::read(area.path().join("link")).unwrap(), b"new");
        assert_eq!(names(area.path()), ["dir", "f", "link", "victim"]);
    }

    #[test]
    fn a_secret_of_another_user_is_read_and_left_as_it_is() {
        let area = private_tmp();
        let d = open(area.path());
        let f = area.path().join("s");
        std::fs::write(&f, "secret").unwrap();
        chmod(&f, 0o644);
        let me = rustix::process::geteuid().as_raw();
        // Not the user's file (as far as the handle can tell): nothing is changed.
        let got = d.read_linked_of("s", 100, me + 1).unwrap();
        assert_eq!(got.as_deref(), Some(&b"secret"[..]));
        assert_eq!(mode_of(&f), 0o644);
        // The user's own is closed.
        d.read_linked_of("s", 100, me).unwrap();
        assert_eq!(mode_of(&f), 0o600);
    }

    #[test]
    fn a_secret_with_another_name_is_not_changed() {
        let area = private_tmp();
        let d = open(area.path());
        let f = area.path().join("s");
        std::fs::write(&f, "secret").unwrap();
        chmod(&f, 0o644);
        std::fs::hard_link(&f, area.path().join("other-name")).unwrap();
        let me = rustix::process::geteuid().as_raw();
        let got = d.read_linked_of("s", 100, me).unwrap();
        assert_eq!(got.as_deref(), Some(&b"secret"[..]));
        assert_eq!(mode_of(&f), 0o644);
        // Alone again, it is closed.
        std::fs::remove_file(area.path().join("other-name")).unwrap();
        d.read_linked_of("s", 100, me).unwrap();
        assert_eq!(mode_of(&f), 0o600);
    }

    #[test]
    fn a_file_is_emptied_only_when_it_is_the_users_with_one_name() {
        let area = private_tmp();
        let d = open(area.path());
        let f = area.path().join("s");
        let me = rustix::process::geteuid().as_raw();
        assert_eq!(d.empty_linked_of("s", 100, me).unwrap(), Emptied::Missing);
        std::fs::write(&f, "secret").unwrap();
        // Not the user's (as far as the handle can tell): left.
        assert_eq!(
            d.empty_linked_of("s", 100, me + 1).unwrap(),
            Emptied::NotTheirs
        );
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "secret");
        // Another name: left.
        std::fs::hard_link(&f, area.path().join("other-name")).unwrap();
        assert_eq!(d.empty_linked_of("s", 100, me).unwrap(), Emptied::MoreNames);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "secret");
        std::fs::remove_file(area.path().join("other-name")).unwrap();
        // Alone and the user's: emptied, and it is still the same file.
        assert_eq!(d.empty_linked_of("s", 100, me).unwrap(), Emptied::Done);
        assert_eq!(std::fs::metadata(&f).unwrap().len(), 0);
    }

    #[test]
    fn a_read_only_file_is_left() {
        let area = private_tmp();
        let d = open(area.path());
        let f = area.path().join("s");
        std::fs::write(&f, "secret").unwrap();
        chmod(&f, 0o400);
        let me = rustix::process::geteuid().as_raw();
        let got = d.empty_linked_of("s", 100, me).unwrap();
        // Root can write anything; everyone else is refused and the file is left.
        if got != Emptied::Done {
            assert_eq!(got, Emptied::Left);
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "secret");
        }
    }

    #[test]
    fn temp_names_have_a_random_part_that_differs_between_writes() {
        let names: std::collections::HashSet<_> = (0..200)
            .map(|_| {
                temp_name(OsStr::new("tokens.json"))
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names.len(), 200);
        for n in &names {
            let tag = n
                .strip_prefix(".tokens.json.")
                .and_then(|t| t.strip_suffix(".tmp"))
                .unwrap_or_else(|| panic!("{n}"));
            let parts: Vec<_> = tag.split('-').collect();
            assert_eq!(parts.len(), 3, "{n}");
            assert!(parts[0].bytes().all(|b| b.is_ascii_digit()), "{n}");
            assert!(parts[1].bytes().all(|b| b.is_ascii_digit()), "{n}");
            assert_eq!(parts[2].len(), 16, "{n}");
            assert!(parts[2].bytes().all(|b| b.is_ascii_hexdigit()), "{n}");
        }
        // The random parts of names made in a row are not a sequence.
        let randoms: std::collections::HashSet<_> = names
            .iter()
            .map(|n| &n[n.len() - 20..n.len() - 4])
            .collect();
        assert_eq!(randoms.len(), 200);
    }

    #[test]
    fn writers_in_parallel_never_remove_each_others_temp_files() {
        let area = private_tmp();
        let dir = std::sync::Arc::new(open(area.path()));
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let dir = std::sync::Arc::clone(&dir);
                std::thread::spawn(move || {
                    for n in 0..40 {
                        dir.write_atomic("same", format!("{t}-{n}").as_bytes())
                            .unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(names(area.path()), ["same"]);
        let text = std::fs::read_to_string(area.path().join("same")).unwrap();
        assert!(text.contains('-'), "{text}");
    }

    #[test]
    fn a_taken_temp_name_is_skipped_and_a_full_set_is_an_error() {
        let area = private_tmp();
        let d = open(area.path());
        let planted = |n: usize| {
            for i in 0..n {
                std::fs::write(area.path().join(format!(".f.t{i}.tmp")), "other").unwrap();
            }
        };
        let names = |from: usize| {
            let mut i = from;
            move || {
                i += 1;
                OsString::from(format!(".f.t{}.tmp", i - 1))
            }
        };
        // Two names are taken: the third is used, and the others are left alone.
        planted(2);
        write_atomic_named(&d.fd, OsStr::new("f"), b"x", None, names(0)).unwrap();
        assert_eq!(std::fs::read(area.path().join("f")).unwrap(), b"x");
        assert_eq!(
            std::fs::read(area.path().join(".f.t0.tmp")).unwrap(),
            b"other"
        );
        assert_eq!(
            std::fs::read(area.path().join(".f.t1.tmp")).unwrap(),
            b"other"
        );
        // Every name that is tried is taken: an error, nothing removed, `f` as it was.
        planted(TEMP_TRIES as usize);
        let e = write_atomic_named(&d.fd, OsStr::new("f"), b"y", None, names(0)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(area.path().join("f")).unwrap(), b"x");
        for i in 0..TEMP_TRIES {
            assert!(area.path().join(format!(".f.t{i}.tmp")).exists());
        }
    }

    #[test]
    fn reads_are_by_name_capped_and_never_follow_a_link_or_wait_on_a_fifo() {
        let area = private_tmp();
        let d = open(area.path());
        assert_eq!(d.read_head("none", 8).unwrap(), None);
        std::fs::write(area.path().join("f"), "0123456789").unwrap();
        assert_eq!(d.read_head("f", 4).unwrap().unwrap(), b"0123");
        std::os::unix::fs::symlink("f", area.path().join("l")).unwrap();
        assert!(d.read_head("l", 4).is_err());
        let fifo = area.path().join("p");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        assert!(d.read_head("p", 4).is_err());
        d.remove_file("l").unwrap();
        d.remove_file("l").unwrap();
        assert!(area.path().join("f").exists());
    }

    #[test]
    fn a_lock_that_was_wider_says_so_and_a_private_one_is_silent() {
        let area = private_tmp();
        let d = open(area.path());
        let path = area.path().join("x.lock");
        let log = Captured::default();
        log.during(|| {
            d.lock_file("x.lock").unwrap();
            assert!(log.text().is_empty(), "a new lock is private");
            chmod(&path, 0o644);
            d.lock_file("x.lock").unwrap();
        });
        let text = log.text();
        assert!(text.contains("was open to group or others"), "{text}");
        assert!(text.contains("chmod 700"), "{text}");
        assert_eq!(mode_of(&path), 0o600);
    }

    #[test]
    fn own_plain_files_are_removed_by_name_and_links_and_others_stay() {
        let area = private_tmp();
        let d = open(area.path());
        for n in [".t.1.tmp", ".t.2.tmp", "keep"] {
            std::fs::write(area.path().join(n), "x").unwrap();
        }
        let victim = area.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::os::unix::fs::symlink(&victim, area.path().join(".t.3.tmp")).unwrap();
        std::fs::create_dir(area.path().join(".t.4.tmp")).unwrap();
        d.remove_own_files(|n| n.starts_with(".t.") && n.ends_with(".tmp"))
            .unwrap();
        assert_eq!(
            names(area.path()),
            [".t.3.tmp", ".t.4.tmp", "keep", "victim"]
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert!(d.is_link(".t.3.tmp") && !d.is_link("keep") && !d.is_link("none"));
        // A second sweep on the same handle sees the folder again.
        std::fs::write(area.path().join(".t.5.tmp"), "x").unwrap();
        d.remove_own_files(|n| n.ends_with("5.tmp")).unwrap();
        assert!(!area.path().join(".t.5.tmp").exists());
    }

    #[test]
    fn the_first_removal_that_fails_is_the_one_reported() {
        let area = private_tmp();
        let d = open(area.path());
        for n in ["a", "b", "c"] {
            std::fs::write(area.path().join(n), "x").unwrap();
        }
        let mut errors = [Errno::ACCESS, Errno::BUSY, Errno::IO].into_iter();
        let e = d
            .remove_own_files_by(|_| true, |_| Err(errors.next().unwrap()))
            .unwrap_err();
        assert_eq!(e.raw_os_error(), Some(Errno::ACCESS.raw_os_error()));
        // The rest were tried all the same.
        assert!(errors.next().is_none());
    }

    #[test]
    fn a_lock_that_was_wider_is_closed_and_said_so() {
        let area = private_tmp();
        let d = open(area.path());
        let path = area.path().join("x.lock");
        d.lock_file("x.lock").unwrap();
        assert_eq!(mode_of(&path), 0o600);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        assert!(!close_wide_lock(&file).unwrap());
        chmod(&path, 0o644);
        assert!(close_wide_lock(&file).unwrap());
        assert_eq!(mode_of(&path), 0o600);
        // Through the folder's own open the same: closed, and the file is the same one.
        chmod(&path, 0o664);
        d.lock_file("x.lock").unwrap();
        assert_eq!(mode_of(&path), 0o600);
        // A link there is refused.
        std::os::unix::fs::symlink("x.lock", area.path().join("l.lock")).unwrap();
        assert!(d.lock_file("l.lock").is_err());
    }

    #[test]
    fn a_tree_is_removed_without_following_the_links_in_it() {
        let area = private_tmp();
        let d = open(area.path());
        let outside = private_tmp();
        std::fs::write(outside.path().join("kept"), "precious").unwrap();
        let tree = area.path().join("tree");
        std::fs::create_dir_all(tree.join("a/b/c")).unwrap();
        std::fs::write(tree.join("a/b/c/f"), "x").unwrap();
        std::fs::write(tree.join(".temp"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), tree.join("a/dir-link")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("kept"), tree.join("file-link")).unwrap();
        std::os::unix::fs::symlink("nothing", tree.join("a/b/dangling")).unwrap();
        d.remove_tree("tree").unwrap();
        assert_eq!(names(area.path()), Vec::<String>::new());
        assert_eq!(names(outside.path()), ["kept"]);
        // Nothing there is no error.
        d.remove_tree("tree").unwrap();
        // A link or a plain file at the name goes itself.
        std::os::unix::fs::symlink(outside.path(), &tree).unwrap();
        d.remove_tree("tree").unwrap();
        assert!(!tree.is_symlink());
        assert_eq!(names(outside.path()), ["kept"]);
        std::fs::write(&tree, "x").unwrap();
        d.remove_tree("tree").unwrap();
        assert!(!tree.exists());
        // A path is not a name.
        for bad in ["", ".", "..", "a/b"] {
            assert!(d.remove_tree(bad).is_err(), "{bad:?}");
        }
        assert!(area.path().is_dir());
    }

    #[test]
    fn a_tree_too_deep_is_left_there_and_the_rest_is_removed() {
        let area = private_tmp();
        let d = open(area.path());
        // `levels` folders below `tree`, with a file in the last one.
        let build = |levels: usize| {
            let mut p = area.path().join("tree");
            for _ in 0..levels {
                p.push("d");
            }
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("f"), "x").unwrap();
            std::fs::write(area.path().join("tree/beside"), "x").unwrap();
        };
        build(MAX_DEPTH);
        d.remove_tree("tree").unwrap();
        assert!(!area.path().join("tree").exists());
        build(MAX_DEPTH + 1);
        let e = d.remove_tree("tree").unwrap_err().to_string();
        assert!(e.contains("nested too deeply"), "{e}");
        assert!(area.path().join("tree/d").is_dir());
        assert!(!area.path().join("tree/beside").exists());
    }

    #[test]
    fn a_folder_on_another_filesystem_is_not_entered() {
        let area = private_tmp();
        let d = open(area.path());
        std::fs::create_dir(area.path().join("mount")).unwrap();
        std::fs::write(area.path().join("mount/f"), "x").unwrap();
        let here = rustix::fs::fstat(&d.fd).unwrap().st_dev as u64;
        // As if the tree it is in were on a device other than this one.
        let e = remove_below(&d.fd, c"mount", Some(here.wrapping_add(1)), 1).unwrap_err();
        assert!(e.to_string().contains("another filesystem"), "{e}");
        assert!(area.path().join("mount/f").exists());
        remove_below(&d.fd, c"mount", Some(here), 1).unwrap();
        assert!(!area.path().join("mount").exists());
    }

    #[test]
    fn a_subfolder_is_made_private_and_never_reached_through_a_link() {
        let area = private_tmp();
        let d = open(area.path());
        assert!(d.sub("s", false).unwrap().is_none());
        d.sub("s", true)
            .unwrap()
            .unwrap()
            .write_atomic("f", b"1")
            .unwrap();
        assert_eq!(mode_of(&area.path().join("s")), 0o700);
        // One others can write is refused, and one they can only read is used.
        for mode in [0o777, 0o775, 0o702] {
            chmod(&area.path().join("s"), mode);
            for create in [false, true] {
                let e = d.sub("s", create).err().unwrap().to_string();
                assert!(e.contains("can be changed"), "{e}");
            }
        }
        chmod(&area.path().join("s"), 0o755);
        assert!(d.sub("s", true).unwrap().is_some());
        std::os::unix::fs::symlink("s", area.path().join("l")).unwrap();
        std::fs::write(area.path().join("file"), "x").unwrap();
        for name in ["l", "file"] {
            for create in [false, true] {
                let e = d.sub(name, create).err().unwrap().to_string();
                assert!(e.contains("will not follow"), "{e}");
            }
        }
        assert!(d.sub("a/b", true).is_err());
    }

    #[test]
    fn a_cache_file_someone_else_could_have_written_is_a_miss() {
        let area = private_tmp();
        let cache = PrivateDir::open_cache(area.path(), false).unwrap().unwrap();
        let file = area.path().join("f");
        std::fs::write(&file, "x").unwrap();
        chmod(&file, 0o644);
        let me = rustix::process::geteuid().as_raw();
        assert!(cache.read_head("f", 8).unwrap().is_some());
        assert!(cache.modified("f").is_some());
        // A test can't give a file away, so it is read as another user would.
        let other = me.wrapping_add(1);
        assert_eq!(cache.read_head_of("f", 8, other).unwrap(), None);
        // One that group or others can write, as old versions left them.
        for mode in [0o664, 0o646] {
            chmod(&file, mode);
            assert_eq!(cache.read_head("f", 8).unwrap(), None);
            assert!(cache.modified("f").is_none());
            assert_eq!(mode_of(&file), mode, "it is not changed");
        }
        // Elsewhere (the settings, the sign-in) the walk's rules stand alone.
        assert!(open(area.path()).read_head("f", 8).unwrap().is_some());
        // The next save puts a private file there.
        cache.write_atomic("f", b"new").unwrap();
        assert_eq!(cache.read_head("f", 8).unwrap().unwrap(), b"new");
        // The age needs no permission to read.
        chmod(&file, 0o000);
        assert!(cache.modified("f").is_some());
    }

    #[test]
    fn a_wide_cache_folder_of_the_users_is_closed_and_used() {
        let area = private_tmp();
        let root = area.path().join("cache");
        let sub = root.join("s");
        std::fs::create_dir_all(&sub).unwrap();
        let log = Captured::default();
        log.during(|| {
            for (wide, closed) in [(0o775, 0o755), (0o777, 0o755), (0o702, 0o700)] {
                chmod(&root, wide);
                chmod(&sub, wide);
                let cache = PrivateDir::open_cache(&root, false).unwrap().unwrap();
                assert_eq!(mode_of(&root), closed);
                assert!(cache.sub("s", false).unwrap().is_some());
                assert_eq!(mode_of(&sub), closed);
            }
        });
        // Each folder is named once, however often it had to be closed.
        let text = log.text();
        assert_eq!(text.matches("has removed").count(), 2, "{text}");
        assert!(text.contains(root.to_str().unwrap()), "{text}");
        assert!(text.contains(sub.to_str().unwrap()), "{text}");
    }

    #[test]
    fn a_wide_folder_of_someone_elses_is_refused_and_left_as_it_is() {
        let area = private_tmp();
        let dir = area.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        chmod(&dir, 0o775);
        let d = open(area.path());
        let fd = open_below(&d.fd, "d").unwrap();
        let me = rustix::process::geteuid().as_raw();
        // As another user would see it.
        let e = vet_folder(&fd, "d", "d", me.wrapping_add(1), Kind::Cache, true).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("another user"), "{e}");
        // Taking it back first: removing it may need sudo too.
        let (chown, remove) = (e.find("`chown`"), e.find("remove it"));
        assert!(chown.is_some() && chown < remove, "{e}");
        assert_eq!(mode_of(&dir), 0o775);
        // A folder that is not a cache's is not changed either.
        let e = vet_folder(&fd, "d", "d", me, Kind::Private, false).unwrap_err();
        assert!(e.to_string().contains("chmod 700"), "{e}");
        assert_eq!(mode_of(&dir), 0o775);
        // The control.
        vet_folder(&fd, "d", "d", me, Kind::Cache, true).unwrap();
        assert_eq!(mode_of(&dir), 0o755);
    }
}
