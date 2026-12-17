//! Signing out (`docs/design/02` §3): clearing the token store, and the purge of what
//! gogo recorded and cached.

use std::path::{Path, PathBuf};

use super::store;
use crate::config::TokenStoreKind;
use crate::gog::error::AuthError;
use crate::state::cache::cache_dir;
use crate::state::{FolderError, PrivateDir};

/// Remove the stored sign-in from each of `kinds`, in turn. One that fails doesn't stop
/// the rest: every store is tried, and the first failure is returned afterwards. An
/// empty store is not a failure. Blocks: a keychain can wait for the user.
pub fn clear_tokens(kinds: &[TokenStoreKind]) -> Result<(), AuthError> {
    let stores: Vec<_> = kinds.iter().map(|&kind| store::open(kind)).collect();
    clear_stores(stores.iter().map(|s| &**s))
}

/// [`clear_tokens`] for stores already open.
fn clear_stores<'a>(
    stores: impl IntoIterator<Item = &'a dyn store::TokenStore>,
) -> Result<(), AuthError> {
    let mut first = None;
    for store in stores {
        if let Err(e) = store.clear() {
            first.get_or_insert(e);
        }
    }
    first.map_or(Ok(()), Err)
}

/// One thing the purge deletes. Games, downloads, saves, prefixes, snapshots,
/// settings and the app's own state (skins among it) are none of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purged {
    /// `state.json`.
    DownloadRecords,
    /// `<cache>/products`.
    ProductCache,
    /// `<cache>/verify-cache`.
    VerifyCache,
    /// The user name kept for Comet, `<data root>/comet/username`.
    CometUsername,
    /// The pictures in [`cover_cache_dir`]; whatever else is there stays.
    Covers,
}

impl Purged {
    pub const ALL: [Purged; 5] = [
        Purged::DownloadRecords,
        Purged::ProductCache,
        Purged::VerifyCache,
        Purged::CometUsername,
        Purged::Covers,
    ];

    /// What it is, in a few words, for a report that names no path.
    pub fn name(self) -> &'static str {
        match self {
            Purged::DownloadRecords => "download records",
            Purged::ProductCache => "product cache",
            Purged::VerifyCache => "verification cache",
            Purged::CometUsername => "Comet user name",
            Purged::Covers => "cover pictures",
        }
    }

    /// The file, or the folder, it is in.
    pub fn path(self) -> PathBuf {
        match self {
            Purged::DownloadRecords => crate::state::State::path(),
            Purged::ProductCache => cache_dir().join("products"),
            Purged::VerifyCache => cache_dir().join("verify-cache"),
            Purged::CometUsername => comet_dir().join("username"),
            Purged::Covers => cover_cache_dir(),
        }
    }

    /// Delete it. What isn't there is deleted. No symlink is followed: one in the
    /// place of a file or folder to delete is removed itself, or left alone. The
    /// caches are deleted through the checked cache dir ([`PrivateDir::open_cache`]),
    /// so one that can't be trusted is left and reported.
    fn delete(self) -> std::io::Result<()> {
        let path = self.path();
        match self {
            Purged::DownloadRecords => crate::state::State::remove_file(),
            Purged::ProductCache => remove_cache_folder("products"),
            Purged::VerifyCache => remove_cache_folder("verify-cache"),
            // With what a killed write of it left behind.
            Purged::CometUsername => remove_comet_username(&comet_dir()),
            Purged::Covers => remove_covers(&path),
        }
    }
}

/// Delete everything in [`Purged::ALL`]. One that fails doesn't stop the rest; what
/// could not be deleted is returned.
pub fn purge() -> Vec<(Purged, std::io::Error)> {
    Purged::ALL
        .into_iter()
        .filter_map(|what| what.delete().err().map(|e| (what, e)))
        .collect()
}

/// Where the desktop app keeps decoded covers (design 25 §9).
pub fn cover_cache_dir() -> PathBuf {
    match crate::state::gogo_home() {
        Some(home) => PathBuf::from(home).join("gui-cache"),
        None => cache_dir().join("gui"),
    }
}

fn comet_dir() -> PathBuf {
    crate::state::data_root().join("comet")
}

/// Why a folder could not be opened, with no path in it: a purge's failures name none.
fn pathless(e: anyhow::Error) -> std::io::Error {
    std::io::Error::other(match e.downcast_ref::<FolderError>() {
        Some(folder) => folder.pathless.clone(),
        None => "the folder could not be opened".to_string(),
    })
}

/// Delete the folder `name` of the cache dir.
fn remove_cache_folder(name: &str) -> std::io::Result<()> {
    match PrivateDir::open_cache(&cache_dir(), false).map_err(pathless)? {
        Some(cache) => cache.remove_tree(name),
        None => Ok(()),
    }
}

