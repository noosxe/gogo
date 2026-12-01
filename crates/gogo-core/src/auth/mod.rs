//! Authentication: [`Session`] (gog-warp wrapper) behind [`TokenProvider`], token
//! storage in [`store`] (`docs/design/02`).
//!
//! Review B2: callers request `bearer()` per API call; gog-warp caches tokens and
//! refreshes lazily, so each call is cheap — and the API-layer 401 path stays a pure
//! safety net (clock skew, revocation).
//!
//! Review C3 (implementation check, resolved): gog-warp's `Core` pins its own client
//! constants and its `get_token_with_code` takes no credential arguments, so
//! `[auth] client_id`/`client_secret` overrides **cannot be injected** into the current
//! upstream. The config keys stay reserved (05 §3) and apply only if we ever vendor the
//! auth files (09 §4).

pub mod browser;
pub mod sign_out;
pub mod store;

use crate::gog::error::AuthError;

/// The one real seam (docs/design/01 §2): everything below `auth` depends on this
/// interface, not on gog-warp — tests inject a static token.
#[async_trait::async_trait]
pub trait TokenProvider: Send + Sync {
    /// Always-fresh access token.
    async fn bearer(&self) -> Result<String, AuthError>;
    fn user_id(&self) -> Option<u64>;
    /// The wrapped gog-warp `Core`, when this provider is the live session —
    /// the depot lane needs the content-system API (design 14 §5). Test
    /// providers return `None` and depot commands refuse them.
    fn gog_warp_core(&self) -> Option<&gog_warp::Core> {
        None
    }
}

/// Keeps a session's tokens in its store.
#[async_trait::async_trait]
pub trait Keep: Send + Sync {
    /// Store them if they changed. A failure is the keeper's to report.
    async fn keep(&self);
}

/// `inner`, refreshing one at a time under `lock`: gog-warp has no lock of its own,
/// so a frontend that shares one session between its jobs hands this to whatever
/// takes a provider. A refresh may rotate the refresh token, so what it gives is
/// kept at once, before it is used.
///
/// The raw core ([`TokenProvider::gog_warp_core`]) is not guarded: its calls refresh
/// the Galaxy token by themselves when they find it expired, outside the lock and
/// without keeping it. Refresh through [`TokenProvider::bearer`] just before using
/// it, and keep the session afterwards.
pub struct OneRefresh<'a> {
    pub inner: &'a dyn TokenProvider,
    pub lock: &'a tokio::sync::Mutex<()>,
    pub keeper: &'a dyn Keep,
}

#[async_trait::async_trait]
impl TokenProvider for OneRefresh<'_> {
    async fn bearer(&self) -> Result<String, AuthError> {
        let _one = self.lock.lock().await;
        let bearer = self.inner.bearer().await;
        // A refresh that failed may still have rotated the token.
        self.keeper.keep().await;
        bearer
    }

    fn user_id(&self) -> Option<u64> {
        self.inner.user_id()
    }

    fn gog_warp_core(&self) -> Option<&gog_warp::Core> {
        self.inner.gog_warp_core()
    }
}

