//! `updates.check`: ask GOG about every game set up here, as `gogo builds --installed`
//! does, and keep what an update would download and remove. The builds lists land in
//! core's cache; the sizes are this session's.

use std::sync::atomic::Ordering;

use gogo::gog::content::Lane;
use gogo::gog::depot;
use gogo::linuxapp::dlc;
use gogo::linuxapp::update_fetch::Newer;
use gogo_gui_model::ErrorView;

use super::engine::Engine;
use super::local::{Found, Installed};
use super::{errors, lock};

/// A check is going: dropped, it is over.
struct Running<'a>(&'a Engine);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.updating.store(false, Ordering::Release);
    }
}

fn signed_out() -> ErrorView {
    ErrorView::usage(
        "Sign in to check for updates",
        "The check reads each game's builds from GOG.",
    )
}

fn missed(count: usize) -> ErrorView {
    let games = if count == 1 { "game" } else { "games" };
    ErrorView::new(
        "Network",
        "Updates were not all checked",
        format!("{count} {games} could not be checked. Try again; gogo's log says why."),
        "",
        "5",
    )
}

impl Engine {
    /// Claim the one check; `false` while one is going.
    pub(super) fn start_update_check(&self) -> bool {
        !self.updating.swap(true, Ordering::AcqRel)
    }

    /// The run [`start_update_check`](Self::start_update_check) claimed, one game at
    /// a time. `checked` is called after each.
    pub(super) async fn check_updates(&self, checked: impl Fn()) -> Result<(), ErrorView> {
        let _running = Running(self);
        self.access_token().await.map_err(|_| signed_out())?;
        let Ok(Some(session)) = self.session().await else {
            return Err(signed_out());
        };
        self.forget_installed();
        let (installed, _) = self.here().await?;
        let mut ids: Vec<u64> = installed
            .iter()
            .filter(|(_, built)| built.linux)
            .map(|(&id, _)| id)
            .collect();
        ids.sort_unstable();
        let mut failed = 0;
        for id in ids {
            let pipelines = self.pipelines();
            let session = std::sync::Arc::clone(&session);
            let read = tokio::task::spawn_blocking(move || {
                let cache = depot::default_cache_dir();
                let game = dlc::load_game(&id.to_string(), cache.as_deref()).map_err(|e| {
                    tracing::warn!("update check: {}", errors::logged(&e));
                })?;
                if game.content.lane == Lane::Installer {
                    return Ok::<_, ()>(None);
                }
                let newer = pipelines.update_check(session, &game).map_err(|e| {
                    tracing::warn!("update check: {}", errors::clean(&e.to_string()));
                })?;
                Ok(Some(newer))
            })
            .await
            .unwrap_or(Err(()));
            match read {
                Ok(Some(newer)) => self.keep_found(id, newer),
                // The offline installer comes in one version, the catalog's.
                Ok(None) => match self.detail(id).await {
                    Ok(Some(product)) => {
                        if let Err(e) = gogo::state::cache::save_product(&product) {
                            tracing::warn!("update check: {}", errors::clean(&e.to_string()));
                            failed += 1;
                        }
                    }
                    other => {
                        if let Err(e) = other {
                            tracing::warn!("update check: {}", errors::clean(&e.to_string()));
                        }
                        failed += 1;
                    }
                },
                Err(()) => failed += 1,
            }
            self.forget_installed();
            checked();
        }
        self.persist().await;
        if failed == 0 {
            Ok(())
        } else {
            Err(missed(failed))
        }
    }

    fn keep_found(&self, id: u64, newer: Option<Newer>) {
        let mut found = lock(&self.found);
        match newer {
            Some(n) => found.insert(
                id,
                Found {
                    from: n.from_id,
                    to: n.to.build_id,
                    size: n.download_size,
                    removes_dlc: n.removes_dlc,
                },
            ),
            None => found.remove(&id),
        };
    }

    /// Give each update the size and DLC a check of this session found for it.
    pub(super) fn with_found(&self, installed: &mut Installed) {
        let found = lock(&self.found);
        for (id, built) in installed {
            let ids = built.update_ids.as_ref();
            built.found = found
                .get(id)
                .filter(|f| ids.is_some_and(|(from, to)| *from == f.from && *to == f.to))
                .cloned();
        }
    }
}
