//! `TokenStore` trait + `KeyringStore` + `FileStore` (`docs/design/02` §3).
//!
//! The persisted value is gog-warp's `serialize_tokens()` JSON blob, stored verbatim —
//! gog-warp owns the format, we own the at-rest location.
//!
//! Review A6 (decision by @noosxe 2026-10-09): the backend is **config-decided with no
//! silent fallback**. Keyring configured but the platform secret service is unavailable
//! → loud `AuthError::Store` (exit 3) carrying the switch hint; `login` calls
//! [`TokenStore::probe`] before the browser ever opens. Switching backends never
//! migrates tokens — re-login. `logout` clears the configured backend.

use std::path::{Path, PathBuf};

use crate::state::{Emptied, PrivateDir};

use crate::gog::error::AuthError;

pub trait TokenStore: Send + Sync {
    /// Cheap availability probe — the early, loud, actionable failure for A6. Called
    /// by the login flow *before* opening the browser. Default: available.
    fn probe(&self) -> Result<(), AuthError> {
        Ok(())
    }

    /// Which configured kind this store is; `None` for stores that are neither.
    fn kind(&self) -> Option<crate::config::TokenStoreKind> {
        None
    }

    fn load(&self) -> Result<Option<String>, AuthError>;
    fn save(&self, blob: &str) -> Result<(), AuthError>;
    fn clear(&self) -> Result<(), AuthError>;

    /// Replace what the store holds with `blob`, but only while it holds tokens of the
    /// account `user_id`: after a sign-out, or a sign-in as another account, a process
    /// that still has the old account's tokens must not bring them back. `Ok(false)`:
    /// nothing was written, because the store is empty, its tokens can't be read as
    /// an account's, or they are another account's.
    ///
    /// This default reads, compares and writes in three steps, which is what a keyring
    /// allows: another process can still get in between them. [`FileStore`] holds a lock
    /// across all three.
    fn replace_for_user(&self, blob: &str, user_id: &str) -> Result<bool, AuthError> {
        match self.load()?.as_deref().and_then(blob_user_id) {
            Some(held) if held == user_id => self.save(blob).map(|()| true),
            _ => Ok(false),
        }
    }
}

/// The account a blob of tokens belongs to: the user id of its Galaxy token. `None` when
/// the blob is not tokens or has no such id. The id is an account identifier: it is
/// compared, never logged or shown.
pub fn blob_user_id(blob: &str) -> Option<String> {
    let all: serde_json::Value = serde_json::from_str(blob).ok()?;
    let id = all
        .get(gog_warp::constants::GALAXY_CLIENT_ID)?
        .get("user_id")?
        .as_str()?;
    (!id.is_empty()).then(|| id.to_owned())
}

const SERVICE: &str = "gogo";
const ACCOUNT: &str = "default"; // user id lives inside the blob itself

/// Platform keyring (macOS native / secret-service on Linux via crate features).
pub struct KeyringStore;

impl KeyringStore {
    fn entry() -> Result<keyring::Entry, AuthError> {
        keyring::Entry::new(SERVICE, ACCOUNT).map_err(|e| Self::store_err("open entry", &e))
    }

    /// The A6 error: loud, explained, actionable.
    fn store_err(what: &str, e: &keyring::Error) -> AuthError {
        AuthError::Store(format!(
            "keyring: {what} failed: {e}. If no secret service is available, \
             switch backends: gogo config set auth.token_store file"
        ))
    }
}

impl TokenStore for KeyringStore {
    fn kind(&self) -> Option<crate::config::TokenStoreKind> {
        Some(crate::config::TokenStoreKind::Keyring)
    }

    fn probe(&self) -> Result<(), AuthError> {
        // Store initialization result (one-time, includes connecting to the service):
        // the cheapest complete availability check — and the loud A6 failure.
        if let Err(e) = keyring::Entry::store_status() {
            return Err(Self::store_err("store init", e));
        }
        // Belt and suspenders: a real write+delete on the probe account.
        let entry = Self::entry()?;
        match entry.set_password("gogo keyring probe") {
            Ok(()) => {
                // A failed delete of our own probe value is not fatal.
                let _ = entry.delete_credential();
                Ok(())
            }
            Err(e) => Err(Self::store_err("probe write", &e)),
        }
    }

    fn load(&self) -> Result<Option<String>, AuthError> {
        match Self::entry()?.get_password() {
            Ok(blob) => Ok(Some(blob)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(Self::store_err("read", &e)),
        }
    }

    fn save(&self, blob: &str) -> Result<(), AuthError> {
        Self::entry()?
            .set_password(blob)
            .map_err(|e| Self::store_err("write", &e))
    }

    fn clear(&self) -> Result<(), AuthError> {
        match Self::entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(Self::store_err("clear", &e)),
        }
    }
}