/// Delete the pictures in the folder `dir`. Where it is not a real folder, it is left.
fn remove_covers(dir: &Path) -> std::io::Result<()> {
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(|n| n.to_str()))
    else {
        return Ok(());
    };
    let Some(parent) = PrivateDir::open_cache(parent, false).map_err(pathless)? else {
        return Ok(());
    };
    if !parent.is_folder(name) {
        return Ok(());
    }
    match parent.sub(name, false).map_err(pathless)? {
        Some(covers) => covers.remove_own_files(is_cover),
        None => Ok(()),
    }
}

/// A name the app gives a picture: `{id}-{cover|background}-{hash}.jpg`, or its temp
/// file before it is written: `.<picture>.<pid>-<n>[-<random>].tmp`, and `{stem}.tmp` from
/// earlier versions.
fn is_cover(name: &str) -> bool {
    if let Some(temp) = name.strip_prefix('.') {
        let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        let hex = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_hexdigit());
        return temp
            .strip_suffix(".tmp")
            .and_then(|t| t.rsplit_once('.'))
            .is_some_and(|(picture, tag)| {
                // `<pid>-<n>`, or `<pid>-<n>-<random>` as the writes make it now.
                let mut parts = tag.splitn(3, '-');
                let shape = match (parts.next(), parts.next(), parts.next()) {
                    (Some(pid), Some(n), None) => number(pid) && number(n),
                    (Some(pid), Some(n), Some(random)) => {
                        number(pid) && number(n) && random.len() == 16 && hex(random)
                    }
                    _ => false,
                };
                shape && picture.ends_with(".jpg") && is_cover(picture)
            });
    }
    let Some((stem, "jpg" | "tmp")) = name.rsplit_once('.') else {
        return false;
    };
    let mut parts = stem.splitn(3, '-');
    let id = parts.next().unwrap_or_default();
    !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && matches!(parts.next(), Some("cover" | "background"))
        && parts.next().is_some()
}

