//! A private folder of gogo's, reached the way the state dir is (`docs/design/06` §2):
//! its path is walked once, by component, from `/` (links followed only when they can
//! be trusted), the folder at the end must be the user's and closed to group and
//! others, and every read, write, lock and removal after that goes through the one
//! handle by name, never through the path again. Someone who can create names in a
//! shared parent (`/tmp`) can then not point the path at a folder of the user's.
//!
//! Used for the files that live beside the records: the saved sign-in, the desktop
//! app's own settings.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{AtFlags, Mode, OFlags};
use rustix::io::Errno;

use super::store::{Store, open_folder, open_folder_as};

/// How many names a write tries for its temp file before it gives up.
const TEMP_TRIES: u32 = 8;

/// A folder that is the user's, closed to group and others, and reached by a walk
/// that someone else could not redirect. See the module's docs.
pub struct PrivateDir {
    fd: OwnedFd,
    shown: PathBuf,
}

impl PrivateDir {
    /// Walk to `path` and vet it. `create` makes it (and any missing parent, 0700)
    /// when it is not there; without it a missing folder is `None`. A folder that
    /// can't be trusted is an error that says how to put it right.
    pub fn open(path: &Path, create: bool) -> anyhow::Result<Option<Self>> {
        // A bare file name has the working directory for a parent.
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        Ok(open_folder(path, create)?.map(|fd| Self {
            fd,
            shown: path.to_path_buf(),
        }))
    }

    /// Vet `path` as [`PrivateDir::open`] with `create` would, but make nothing: a
    /// missing folder is `None` only where a save could make it (a link to nothing on
    /// the way, or a parent others can change, is refused as a save would).
    pub fn check(path: &Path) -> anyhow::Result<Option<Self>> {
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        Ok(open_folder_as(path, false, true)?.map(|fd| Self {
            fd,
            shown: path.to_path_buf(),
        }))
    }

    /// The path this was opened at (for messages; nothing is opened by it).
    pub fn shown(&self) -> &Path {
        &self.shown
    }

    /// The first `max` bytes of the regular file `name`, `None` when there is none.
    /// A link, or anything that is not a regular file (a FIFO never blocks), is an
    /// error.
    pub fn read_head(&self, name: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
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
        if !file.metadata()?.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{name} is not a regular file"),
            ));
        }
        let mut raw = Vec::new();
        file.take(max as u64).read_to_end(&mut raw)?;
        Ok(Some(raw))
    }

    /// Replace the file `name` with `bytes`, atomically: see [`write_atomic_in`].
    pub fn write_atomic(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        write_atomic_in(&self.fd, OsStr::new(name), bytes)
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

    /// Remove the plain files in this folder that the user owns and `ours` names.
    /// Nothing is followed and nothing below the folder is entered; a link or a file
    /// of someone else's stays. The first failure is returned after the rest were tried.
    pub fn remove_own_files(&self, ours: impl Fn(&str) -> bool) -> io::Result<()> {
        let euid = rustix::process::geteuid().as_raw();
        let mut failed = Ok(());
        // A fresh handle: a dup of the kept one would share its read position, and a
        // second sweep would be handed a stream that was already consumed.
        let fresh = rustix::fs::openat(
            &self.fd,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        for entry in rustix::fs::Dir::new(fresh)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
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
            match rustix::fs::unlinkat(&self.fd, name, AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => {}
                Err(e) => failed = Err(e.into()),
            }
        }
        failed
    }

    /// The first `max` bytes of the file `name`, which may be a link: followed only
    /// when it can be trusted (the rules of state.json). `None` when there is no file;
    /// one larger than `max`, or that is not a regular file, is an error. Its
    /// failures are plain errors that name the file.
    pub(crate) fn read_linked(&self, name: &str, max: u64) -> anyhow::Result<Option<Vec<u8>>> {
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

/// A name for the temp file of a write of `name`: `.name.<pid>-<n>.tmp`, one nothing
/// else makes twice (the counter is per process, the pid tells processes apart).
fn temp_name(name: &OsStr) -> OsString {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut tmp = Vec::with_capacity(name.len() + 32);
    tmp.push(b'.');
    tmp.extend_from_slice(name.as_bytes());
    tmp.extend_from_slice(
        format!(
            ".{}-{}.tmp",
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
    write_atomic_named(dir, name, bytes, || temp_name(name))
}

/// [`write_atomic_in`] with the temp names given (for the tests).
fn write_atomic_named(
    dir: &OwnedFd,
    name: &OsStr,
    bytes: &[u8],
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
    use std::os::unix::fs::MetadataExt;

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
    use std::os::unix::fs::PermissionsExt as _;

    /// A temporary folder that is 0700 whatever the umask (a 002 one makes 0775, which
    /// gogo refuses as a place for its files).
    fn private_tmp() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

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
        write_atomic_named(&d.fd, OsStr::new("f"), b"x", names(0)).unwrap();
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
        let e = write_atomic_named(&d.fd, OsStr::new("f"), b"y", names(0)).unwrap_err();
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

    /// A tracing writer that keeps what it is given.
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Captured {
            self.clone()
        }
    }

    #[test]
    fn a_lock_that_was_wider_says_so_and_a_private_one_is_silent() {
        let area = private_tmp();
        let d = open(area.path());
        let path = area.path().join("x.lock");
        let log = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            d.lock_file("x.lock").unwrap();
            assert!(log.0.lock().unwrap().is_empty(), "a new lock is private");
            chmod(&path, 0o644);
            d.lock_file("x.lock").unwrap();
        });
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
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
}
