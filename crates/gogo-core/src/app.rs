//! `AppContext` — one per command, shared via `Arc` (`docs/design/01` §3).

use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::config::Config;
use crate::engine::FreeSpace;
use crate::engine::events::ProgressEvent;
use crate::engine::limiter::GlobalLimiter;

/// Everything a command needs: config, HTTP client, session, state, rate limiter,
/// event channel, cancellation (docs/design/01` §1/§3).
pub struct AppContext {
    pub cfg: Config,
    pub http: reqwest::Client,
    /// `None` for commands that work without a session (--help, config path, ...).
    pub session: Option<Arc<dyn crate::auth::TokenProvider>>,
    /// Shared across parallel file tasks; the state file's own advisory lock (B5)
    /// serializes the on-disk read-modify-write.
    pub state: Mutex<crate::state::State>,
    pub limiter: Arc<GlobalLimiter>,
    pub events: broadcast::Sender<ProgressEvent>,
    /// Fed by tokio::signal::ctrl_c(); workers stop at chunk boundaries (exit 130).
    pub cancel: CancellationToken,
    /// `--no-disk-check` disables the preflight (03 §3).
    pub disk_check: bool,
    /// D4: free-space probe behind a trait (mockable in tests).
    pub free_space: Arc<dyn FreeSpace>,
}

impl AppContext {
    /// Build once per command (docs/design/01` §3); construction order matters:
    /// config → http → session (restore) → state (load) → limiter → events → cancel.
    ///
    /// A6: `with_session` restores tokens from the **configured** backend — no
    /// fallback. Keyring configured but unavailable fails loudly here.
    pub async fn build(cfg: Config, with_session: bool) -> anyhow::Result<Self> {
        let http = crate::gog::http()?;
        // The records first: ones that can't be read are the error, whether or not a
        // session is there (design 06 §2a).
        let state = crate::state::State::load()?;
        let session: Option<Arc<dyn crate::auth::TokenProvider>> = if with_session {
            let store = crate::auth::store::open(cfg.auth.token_store);
            let session = crate::auth::Session::restore(store).await?;
            // For the game launchers' session records (design 06 §3, `account-id`).
            if let Some(id) = crate::auth::TokenProvider::user_id(&session)
                && let Err(e) = crate::state::sessions::note_account(id)
            {
                tracing::warn!("the account note could not be written: {e:#}");
            }
            Some(Arc::new(session))
        } else {
            None
        };
        Self::with_state(cfg, http, session, state)
    }

    /// Assemble from parts (frontends that restore the session themselves keep typed
    /// auth errors instead of an `anyhow` wash).
    pub fn assemble(
        cfg: Config,
        http: reqwest::Client,
        session: Option<Arc<dyn crate::auth::TokenProvider>>,
    ) -> anyhow::Result<Self> {
        let state = crate::state::State::load()?;
        Self::with_state(cfg, http, session, state)
    }

    fn with_state(
        cfg: Config,
        http: reqwest::Client,
        session: Option<Arc<dyn crate::auth::TokenProvider>>,
        state: crate::state::State,
    ) -> anyhow::Result<Self> {
        let limiter = Arc::new(GlobalLimiter::new(cfg.download.limit));
        let (events, _rx) = crate::engine::events::channel();
        Ok(Self {
            cfg,
            http,
            session,
            state: Mutex::new(state),
            limiter,
            events,
            cancel: CancellationToken::new(),
            disk_check: true,
            free_space: Arc::new(crate::engine::Fs4FreeSpace),
        })
    }
}
