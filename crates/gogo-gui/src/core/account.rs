//! The signed-in account, behind a trait so that tests inject one (design 25 §2).
//!
//! A session never leaves this module as anything but a [`TokenProvider`].

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use gogo::auth::{Session, TokenProvider, store::TokenStore};
use gogo::gog::error::AuthError;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

#[async_trait]
pub(crate) trait Account: Send + Sync {
    /// The session, or `None` when nobody is signed in.
    async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError>;

    /// The account's user name. Never the email address.
    async fn username(&self, session: &dyn TokenProvider) -> Result<Option<String>, AuthError> {
        gogo::auth::username(session).await
    }

    /// Whether a sign-in could be kept: asked before the browser opens (design 02
    /// §3). Blocks.
    fn probe(&self) -> Result<(), AuthError> {
        Ok(())
    }

    /// Exchange a pasted code for a session and keep it.
    async fn login(&self, code: Zeroizing<String>) -> Result<(), AuthError>;

    /// Keep a refreshed token (design 02 §4).
    async fn persist(&self) -> Result<(), AuthError> {
        Ok(())
    }

    /// Remove the stored sign-in; nobody is signed in afterwards. When it fails, the
    /// sign-in stays.
    async fn sign_out(&self) -> Result<(), AuthError>;
}

/// The account in the configured token store, shared with the CLI.
pub(crate) struct StoredAccount {
    store: Arc<dyn TokenStore>,
    /// `None` until the store has been read.
    session: Mutex<Option<Option<Arc<Session>>>>,
    /// Held over every write of the store after a sign-in, and over a sign-out and
    /// its reset of `session`: a write under way can't bring a sign-in back. Never
    /// taken while `session` is held.
    writes: Arc<Mutex<()>>,
    /// The state dir that gets the account note for the game launchers' session
    /// records; `None` writes none (tests).
    notes: Option<PathBuf>,
}

impl StoredAccount {
    pub(crate) fn new(store: Arc<dyn TokenStore>, notes: Option<PathBuf>) -> Self {
        StoredAccount {
            store,
            session: Mutex::new(None),
            writes: Arc::default(),
            notes,
        }
    }

    /// Note the account of `session` for the launchers, whenever one is loaded: a
    /// sign-in from before the note existed gets one too.
    fn note(&self, session: Option<&Session>) {
        let Some(dir) = &self.notes else {
            return;
        };
        let noted = match session.and_then(|s| s.user_id()) {
            Some(id) => gogo::state::sessions::note_account_in(dir, id),
            None => gogo::state::sessions::forget_account_in(dir),
        };
        if let Err(e) = noted {
            tracing::warn!(
                "the account note could not be written: {}",
                super::log_line(&format!("{e:#}"))
            );
        }
    }

    async fn restored(&self) -> Result<Option<Arc<Session>>, AuthError> {
        let mut cached = self.session.lock().await;
        if let Some(session) = &*cached {
            return Ok(session.clone());
        }
        let session = match Session::restore(Arc::clone(&self.store)).await {
            Ok(session) => Some(Arc::new(session)),
            Err(AuthError::Unauthorized) => None,
            // Not remembered: a keychain nobody answered is asked again next time.
            Err(e) => return Err(e),
        };
        self.note(session.as_deref());
        *cached = Some(session.clone());
        Ok(session)
    }
}

#[async_trait]
impl Account for StoredAccount {
    async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError> {
        Ok(self.restored().await?.map(|s| s as Arc<dyn TokenProvider>))
    }

    fn probe(&self) -> Result<(), AuthError> {
        self.store.probe()
    }

    async fn login(&self, code: Zeroizing<String>) -> Result<(), AuthError> {
        let store = Arc::clone(&self.store);
        let runtime = tokio::runtime::Handle::current();
        // The keychain write inside can wait for the user: not on a runtime worker.
        let session = tokio::task::spawn_blocking(move || {
            runtime.block_on(Session::login(&code, store.as_ref()))
        })
        .await
        .map_err(|_| AuthError::Upstream("the sign-in did not finish".into()))??;
        self.note(Some(&session));
        *self.session.lock().await = Some(Some(Arc::new(session)));
        Ok(())
    }

    async fn persist(&self) -> Result<(), AuthError> {
        let writing = Arc::clone(&self.writes).lock_owned().await;
        let Some(Some(session)) = self.session.lock().await.clone() else {
            return Ok(());
        };
        let store = Arc::clone(&self.store);
        // A keychain write can wait for the user: never on a runtime worker. The
        // lock goes with it, so that dropping this future doesn't release it early.
        tokio::task::spawn_blocking(move || {
            let _writing = writing;
            session.persist_if_changed(&store)
        })
        .await
        .map_err(|_| AuthError::Store("the token store write did not finish".into()))?
    }