/// `tokens.json` under the state dir (06 §1): machine-managed state, not config.
/// Created `0600`, in a folder only the user can change. The folder is walked once per
/// operation and everything after goes through that handle (design 06 §2): a link or a
/// folder someone else swapped in can't redirect a read, a write or a removal. A
/// `tokens.json` that is a link (a dotfile manager's) is followed only when it can be
/// trusted, like state.json; the write then goes to its target.
pub struct FileStore {
    path: PathBuf,
}

/// The most a tokens file can hold when read: a few KiB are written.
const MAX_TOKENS_BYTES: u64 = 1 << 20;

impl FileStore {
    /// Default location: `<state_dir>/tokens.json`.
    pub fn new() -> Self {
        Self {
            path: crate::state::state_dir().join("tokens.json"),
        }
    }

    /// Explicit path (tests).
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || "tokens.json".into(),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    /// The folder holding the file, walked and vetted; `create` makes it (0700). The
    /// error names the folder, never what is in the file.
    fn dir(&self, create: bool) -> Result<Option<PrivateDir>, AuthError> {
        let parent = self.path.parent().unwrap_or(Path::new(""));
        PrivateDir::open(parent, create).map_err(|e| AuthError::Store(format!("tokens dir: {e}")))
    }

    /// Hold the lock that orders every change of the tokens file between processes (a
    /// sibling `tokens.json.lock`, since the file itself is replaced by renaming), in
    /// the folder it was taken in. It is released when the returned file is dropped.
    fn lock(&self, create: bool) -> Result<Option<(std::fs::File, PrivateDir)>, AuthError> {
        let Some(dir) = self.dir(create)? else {
            return Ok(None);
        };
        let lock = dir
            .lock_file(&format!("{}.lock", self.name()))
            .map_err(|e| AuthError::Store(format!("tokens lock open: {e}")))?;
        lock.lock()
            .map_err(|e| AuthError::Store(format!("tokens lock: {e}")))?;
        Ok(Some((lock, dir)))
    }

    /// `name` is a link: empty the file it points to, when that can be done the way a
    /// read of it is (a link that can be trusted, to a regular file of the user's with
    /// no other name, of a size gogo would have written), and say what became of the
    /// tokens. Never fails: the link is removed after this either way. A file left is
    /// named (the link is gone afterwards); nothing is ever said of its contents.
    fn empty_target(&self, dir: &PrivateDir, name: &str) {
        let target = dir
            .link_target(name)
            .map_or_else(|| "its target".to_string(), |p| p.display().to_string());
        let left = |why: &str| {
            tracing::warn!(
                "{name} is a link and {why}: the link was removed, but the tokens are still in \
                 {target}: empty or remove that file yourself"
            );
        };
        match dir.empty_linked(name, MAX_TOKENS_BYTES) {
            Ok(Emptied::Done) => {
                tracing::warn!("{name} is a link: {target} was emptied, then the link removed")
            }
            Ok(Emptied::Missing) => {}
            Ok(Emptied::NotTheirs) => left("its target is not a regular file of yours"),
            Ok(Emptied::MoreNames) => left("its target has more than one name"),
            Ok(Emptied::Left) => left("gogo can't write its target"),
            Ok(Emptied::TooBig) => left("its target is larger than a tokens file"),
            Err(e) => left(&format!("its target could not be emptied ({e})")),
        }
    }

    /// A folder at the file's name is refused with one clear message, by every operation.
    fn not_a_folder(&self, dir: &PrivateDir) -> Result<(), AuthError> {
        if dir.is_folder_following(&self.name()) {
            return Err(AuthError::Store(format!(
                "{} is a folder, not a file: move or remove it and run again",
                self.path.display()
            )));
        }
        Ok(())
    }

    /// The blob in `dir`, `None` when there is none.
    fn read(&self, dir: &PrivateDir) -> Result<Option<String>, AuthError> {
        self.not_a_folder(dir)?;
        let raw = dir
            .read_linked(&self.name(), MAX_TOKENS_BYTES)
            .map_err(|e| AuthError::Store(format!("tokens file read: {e}")))?;
        raw.map(|raw| {
            String::from_utf8(raw)
                .map_err(|_| AuthError::Store("tokens file read: not valid UTF-8".into()))
        })
        .transpose()
    }

    /// [`TokenStore::save`] by whoever holds the lock.
    fn write(&self, dir: &PrivateDir, blob: &str) -> Result<(), AuthError> {
        self.not_a_folder(dir)?;
        let wider = dir
            .write_linked(&self.name(), blob.as_bytes())
            .map_err(|e| AuthError::Store(format!("tokens write: {e}")))?;
        if wider {
            // Tighten an existing too-wide file (02 §3): the new file is 0600.
            tracing::warn!("tokens file had group/other bits set — replaced by a 0600 one");
        }
        Ok(())
    }
}

impl Default for FileStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenStore for FileStore {
    fn kind(&self) -> Option<crate::config::TokenStoreKind> {
        Some(crate::config::TokenStoreKind::File)
    }