/// Delete the user name kept for Comet in the folder `dir`, with what a killed write of it
/// left behind. By name through the checked folder: a link at `username` is removed
/// itself, never its target; a folder that can't be trusted (a link anyone else could have
/// put there, one open to group or others) is left and reported; nothing there is nothing
/// to do.
fn remove_comet_username(dir: &Path) -> std::io::Result<()> {
    // The folder is walked like the state dir: a link to it is followed only when it can be
    // trusted (the user's own, to a folder that passes the vet); one that can't is reported.
    let Some(comet) = PrivateDir::open(dir, false).map_err(pathless)? else {
        return Ok(());
    };
    // A folder named `username` is not ours to remove.
    let first = if comet.is_folder("username") {
        Ok(())
    } else {
        comet.remove_file("username")
    };
    first.and(comet.remove_own_files(|name| name.starts_with(".username.")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::private_tmp;
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};

    /// Runs `test` with `GOGO_HOME` at a directory of its own.
    fn at_home(test: impl FnOnce(&Path)) {
        let dir = private_tmp();
        let _guard = crate::test_util::env_lock();
        let old = std::env::var_os("GOGO_HOME");
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
        test(dir.path());
        // SAFETY: see above.
        unsafe {
            match old {
                Some(old) => std::env::set_var("GOGO_HOME", old),
                None => std::env::remove_var("GOGO_HOME"),
            }
        }
    }

    /// Folders are made private whatever the umask: the purge refuses a cache dir
    /// others can write.
    fn folders(path: &Path) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .unwrap();
    }

    fn put(path: &Path) {
        folders(path.parent().unwrap());
        std::fs::write(path, "made up").unwrap();
    }

    struct Fake {
        fails: bool,
        cleared: std::sync::atomic::AtomicBool,
    }

    impl Fake {
        fn new(fails: bool) -> Self {
            Fake {
                fails,
                cleared: false.into(),
            }
        }
    }

    impl store::TokenStore for Fake {
        fn load(&self) -> Result<Option<String>, AuthError> {
            Ok(None)
        }
        fn save(&self, _: &str) -> Result<(), AuthError> {
            Ok(())
        }
        fn clear(&self) -> Result<(), AuthError> {
            self.cleared
                .store(true, std::sync::atomic::Ordering::SeqCst);
            if self.fails {
                Err(AuthError::Store(format!("made-up {}", self.fails)))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn a_store_that_fails_does_not_stop_the_others() {
        use std::sync::atomic::Ordering;
        // Whichever comes first, both are cleared, and a failure is still reported.
        for order in [[true, false], [false, true]] {
            let both = order.map(Fake::new);
            let r = clear_stores(both.iter().map(|s| s as &dyn store::TokenStore));
            assert!(matches!(r, Err(AuthError::Store(_))), "{order:?}");
            assert!(both.iter().all(|s| s.cleared.load(Ordering::SeqCst)));
        }
        // The first failure is the one returned.
        let two = [Fake::new(true), Fake::new(true)];
        let r = clear_stores(two.iter().map(|s| s as &dyn store::TokenStore));
        assert!(matches!(r, Err(AuthError::Store(m)) if m == "made-up true"));
        let fine = [Fake::new(false), Fake::new(false)];
        assert!(clear_stores(fine.iter().map(|s| s as &dyn store::TokenStore)).is_ok());
    }

    #[test]
    fn the_purge_deletes_what_it_lists_and_nothing_else() {
        at_home(|home| {
            let deleted = [
                "state.json",
                "cache/products/1.json",
                "cache/verify-cache/1-base-a.xml",
                "comet/username",
                "comet/.username.42",
                "gui-cache/1-cover-00ff.jpg",
                "gui-cache/1-background-00ff.tmp",
                "gui-cache/.1-cover-00ff.jpg.42-0.tmp",
                "gui-cache/.1-cover-00ff.jpg.42-0-0123456789abcdef.tmp",
            ];
            let kept = [
                "config.toml",
                "gui/active-skin",
                "skins/mine/skin.kdl",
                "games/1/save",
                "comet/data/other",
                "gui-cache/pipelines.bin",
                "gui-cache/x-cover-1.jpg",
                "gui-cache/.1-cover-00ff.jpg.mine.tmp",
                "gui-cache/.notes.42-0.tmp",
                "gui-cache/.1-cover-00ff.jpg.42-0-xyz.tmp",
                "gui-cache/.1-cover-00ff.jpg.42-0-0123456789abcdef-1.tmp",
                "gui-cache/.1-cover-00ff.jpg.42-x-0123456789abcdef.tmp",
                "gui-cache/.1-cover-00ff.jpg.42-0-0123456789abcde.tmp",
                "gui-cache/.1-cover-00ff.jpg.42-0-0123456789abcdef0.tmp",
                "gui-cache/nested/1-cover-00ff.jpg",
                "cache/umu-id.json",
            ];
            for name in deleted.iter().chain(&kept) {
                put(&home.join(name));
            }
            assert!(Purged::ALL.iter().all(|p| p.path().starts_with(home)));
            assert!(purge().is_empty());
            for name in deleted {
                assert!(!home.join(name).exists(), "{name}");
            }
            for name in kept {
                assert!(home.join(name).is_file(), "{name}");
            }
            // Nothing left: still no failure.
            assert!(purge().is_empty());
        });
    }

    #[test]
    fn the_purge_follows_no_symlink() {
        use std::os::unix::fs::symlink;
        at_home(|home| {
            let outside = tempfile::tempdir().unwrap();
            let theirs = [
                "products/1.json",
                "covers/1-cover-00ff.jpg",
                "comet/other",
                "record",
            ];
            for name in theirs {
                put(&outside.path().join(name));
            }
            folders(&home.join("cache"));
            let link = |from: &str, to: &str| {
                symlink(outside.path().join(from), home.join(to)).unwrap();
            };
            link("products", "cache/products");
            link("covers", "gui-cache");
            link("comet", "comet");
            link("record", "state.json");
            assert!(purge().is_empty());
            for name in theirs {
                assert!(outside.path().join(name).is_file(), "{name}");
            }
        });
    }

    #[test]
    fn a_purged_tree_with_links_in_it_leaves_their_targets() {
        use std::os::unix::fs::symlink;
        at_home(|home| {
            let outside = private_tmp();
            put(&outside.path().join("theirs/1-cover-00ff.jpg"));
            let theirs = outside.path().join("theirs");
            for folder in ["cache/products/nested", "cache/verify-cache", "gui-cache"] {
                folders(&home.join(folder));
                symlink(&theirs, home.join(folder).join("dir")).unwrap();
                symlink(
                    theirs.join("1-cover-00ff.jpg"),
                    home.join(folder).join("1-cover-00ff.jpg"),
                )
                .unwrap();
            }
            assert!(purge().is_empty());
            assert!(theirs.join("1-cover-00ff.jpg").is_file());
            assert!(!home.join("cache/products").exists());
            assert!(!home.join("cache/verify-cache").exists());
            // In the covers' folder only gogo's own plain files go: a link stays.
            assert!(home.join("gui-cache/1-cover-00ff.jpg").is_symlink());
        });
    }

    #[test]
    fn a_wide_cache_dir_is_closed_and_purged() {
        at_home(|home| {
            put(&home.join("cache/products/1.json"));
            let cache = home.join("cache");
            std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o775)).unwrap();
            assert!(purge().is_empty());
            assert!(!cache.join("products").exists());
        });
    }

    #[test]
    fn a_cache_dir_that_is_refused_is_not_purged_and_is_reported_without_a_path() {
        use std::os::unix::fs::symlink;
        at_home(|home| {
            // A link in a folder others can change: anyone could have put it there.
            let outside = private_tmp();
            let theirs = outside.path().join("cache");
            put(&theirs.join("products/1.json"));
            let shared = outside.path().join("shared");
            folders(&shared);
            symlink(&theirs, shared.join("c")).unwrap();
            let mode = |m| std::fs::Permissions::from_mode(m);
            std::fs::set_permissions(&shared, mode(0o777)).unwrap();
            symlink(shared.join("c"), home.join("cache")).unwrap();
            let failed = purge();
            let what: Vec<_> = failed.iter().map(|(what, _)| *what).collect();
            assert_eq!(what, [Purged::ProductCache, Purged::VerifyCache]);
            let said = failed[0].1.to_string();
            assert!(said.contains("someone else could redirect"), "{said}");
            for path in [home, outside.path()] {
                assert!(!said.contains(path.to_str().unwrap()), "{said}");
            }
            assert!(theirs.join("products/1.json").is_file());
            // The control: where nobody else can make a name, the link is followed.
            std::fs::set_permissions(&shared, mode(0o700)).unwrap();
            assert!(purge().is_empty());
            assert!(!theirs.join("products").exists());
        });
    }

    #[test]
    fn a_link_at_the_comet_username_is_unlinked_and_its_target_is_left() {
        use std::os::unix::fs::symlink;
        at_home(|home| {
            let outside = private_tmp();
            let victim = outside.path().join("precious");
            std::fs::write(&victim, "mine").unwrap();
            folders(&home.join("comet"));
            symlink(&victim, home.join("comet/username")).unwrap();
            symlink(&victim, home.join("comet/.username.42")).unwrap();
            // A folder of that name, and a file that is not ours, stay.
            put(&home.join("comet/.usernames-other"));
            assert!(purge().is_empty());
            assert!(home.join("comet/username").symlink_metadata().is_err());
            // A link among the leftovers is not removed: the purge removes plain files only.
            assert!(home.join("comet/.username.42").is_symlink());
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), "mine");
            assert!(home.join("comet/.usernames-other").is_file());
            folders(&home.join("comet/username"));
            put(&home.join("comet/username/inner"));
            assert!(purge().is_empty());
            assert!(home.join("comet/username/inner").is_file());
        });
    }

    #[test]
    fn a_trusted_link_to_the_comet_folder_is_followed_and_an_untrusted_one_is_reported() {
        use std::os::unix::fs::symlink;
        at_home(|home| {
            // The user's own link (a bigger disk's folder): the name there is removed.
            let disk = private_tmp();
            put(&disk.path().join("comet/username"));
            put(&disk.path().join("comet/data/other"));
            symlink(disk.path().join("comet"), home.join("comet")).unwrap();
            assert!(purge().is_empty());
            assert!(!disk.path().join("comet/username").exists());
            assert!(disk.path().join("comet/data/other").is_file());
            std::fs::remove_file(home.join("comet")).unwrap();

            // A link in a folder others can change: anyone could have put it there.
            let outside = private_tmp();
            put(&outside.path().join("theirs/username"));
            let shared = outside.path().join("shared");
            folders(&shared);
            symlink(outside.path().join("theirs"), shared.join("c")).unwrap();
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
            symlink(shared.join("c"), home.join("comet")).unwrap();
            let failed = purge();
            let what: Vec<_> = failed.iter().map(|(what, _)| *what).collect();
            assert_eq!(what, [Purged::CometUsername]);
            let said = failed[0].1.to_string();
            assert!(said.contains("someone else could redirect"), "{said}");
            assert!(outside.path().join("theirs/username").is_file());
        });
    }

    #[test]
    fn a_comet_folder_that_others_can_change_is_not_touched_and_is_reported() {
        at_home(|home| {
            put(&home.join("comet/username"));
            let comet = home.join("comet");
            std::fs::set_permissions(&comet, std::fs::Permissions::from_mode(0o777)).unwrap();
            let failed = purge();
            let what: Vec<_> = failed.iter().map(|(what, _)| *what).collect();
            assert_eq!(what, [Purged::CometUsername]);
            let said = failed[0].1.to_string();
            assert!(!said.contains(home.to_str().unwrap()), "{said}");
            assert!(comet.join("username").is_file());
        });
    }
}