/// An OS keychain waiting on a user must not hang the command.
const STORE_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Live impl wrapping `gog_warp::Core` (scope per docs/design/01 §2: token exchange,
/// refresh, user data — the owned-ids endpoint is out of the library path entirely,
/// review A1).
pub struct Session {
    core: gog_warp::Core,
    /// Last blob handed to a `TokenStore`; drives persist-if-changed (02 §4).
    last_persisted: std::sync::Mutex<Option<String>>,
}

impl Session {
    /// Browser paste-code flow (docs/design/02 §2): gog-warp performs the token
    /// exchange; we never call the token endpoint ourselves. The frontend calls
    /// [`store::TokenStore::probe`] *before* opening the browser (A6).
    pub async fn login(code: &str, store: &dyn store::TokenStore) -> Result<Self, AuthError> {
        let core = gog_warp::Core::new();
        core.get_token_with_code(code.to_string()).await?;
        let session = Self {
            core,
            last_persisted: std::sync::Mutex::new(None),
        };
        session.persist(store)?;
        Ok(session)
    }

    /// Restore from a [`store::TokenStore`] blob (`deserialize_tokens` — 02 §4).
    /// Nothing stored → `Unauthorized` ("run gogo login").
    pub async fn restore(store: std::sync::Arc<dyn store::TokenStore>) -> Result<Self, AuthError> {
        let blob = store::load_guarded(store, STORE_WAIT)
            .await?
            .ok_or(AuthError::Unauthorized)?;
        let core = gog_warp::Core::new();
        core.deserialize_tokens(&blob)
            .map_err(|e| AuthError::Deserialize(crate::redact::describe_error(&e)))?;
        Ok(Self {
            core,
            last_persisted: std::sync::Mutex::new(Some(blob)),
        })
    }

    fn persist(&self, store: &dyn store::TokenStore) -> Result<(), AuthError> {
        let blob = self.core.serialize_tokens()?;
        *self.last_persisted.lock().expect("persist lock") = Some(blob.clone());
        store.save(&blob)
    }

    /// After any refresh, compare `serialize_tokens()` with the stored snapshot;
    /// changed → re-save (handles rotation even though live tokens proved stable —
    /// reconfirmed 2026-10-09). The engine/CLI calls this after batch operations.
    ///
    /// Only a store that still holds this account's tokens is written
    /// ([`store::TokenStore::replace_for_user`]), so a sign-out, from this process or
    /// another, stays one, and a stale process never overwrites the tokens of an account
    /// signed in since. A session with no account of its own writes nothing. The store
    /// is read again for that, with the guard of [`store::load_guarded`]; when it can't
    /// be read nothing is written. Blocks.
    pub fn persist_if_changed(
        &self,
        store: &std::sync::Arc<dyn store::TokenStore>,
    ) -> Result<(), AuthError> {
        let blob = self.core.serialize_tokens()?;
        if self.last_persisted.lock().expect("persist lock").as_deref() == Some(blob.as_str()) {
            return Ok(());
        }
        let Some(user) = self
            .core
            .get_token_raw(gog_warp::constants::GALAXY_CLIENT_ID)
            .map(|t| t.user_id().clone())
        else {
            return Ok(());
        };
        let written = store::replace_guarded_blocking(
            std::sync::Arc::clone(store),
            blob.clone(),
            user,
            STORE_WAIT,
        )?;
        if written {
            *self.last_persisted.lock().expect("persist lock") = Some(blob);
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl TokenProvider for Session {
    fn gog_warp_core(&self) -> Option<&gog_warp::Core> {
        Some(&self.core)
    }

    async fn bearer(&self) -> Result<String, AuthError> {
        let token = self.core.obtain_galaxy_token().await?;
        Ok(token.access_token().clone())
    }

    fn user_id(&self) -> Option<u64> {
        self.core
            .get_token_raw(gog_warp::constants::GALAXY_CLIENT_ID)
            .and_then(|t| t.user_id().parse().ok())
    }
}

/// The account's user name, from GOG's user data. The rest of that answer (the
/// email among it) is dropped here. `None` for a provider with no live session.
pub async fn username(session: &dyn TokenProvider) -> Result<Option<String>, AuthError> {
    let Some(core) = session.gog_warp_core() else {
        return Ok(None);
    };
    let data = core
        .get_user_data()
        .await
        .map_err(|e| AuthError::Upstream(crate::redact::describe_error(&e)))?;
    Ok(Some(data.username().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingStore {
        saves: AtomicUsize,
        blob: std::sync::Mutex<Option<String>>,
    }

    impl store::TokenStore for CountingStore {
        fn load(&self) -> Result<Option<String>, AuthError> {
            Ok(self.blob.lock().unwrap().clone())
        }
        fn save(&self, blob: &str) -> Result<(), AuthError> {
            self.saves.fetch_add(1, Ordering::SeqCst);
            *self.blob.lock().unwrap() = Some(blob.to_owned());
            Ok(())
        }
        fn clear(&self) -> Result<(), AuthError> {
            *self.blob.lock().unwrap() = None;
            Ok(())
        }
    }

    /// B2 seam check: a static-token provider satisfies the trait without gog-warp.
    struct StaticToken;

    #[async_trait::async_trait]
    impl TokenProvider for StaticToken {
        async fn bearer(&self) -> Result<String, AuthError> {
            Ok("static".into())
        }
        fn user_id(&self) -> Option<u64> {
            Some(42)
        }
    }

    #[tokio::test]
    async fn static_provider_is_the_test_seam() {
        let p = StaticToken;
        assert_eq!(p.bearer().await.unwrap(), "static");
        assert_eq!(p.user_id(), Some(42));
    }

    /// The tokens of the account `user`, as gog-warp writes them.
    fn blob(user: &str) -> String {
        format!(
            r#"{{"{}":{{"access_token":"made-up","refresh_token":"made-up","user_id":"{user}","expires_in":3600,"token_type":"bearer","session_id":"made-up","login_time":0}}}}"#,
            gog_warp::constants::GALAXY_CLIENT_ID
        )
    }

    fn counting(held: Option<String>) -> std::sync::Arc<CountingStore> {
        std::sync::Arc::new(CountingStore {
            saves: AtomicUsize::new(0),
            blob: std::sync::Mutex::new(held),
        })
    }

    /// A restored session whose tokens differ from what it last kept.
    async fn refreshed(store: &std::sync::Arc<CountingStore>) -> Session {
        let session = Session::restore(store.clone()).await.unwrap();
        *session.last_persisted.lock().unwrap() = Some("before the refresh".into());
        session
    }

    #[tokio::test]
    async fn a_refresh_is_written_only_while_the_store_holds_a_token() {
        let counting = counting(Some(blob("7")));
        let store: std::sync::Arc<dyn store::TokenStore> = counting.clone();
        let session = refreshed(&counting).await;
        session.persist_if_changed(&store).unwrap();
        assert_eq!(counting.saves.load(Ordering::SeqCst), 1);

        // Signed out meanwhile: it stays so, however often it is asked.
        let session = refreshed(&counting).await;
        store.clear().unwrap();
        session.persist_if_changed(&store).unwrap();
        session.persist_if_changed(&store).unwrap();
        assert_eq!(counting.saves.load(Ordering::SeqCst), 1);
        assert_eq!(*counting.blob.lock().unwrap(), None);
    }

    /// A stale process, signed in as account 7, must not put its tokens over those of
    /// another account, nor over a blob it can't tell the account of.
    #[tokio::test]
    async fn another_accounts_tokens_are_never_overwritten() {
        for held in [
            blob("8"),
            "{}".to_owned(),
            "not json".to_owned(),
            String::new(),
        ] {
            let counting = counting(Some(blob("7")));
            let store: std::sync::Arc<dyn store::TokenStore> = counting.clone();
            let session = refreshed(&counting).await;
            *counting.blob.lock().unwrap() = Some(held.clone());
            session.persist_if_changed(&store).unwrap();
            assert_eq!(counting.saves.load(Ordering::SeqCst), 0);
            assert_eq!(*counting.blob.lock().unwrap(), Some(held));
        }
        // The same account's tokens are replaced, and the session remembers it.
        let counting = counting(Some(blob("7")));
        let store: std::sync::Arc<dyn store::TokenStore> = counting.clone();
        let session = refreshed(&counting).await;
        session.persist_if_changed(&store).unwrap();
        session.persist_if_changed(&store).unwrap();
        assert_eq!(counting.saves.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_session_without_an_account_writes_nothing() {
        let counting = counting(Some("{}".into()));
        let store: std::sync::Arc<dyn store::TokenStore> = counting.clone();
        let session = refreshed(&counting).await;
        *counting.blob.lock().unwrap() = Some(blob("7"));
        session.persist_if_changed(&store).unwrap();
        assert_eq!(counting.saves.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_store_that_cannot_be_read_is_not_written() {
        struct Locked(std::sync::Arc<CountingStore>);
        impl store::TokenStore for Locked {
            fn load(&self) -> Result<Option<String>, AuthError> {
                Err(AuthError::Store("made-up".into()))
            }
            fn save(&self, blob: &str) -> Result<(), AuthError> {
                self.0.save(blob)
            }
            fn clear(&self) -> Result<(), AuthError> {
                Ok(())
            }
        }
        let counting = counting(Some(blob("7")));
        let session = refreshed(&counting).await;
        let locked: std::sync::Arc<dyn store::TokenStore> =
            std::sync::Arc::new(Locked(counting.clone()));
        assert!(matches!(
            session.persist_if_changed(&locked),
            Err(AuthError::Store(_))
        ));
        assert_eq!(counting.saves.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn restore_without_session_is_unauthorized() {
        let store = CountingStore {
            saves: AtomicUsize::new(0),
            blob: std::sync::Mutex::new(None),
        };
        assert!(matches!(
            Session::restore(std::sync::Arc::new(store)).await,
            Err(AuthError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn restore_with_garbage_blob_is_deserialize_error() {
        let store = CountingStore {
            saves: AtomicUsize::new(0),
            blob: std::sync::Mutex::new(Some("not json at all".into())),
        };
        // gog-warp tolerates arbitrary strings into its map, so this documents the
        // boundary: a syntactically-loadable-but-bogus blob surfaces later as
        // Unauthorized/Upstream on first use, not as a crash here.
        let result = Session::restore(std::sync::Arc::new(store)).await;
        assert!(result.is_ok() || matches!(result, Err(AuthError::Deserialize(_))));
    }
}

#[cfg(test)]
mod one_refresh_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Fails(bool);

    #[async_trait::async_trait]
    impl TokenProvider for Fails {
        async fn bearer(&self) -> Result<String, AuthError> {
            if self.0 {
                Err(AuthError::InvalidSession)
            } else {
                Ok("made-up".into())
            }
        }
        fn user_id(&self) -> Option<u64> {
            None
        }
    }

    #[derive(Default)]
    struct Count(AtomicUsize);

    #[async_trait::async_trait]
    impl Keep for Count {
        async fn keep(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn every_refresh_is_kept_a_failed_one_too() {
        let (lock, keeper) = (tokio::sync::Mutex::new(()), Count::default());
        for (n, fails) in [(1, false), (2, true)] {
            let inner = Fails(fails);
            let one = OneRefresh {
                inner: &inner,
                lock: &lock,
                keeper: &keeper,
            };
            assert_eq!(one.bearer().await.is_err(), fails);
            assert_eq!(keeper.0.load(Ordering::SeqCst), n);
        }
    }
}