    /// The folder, and a `tokens.json` that is a link, are checked before the browser
    /// opens, so what gogo would refuse doesn't waste a sign-in. Nothing is made, read or
    /// written: a missing folder or file is fine (a save makes the folder).
    fn probe(&self) -> Result<(), AuthError> {
        let parent = self.path.parent().unwrap_or(Path::new(""));
        match PrivateDir::check(parent).map_err(|e| AuthError::Store(format!("tokens dir: {e}")))? {
            Some(dir) => dir
                .check_file(&self.name())
                .map_err(|e| AuthError::Store(format!("tokens file: {e}"))),
            None => Ok(()),
        }
    }

    fn load(&self) -> Result<Option<String>, AuthError> {
        match self.dir(false)? {
            Some(dir) => self.read(&dir),
            None => Ok(None),
        }
    }

    fn save(&self, blob: &str) -> Result<(), AuthError> {
        let (_lock, dir) = self.lock(true)?.expect("a folder that was asked for");
        self.write(&dir, blob)
    }

    fn replace_for_user(&self, blob: &str, user_id: &str) -> Result<bool, AuthError> {
        let Some((_lock, dir)) = self.lock(false)? else {
            return Ok(false);
        };
        match self.read(&dir)?.as_deref().and_then(blob_user_id) {
            Some(held) if held == user_id => self.write(&dir, blob).map(|()| true),
            _ => Ok(false),
        }
    }

    fn clear(&self) -> Result<(), AuthError> {
        // Nothing is made to remove nothing.
        let Some((_lock, dir)) = self.lock(false)? else {
            return Ok(());
        };
        let name = self.name();
        // A real folder is refused; a link to one is unlinked below (signing out must
        // not stop early), and its target is never touched.
        if dir.is_folder(&name) {
            self.not_a_folder(&dir)?;
        }
        if dir.is_link(&name) {
            self.empty_target(&dir, &name);
        }
        // By name in the folder: a link there is removed itself, never followed.
        dir.remove_file(&name)
            .map_err(|e| AuthError::Store(format!("tokens remove: {e}")))?;
        // What a write that was killed left: a temp file holds the tokens too.
        let (head, tail) = (format!(".{name}."), ".tmp");
        dir.remove_own_files(|f| f.starts_with(&head) && f.ends_with(tail))
            .map_err(|e| AuthError::Store(format!("tokens remove: {e}")))
    }
}

/// OS keychain reads can block indefinitely waiting for user authorization —
/// observed live on macOS (2026-10-10): an unattended Security Agent prompt left
/// `find_generic_password` parked forever on a worker thread, hanging the whole
/// command. A batch CLI must fail loudly instead: bound the synchronous read and
/// explain the way out.
pub async fn load_guarded(
    store: std::sync::Arc<dyn TokenStore>,
    timeout: std::time::Duration,
) -> Result<Option<String>, AuthError> {
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(move || store.load())).await {
        Ok(Ok(result)) => result,
        Ok(Err(join)) => Err(AuthError::Store(format!(
            "token store read panicked: {join}"
        ))),
        Err(_) => Err(still_pending()),
    }
}

/// [`load_guarded`] for a caller that is not async. A read that never answers is left
/// on its thread.
pub fn load_guarded_blocking(
    store: std::sync::Arc<dyn TokenStore>,
    timeout: std::time::Duration,
) -> Result<Option<String>, AuthError> {
    blocking_guarded(timeout, move || store.load())
}

/// [`TokenStore::replace_for_user`] for a caller that is not async, with the guard of
/// [`load_guarded_blocking`].
pub fn replace_guarded_blocking(
    store: std::sync::Arc<dyn TokenStore>,
    blob: String,
    user_id: String,
    timeout: std::time::Duration,
) -> Result<bool, AuthError> {
    blocking_guarded(timeout, move || store.replace_for_user(&blob, &user_id))
}

/// Run `op` on its own thread and wait `timeout` for it.
fn blocking_guarded<T: Send + 'static>(
    timeout: std::time::Duration,
    op: impl FnOnce() -> Result<T, AuthError> + Send + 'static,
) -> Result<T, AuthError> {
    let (done, answer) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("token-store-read".into())
        .spawn(move || {
            // Nobody waits any more after the timeout.
            let _ = done.send(op());
        })
        .map_err(|e| AuthError::Store(format!("token store read: {e}")))?;
    match answer.recv_timeout(timeout) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(still_pending()),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(AuthError::Store("token store read panicked".into()))
        }
    }
}

fn still_pending() -> AuthError {
    AuthError::Store(
        "token store read still pending — the OS credential store is likely waiting \
         for user authorization (unlock the keychain / answer the prompt), or switch \
         backends: gogo config set auth.token_store file"
            .into(),
    )
}