    async fn sign_out(&self) -> Result<(), AuthError> {
        let writing = Arc::clone(&self.writes).lock_owned().await;
        let store = Arc::clone(&self.store);
        let (cleared, writing) = tokio::task::spawn_blocking(move || (store.clear(), writing))
            .await
            .map_err(|_| AuthError::Store("the token store write did not finish".into()))?;
        cleared?;
        self.note(None);
        *self.session.lock().await = Some(None);
        drop(writing);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::mpsc;

    use super::*;

    /// A token store in memory, whose next write can be made to wait.
    #[derive(Default)]
    struct Memory {
        blob: StdMutex<Option<String>>,
        saves: StdMutex<usize>,
        /// Told of the write, which then waits to be let go.
        hold: StdMutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
        stuck: bool,
    }

    impl TokenStore for Memory {
        fn load(&self) -> Result<Option<String>, AuthError> {
            Ok(self.blob.lock().unwrap().clone())
        }

        fn save(&self, blob: &str) -> Result<(), AuthError> {
            if let Some((writing, go)) = self.hold.lock().unwrap().take() {
                writing.send(()).unwrap();
                go.recv().unwrap();
            }
            *self.saves.lock().unwrap() += 1;
            *self.blob.lock().unwrap() = Some(blob.to_string());
            Ok(())
        }

        fn clear(&self) -> Result<(), AuthError> {
            if self.stuck {
                return Err(AuthError::Store("made up".into()));
            }
            *self.blob.lock().unwrap() = None;
            Ok(())
        }
    }

    /// A made-up sign-in, spaced as gog-warp never writes it, so that the first
    /// `persist` has something to write. Fresh, so nothing refreshes it.
    fn signed_in(stuck: bool) -> Arc<Memory> {
        let client = gog_warp::constants::GALAXY_CLIENT_ID;
        let now = jiff::Timestamp::now().as_second();
        let blob = format!(
            r#"{{ "{client}" : {{ "access_token" : "made-up", "refresh_token" : "made-up",
            "user_id" : "7", "expires_in" : 86400, "token_type" : "bearer",
            "scope" : null, "session_id" : "made-up", "login_time" : {now} }} }}"#
        );
        Arc::new(Memory {
            blob: StdMutex::new(Some(blob)),
            stuck,
            ..Memory::default()
        })
    }

    #[tokio::test]
    async fn nothing_is_written_after_a_sign_out() {
        let store = signed_in(false);
        let account = StoredAccount::new(store.clone(), None);
        assert!(account.session().await.unwrap().is_some());

        account.sign_out().await.unwrap();
        account.persist().await.unwrap();

        assert!(account.session().await.unwrap().is_none());
        assert_eq!(*store.saves.lock().unwrap(), 0);
        assert_eq!(*store.blob.lock().unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_write_under_way_does_not_bring_the_sign_in_back() {
        let store = signed_in(false);
        let (writing, written) = mpsc::channel();
        let (go, wait) = mpsc::channel();
        *store.hold.lock().unwrap() = Some((writing, wait));
        let account = Arc::new(StoredAccount::new(store.clone(), None));
        account.session().await.unwrap();

        let kept = Arc::clone(&account);
        let persist = tokio::spawn(async move { kept.persist().await });
        written.recv().unwrap();
        // Its task is dropped, as a source read again drops one; the write goes on.
        persist.abort();
        let _ = persist.await;
        let leaving = Arc::clone(&account);
        let sign_out = tokio::spawn(async move { leaving.sign_out().await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!sign_out.is_finished(), "it waits for the write");
        go.send(()).unwrap();
        sign_out.await.unwrap().unwrap();

        assert_eq!(*store.saves.lock().unwrap(), 1);
        assert_eq!(*store.blob.lock().unwrap(), None);
        assert!(account.session().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_loaded_sign_in_is_noted_and_a_sign_out_removes_the_note() {
        let notes = tempfile::tempdir().unwrap();
        let note = notes.path().join(gogo::state::sessions::ACCOUNT_FILE);
        let store = signed_in(false);
        let account = StoredAccount::new(store.clone(), Some(notes.path().to_path_buf()));
        let session = account.session().await.unwrap().unwrap();
        let id = session.user_id().unwrap();
        assert_eq!(std::fs::read_to_string(&note).unwrap(), format!("{id}\n"));
        account.sign_out().await.unwrap();
        assert!(!note.exists());
    }

    #[tokio::test]
    async fn a_sign_in_that_cannot_be_removed_stays() {
        let store = signed_in(true);
        let account = StoredAccount::new(store.clone(), None);
        account.session().await.unwrap();

        assert!(account.sign_out().await.is_err());

        assert!(account.session().await.unwrap().is_some());
        assert!(store.blob.lock().unwrap().is_some());
    }
}