/// Selected by `auth.token_store` — and ONLY by that (A6: no probing, no fallback).
pub fn open(kind: crate::config::TokenStoreKind) -> std::sync::Arc<dyn TokenStore> {
    match kind {
        crate::config::TokenStoreKind::Keyring => std::sync::Arc::new(KeyringStore),
        crate::config::TokenStoreKind::File => std::sync::Arc::new(FileStore::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temporary folder that is 0700 whatever the umask (a 002 one makes 0775, which
    /// gogo refuses as a place for its files).
    fn private_tmp() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    #[test]
    fn file_store_round_trip_and_clear() {
        let dir = private_tmp();
        let store = FileStore::at(dir.path().join("tokens.json"));

        assert_eq!(store.load().unwrap(), None);
        store.save("{\"access_token\":\"x\"}").unwrap();
        assert_eq!(
            store.load().unwrap().as_deref(),
            Some("{\"access_token\":\"x\"}")
        );

        // 0600; a folder that exists is not chmod'ed (a made one is 0700, see below).
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("tokens.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
        store.clear().unwrap(); // clear is idempotent
    }

    #[test]
    fn file_store_tightens_wide_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_tmp();
        let path = dir.path().join("tokens.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        FileStore::at(&path).save("blob").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    fn tokens(user: &str) -> String {
        format!(
            r#"{{"{}":{{"user_id":"{user}"}}}}"#,
            gog_warp::constants::GALAXY_CLIENT_ID
        )
    }

    #[test]
    fn a_blob_names_its_account_by_the_galaxy_token() {
        assert_eq!(blob_user_id(&tokens("5")).as_deref(), Some("5"));
        for blob in [
            "",
            "{}",
            "[]",
            "nope",
            r#"{"other":{"user_id":"5"}}"#,
            &tokens(""),
        ] {
            assert_eq!(blob_user_id(blob), None, "{blob}");
        }
    }

    #[test]
    fn the_file_store_replaces_only_the_same_accounts_tokens() {
        let dir = private_tmp();
        let store = FileStore::at(dir.path().join("tokens.json"));
        // Nothing held: nothing written, and no file made.
        assert!(!store.replace_for_user(&tokens("5"), "5").unwrap());
        assert_eq!(store.load().unwrap(), None);
        store.save(&tokens("5")).unwrap();
        // Another account's, or no account's, is left alone.
        assert!(!store.replace_for_user(&tokens("5"), "6").unwrap());
        assert_eq!(store.load().unwrap(), Some(tokens("5")));
        std::fs::write(dir.path().join("tokens.json"), "garbage").unwrap();
        assert!(!store.replace_for_user(&tokens("5"), "5").unwrap());
        assert_eq!(store.load().unwrap().as_deref(), Some("garbage"));
        store.save(&tokens("5")).unwrap();
        let newer = format!("{} ", tokens("5"));
        assert!(store.replace_for_user(&newer, "5").unwrap());
        assert_eq!(store.load().unwrap(), Some(newer));
    }

    /// The change of the tokens file waits for whoever holds its lock, and takes it
    /// whole: replacing, saving and clearing all go through it.
    #[test]
    fn the_file_store_holds_its_lock_across_a_change() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = private_tmp();
        let path = dir.path().join("tokens.json");
        let store = std::sync::Arc::new(FileStore::at(&path));
        store.save(&tokens("5")).unwrap();
        type Op = fn(&FileStore);
        let ops: [(&str, Op); 3] = [
            ("replace", |s| {
                s.replace_for_user(&tokens("5"), "5").unwrap();
            }),
            ("save", |s| s.save(&tokens("5")).unwrap()),
            ("clear", |s| s.clear().unwrap()),
        ];
        for (name, op) in ops {
            store.save(&tokens("5")).unwrap();
            let holder = store.lock(true).unwrap();
            let (done, finished) = mpsc::channel();
            let thread = {
                let store = std::sync::Arc::clone(&store);
                std::thread::spawn(move || {
                    op(&store);
                    done.send(()).unwrap();
                })
            };
            assert!(
                finished.recv_timeout(Duration::from_millis(300)).is_err(),
                "{name} did not wait for the lock"
            );
            drop(holder);
            finished
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("{name} never got the lock"));
            thread.join().unwrap();
        }
    }

    fn chmod(p: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode_of(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn the_file_store_makes_a_private_folder_and_files_and_leaves_a_readable_one_alone() {
        let area = private_tmp();
        // Missing: not made by a read or a clear, made 0700 by a save.
        let dir = area.path().join("a").join("b");
        let store = FileStore::at(dir.join("tokens.json"));
        assert_eq!(store.load().unwrap(), None);
        store.clear().unwrap();
        assert!(!area.path().join("a").exists());
        store.save(&tokens("5")).unwrap();
        assert_eq!(mode_of(&dir), 0o700);
        assert_eq!(mode_of(&dir.join("tokens.json")), 0o600);
        assert_eq!(mode_of(&dir.join("tokens.json.lock")), 0o600);
        // A folder that exists is not chmod'ed (closed to others is enough).
        chmod(&dir, 0o755);
        store.save(&tokens("6")).unwrap();
        assert_eq!(mode_of(&dir), 0o755);
        assert_eq!(store.load().unwrap(), Some(tokens("6")));
        // A lock an older version made wide is closed.
        chmod(&dir.join("tokens.json.lock"), 0o644);
        store.save(&tokens("7")).unwrap();
        assert_eq!(mode_of(&dir.join("tokens.json.lock")), 0o600);
    }

    #[test]
    fn a_folder_others_can_change_is_refused_and_no_token_is_in_the_message() {
        let area = private_tmp();
        let dir = area.path().join("d");
        std::fs::create_dir(&dir).unwrap();
        chmod(&dir, 0o700);
        let store = FileStore::at(dir.join("tokens.json"));
        store.save(&tokens("5")).unwrap();
        for mode in [0o770, 0o707, 0o777] {
            chmod(&dir, mode);
            for e in [
                store.load().unwrap_err(),
                store.save(&tokens("secret-blob")).unwrap_err(),
                store.clear().unwrap_err(),
            ] {
                let e = e.to_string();
                assert!(e.contains("chmod 700"), "{e}");
                assert!(!e.contains("secret-blob") && !e.contains("user_id"), "{e}");
            }
        }
        chmod(&dir, 0o700);
        assert_eq!(store.load().unwrap(), Some(tokens("5")));
    }

    #[test]
    fn a_link_in_a_shared_parent_does_not_redirect_the_tokens() {
        let area = private_tmp();
        let victim = area.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        chmod(&victim, 0o700);
        std::fs::write(victim.join("tokens.json"), "precious").unwrap();
        let shared = area.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        chmod(&shared, 0o700);
        std::os::unix::fs::symlink(&victim, shared.join("gogo")).unwrap();
        chmod(&shared, 0o777);
        let store = FileStore::at(shared.join("gogo").join("tokens.json"));
        assert!(store.save(&tokens("5")).is_err());
        assert!(store.load().is_err());
        assert!(store.clear().is_err());
        assert_eq!(
            std::fs::read_to_string(victim.join("tokens.json")).unwrap(),
            "precious"
        );
        assert!(!victim.join("tokens.json.lock").exists());
    }

    #[test]
    fn a_trusted_link_at_tokens_json_stays_a_link_and_its_target_gets_the_save() {
        let area = private_tmp();
        let (home, real) = (area.path().join("home"), area.path().join("real"));
        for d in [&home, &real] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        std::fs::write(real.join("tokens.json"), tokens("5")).unwrap();
        chmod(&real.join("tokens.json"), 0o644);
        std::os::unix::fs::symlink(real.join("tokens.json"), home.join("tokens.json")).unwrap();
        let store = FileStore::at(home.join("tokens.json"));
        assert_eq!(store.load().unwrap(), Some(tokens("5")));
        store.save(&tokens("6")).unwrap();
        assert!(
            std::fs::symlink_metadata(home.join("tokens.json"))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(real.join("tokens.json")).unwrap(),
            tokens("6")
        );
        assert_eq!(mode_of(&real.join("tokens.json")), 0o600);
        // Clearing empties the target, then removes the link.
        store.clear().unwrap();
        assert!(!home.join("tokens.json").exists() && real.join("tokens.json").exists());
        assert_eq!(
            std::fs::metadata(real.join("tokens.json")).unwrap().len(),
            0
        );
        assert_eq!(store.load().unwrap(), None);
    }

    #[test]
    fn signing_out_through_a_link_to_a_file_that_is_not_emptied_leaves_it_and_removes_the_link() {
        let area = private_tmp();
        let (home, real) = (area.path().join("home"), area.path().join("real"));
        for d in [&home, &real] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        let (link, target) = (home.join("tokens.json"), real.join("tokens.json"));
        std::fs::write(&target, tokens("5")).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let store = FileStore::at(&link);
        // A target folder others can change: the link is not trusted, nothing is opened.
        chmod(&real, 0o777);
        store.clear().unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), tokens("5"));
        chmod(&real, 0o700);
        // A target with another name: left.
        std::os::unix::fs::symlink(&target, &link).unwrap();
        std::fs::hard_link(&target, real.join("other")).unwrap();
        store.clear().unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), tokens("5"));
        std::fs::remove_file(real.join("other")).unwrap();
        // A link to nothing: just removed.
        std::fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        store.clear().unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn a_target_that_is_left_is_named_and_the_link_is_removed() {
        let area = private_tmp();
        let (home, real) = (area.path().join("home"), area.path().join("real"));
        for d in [&home, &real] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        let (link, target) = (home.join("tokens.json"), real.join("tokens.json"));
        let store = FileStore::at(&link);
        use std::os::unix::fs::FileTypeExt as _;
        let log = crate::test_util::Captured::default();
        // Larger than a tokens file: left.
        let big = std::fs::File::create(&target).unwrap();
        big.set_len(MAX_TOKENS_BYTES + 1).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        log.during(|| store.clear().unwrap());
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(
            std::fs::metadata(&target).unwrap().len(),
            MAX_TOKENS_BYTES + 1
        );
        // Not a regular file (a FIFO): never opened, left.
        std::fs::remove_file(&target).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&target)
            .status()
            .unwrap();
        assert!(made.success());
        std::os::unix::fs::symlink(&target, &link).unwrap();
        log.during(|| store.clear().unwrap());
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(
            std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_fifo()
        );
        let text = log.text();
        assert_eq!(text.matches("the tokens are still in").count(), 2, "{text}");
        assert_eq!(text.matches(target.to_str().unwrap()).count(), 2, "{text}");
    }

    #[test]
    fn a_link_in_a_folder_others_can_change_is_not_followed() {
        let area = private_tmp();
        let (home, real) = (area.path().join("home"), area.path().join("real"));
        for d in [&home, &real] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        std::fs::write(real.join("tokens.json"), "precious").unwrap();
        std::os::unix::fs::symlink(real.join("tokens.json"), home.join("tokens.json")).unwrap();
        // The folder holding the link can be changed by others: refused, even for the
        // lock and the file alike. (A folder that is 0777 is refused as the folder
        // itself, so the link is one level down.)
        let inner = home.join("in");
        std::fs::create_dir(&inner).unwrap();
        std::fs::rename(home.join("tokens.json"), inner.join("tokens.json")).unwrap();
        std::os::unix::fs::symlink("in/tokens.json", home.join("tokens.json")).unwrap();
        chmod(&inner, 0o777);
        let store = FileStore::at(home.join("tokens.json"));
        // `in` holds a link and is shared: the link at `in/tokens.json` is not followed.
        assert!(store.load().is_err());
        assert_eq!(
            std::fs::read_to_string(real.join("tokens.json")).unwrap(),
            "precious"
        );
    }

    #[test]
    fn probe_refuses_what_a_save_would_before_any_sign_in_and_makes_nothing() {
        let area = private_tmp();
        let dir = area.path().join("d");
        let store = FileStore::at(dir.join("tokens.json"));
        // A missing folder is fine and is not made.
        store.probe().unwrap();
        assert!(!dir.exists());
        // But not where a save could not make it: a link to nothing on the way, or a
        // parent others can change. Nothing is made either.
        let gone = area.path().join("gone");
        std::os::unix::fs::symlink(&gone, area.path().join("dangling")).unwrap();
        let e = FileStore::at(area.path().join("dangling").join("x").join("tokens.json"))
            .probe()
            .unwrap_err()
            .to_string();
        assert!(e.contains("link to nothing"), "{e}");
        let shared = area.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        chmod(&shared, 0o700);
        chmod(&shared, 0o777);
        let e = FileStore::at(shared.join("gogo").join("tokens.json"))
            .probe()
            .unwrap_err()
            .to_string();
        assert!(e.contains("others"), "{e}");
        assert!(!gone.exists() && !shared.join("gogo").exists());
        store.save(&tokens("5")).unwrap();
        store.probe().unwrap();
        for mode in [0o770, 0o707, 0o777] {
            chmod(&dir, mode);
            let e = store.probe().unwrap_err().to_string();
            assert!(e.contains("chmod 700"), "{e}");
        }
        chmod(&dir, 0o755);
        store.probe().unwrap();
    }

    #[test]
    fn probe_refuses_a_link_a_save_would_refuse() {
        let area = private_tmp();
        let (home, real) = (area.path().join("home"), area.path().join("real"));
        for d in [&home, &real] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        let link = home.join("tokens.json");
        let store = FileStore::at(&link);
        // To nothing.
        std::os::unix::fs::symlink(real.join("tokens.json"), &link).unwrap();
        let e = store.probe().unwrap_err().to_string();
        assert!(e.contains("remove the link or create the file"), "{e}");
        // To a file in a folder others can change.
        std::fs::write(real.join("tokens.json"), tokens("5")).unwrap();
        chmod(&real, 0o777);
        let e = store.probe().unwrap_err().to_string();
        assert!(e.contains("not the user's"), "{e}");
        // To a file in a private folder: fine. Nothing was written either way.
        chmod(&real, 0o700);
        store.probe().unwrap();
        assert_eq!(names_in(&real), ["tokens.json"]);
        assert_eq!(names_in(&home), ["tokens.json"]);
    }

    #[test]
    fn a_link_to_a_file_in_a_folder_others_can_change_is_refused() {
        let area = private_tmp();
        let (home, real) = (area.path().join("home"), area.path().join("real"));
        for d in [&home, &real] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        std::fs::write(real.join("tokens.json"), tokens("5")).unwrap();
        std::os::unix::fs::symlink(real.join("tokens.json"), home.join("tokens.json")).unwrap();
        let store = FileStore::at(home.join("tokens.json"));
        // The target's folder is shared (not sticky): someone else could have planted the
        // file, or its temp name. Neither a read nor a save goes there.
        chmod(&real, 0o777);
        let e = store.load().unwrap_err().to_string();
        assert!(e.contains("not the user's"), "{e}");
        assert!(!e.contains("user_id"), "{e}");
        assert!(store.save(&tokens("6")).is_err());
        assert_eq!(names_in(&real), ["tokens.json"]);
        assert_eq!(
            std::fs::read_to_string(real.join("tokens.json")).unwrap(),
            tokens("5")
        );
        // A private folder is fine again.
        chmod(&real, 0o700);
        assert_eq!(store.load().unwrap(), Some(tokens("5")));
    }

    #[test]
    fn a_link_to_nothing_says_how_to_put_it_right() {
        let area = private_tmp();
        std::os::unix::fs::symlink(area.path().join("gone"), area.path().join("tokens.json"))
            .unwrap();
        let store = FileStore::at(area.path().join("tokens.json"));
        for e in [store.load().unwrap_err(), store.save("x").unwrap_err()] {
            let e = e.to_string();
            assert!(e.contains("remove the link or create the file"), "{e}");
        }
    }

    #[test]
    fn guessable_temp_names_planted_in_the_folder_do_not_fail_a_save() {
        let area = private_tmp();
        let path = area.path().join("tokens.json");
        let pid = std::process::id();
        // Every name an older version, or a guess at the pid and counter, would try.
        for n in 0..64 {
            for name in [
                format!(".tokens.json.{pid}-{n}.tmp"),
                format!(".tokens.json.{pid}-{n}-0000000000000000.tmp"),
                "tokens.json.tmp".to_string(),
            ] {
                std::fs::write(area.path().join(name), "planted").unwrap();
            }
        }
        let before = names_in(area.path());
        let store = FileStore::at(&path);
        for _ in 0..3 {
            store.save(&tokens("5")).unwrap();
        }
        assert_eq!(store.load().unwrap().as_deref(), Some(tokens("5").as_str()));
        for name in &before {
            if name != "tokens.json" {
                assert_eq!(
                    std::fs::read_to_string(area.path().join(name)).unwrap(),
                    "planted",
                    "{name}"
                );
            }
        }
        // The saves left no temp file of their own.
        let new: Vec<_> = names_in(area.path())
            .into_iter()
            .filter(|n| !before.contains(n))
            .collect();
        assert_eq!(new, ["tokens.json", "tokens.json.lock"]);
    }

    #[test]
    fn a_wide_tokens_file_is_closed_on_load_through_the_handle_and_its_content_is_kept() {
        let dir = private_tmp();
        let path = dir.path().join("tokens.json");
        let store = FileStore::at(&path);
        for wide in [0o644, 0o640, 0o604, 0o755, 0o666] {
            std::fs::write(&path, tokens("5")).unwrap();
            chmod(&path, wide);
            assert_eq!(store.load().unwrap().as_deref(), Some(tokens("5").as_str()));
            assert_eq!(mode_of(&path) & 0o077, 0, "{wide:o}");
            // The user's bits stay.
            assert_eq!(mode_of(&path) & 0o700, wide & 0o700, "{wide:o}");
        }
        // A private one is left as it is, a missing one is no error.
        chmod(&path, 0o400);
        store.load().unwrap();
        assert_eq!(mode_of(&path), 0o400);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(store.load().unwrap(), None);
        assert!(!path.exists());
    }

    #[test]
    fn a_trusted_link_s_target_is_closed_on_load_too() {
        let area = private_tmp();
        let (real, home) = (area.path().join("real"), area.path().join("home"));
        for d in [&real, &home] {
            std::fs::create_dir(d).unwrap();
            chmod(d, 0o700);
        }
        std::fs::write(real.join("tokens.json"), tokens("5")).unwrap();
        chmod(&real.join("tokens.json"), 0o644);
        std::os::unix::fs::symlink(real.join("tokens.json"), home.join("tokens.json")).unwrap();
        let store = FileStore::at(home.join("tokens.json"));
        assert_eq!(store.load().unwrap().as_deref(), Some(tokens("5").as_str()));
        assert_eq!(mode_of(&real.join("tokens.json")), 0o600);
        assert!(home.join("tokens.json").is_symlink());
    }

    #[test]
    fn a_folder_at_tokens_json_has_one_clear_message_and_nothing_in_it_is_touched() {
        let area = private_tmp();
        let path = area.path().join("tokens.json");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("inner"), "keep").unwrap();
        let store = FileStore::at(&path);
        let said = |e: AuthError| e.to_string();
        for e in [
            store.load().map(|_| ()).unwrap_err(),
            store.save(&tokens("5")).unwrap_err(),
            store
                .replace_for_user(&tokens("5"), "5")
                .map(|_| ())
                .unwrap_err(),
            store.clear().unwrap_err(),
        ] {
            let m = said(e);
            assert!(m.contains("is a folder, not a file"), "{m}");
            assert!(m.contains("move or remove it"), "{m}");
            assert!(!m.contains("EISDIR") && !m.contains("os error"), "{m}");
        }
        assert_eq!(std::fs::read_to_string(path.join("inner")).unwrap(), "keep");
        assert_eq!(names_in(&path), ["inner"]);
    }

    #[test]
    fn a_trusted_link_to_a_folder_at_tokens_json_has_the_folder_message_for_load_and_save() {
        let area = private_tmp();
        let real = area.path().join("real");
        std::fs::create_dir(&real).unwrap();
        chmod(&real, 0o700);
        let path = area.path().join("tokens.json");
        std::os::unix::fs::symlink(&real, &path).unwrap();
        let store = FileStore::at(&path);
        for e in [
            store.load().map(|_| ()).unwrap_err(),
            store.save(&tokens("5")).unwrap_err(),
        ] {
            let m = e.to_string();
            assert!(m.contains("is a folder, not a file"), "{m}");
        }
        assert!(path.is_symlink() && names_in(&real).is_empty());
    }

    #[test]
    fn signing_out_unlinks_a_trusted_link_to_a_folder_and_never_touches_the_target() {
        let area = private_tmp();
        let real = area.path().join("real");
        std::fs::create_dir(&real).unwrap();
        chmod(&real, 0o700);
        std::fs::write(real.join("inner"), "keep").unwrap();
        let path = area.path().join("tokens.json");
        std::os::unix::fs::symlink(&real, &path).unwrap();
        FileStore::at(&path).clear().unwrap();
        assert!(!path.is_symlink() && !path.exists());
        assert_eq!(std::fs::read_to_string(real.join("inner")).unwrap(), "keep");
        assert_eq!(names_in(&real), ["inner"]);
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn signing_out_removes_the_tokens_left_in_temp_files_too() {
        let area = private_tmp();
        let store = FileStore::at(area.path().join("tokens.json"));
        store.save(&tokens("5")).unwrap();
        let victim = area.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        std::fs::write(area.path().join(".tokens.json.99-1.tmp"), tokens("5")).unwrap();
        std::os::unix::fs::symlink(&victim, area.path().join(".tokens.json.99-2.tmp")).unwrap();
        std::fs::write(area.path().join(".other.99-1.tmp"), "x").unwrap();
        store.clear().unwrap();
        assert_eq!(
            names_in(area.path()),
            [
                ".other.99-1.tmp",
                ".tokens.json.99-2.tmp",
                "tokens.json.lock",
                "victim"
            ]
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    }

    #[test]
    fn open_maps_configured_kind_no_fallback() {
        // Structural: both kinds construct; keyring availability is only probed
        // explicitly (A6), never at open() time.
        use crate::config::TokenStoreKind::{File, Keyring};
        assert_eq!(open(Keyring).kind(), Some(Keyring));
        assert_eq!(open(File).kind(), Some(File));
    }
}

#[cfg(test)]
mod guarded_tests {
    use super::*;
    use std::sync::Arc;

    struct HangingStore;
    impl TokenStore for HangingStore {
        fn load(&self) -> Result<Option<String>, AuthError> {
            std::thread::sleep(std::time::Duration::from_millis(500));
            Ok(None)
        }
        fn save(&self, _blob: &str) -> Result<(), AuthError> {
            Ok(())
        }
        fn clear(&self) -> Result<(), AuthError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn guarded_read_fails_loudly_when_store_never_answers() {
        let err = load_guarded(Arc::new(HangingStore), std::time::Duration::from_millis(50))
            .await
            .unwrap_err();
        match err {
            AuthError::Store(msg) => assert!(msg.contains("user authorization"), "{msg}"),
            other => panic!("expected Store error, got {other:?}"),
        }
    }

    #[test]
    fn a_blocking_read_gives_up_too() {
        let wait = std::time::Duration::from_millis(50);
        let err = load_guarded_blocking(Arc::new(HangingStore), wait).unwrap_err();
        assert!(matches!(err, AuthError::Store(m) if m.contains("user authorization")));
    }

    #[tokio::test]
    async fn guarded_read_passes_through_within_budget() {
        struct OkStore;
        impl TokenStore for OkStore {
            fn load(&self) -> Result<Option<String>, AuthError> {
                Ok(Some("blob".into()))
            }
            fn save(&self, _blob: &str) -> Result<(), AuthError> {
                Ok(())
            }
            fn clear(&self) -> Result<(), AuthError> {
                Ok(())
            }
        }
        assert_eq!(
            load_guarded(Arc::new(OkStore), std::time::Duration::from_secs(5))
                .await
                .unwrap(),
            Some("blob".into())
        );
    }
}
