//! The `doctor.all` and `game.doctor` sources and the `doctor.run` action. Reading a
//! source runs nothing: every skin's shell reads it, and a check starts processes and walks the
//! game's folders. It holds what the runs the user asked for found.

use std::sync::atomic::Ordering;

use gogo_contract::Value;
use gogo_gui_model::ErrorView;

use super::engine::{Engine, lock, record, summary};
use super::errors;
use super::local::Built;
use super::values::{self, list, map, num, str};

/// Clears [`Engine::checking`] however the run ends.
struct Running<'a>(&'a Engine);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.checking.store(false, Ordering::Release);
    }
}

impl Engine {
    /// The checked games that are still installed, by title.
    pub(super) async fn doctor_all(&self) -> Result<Value, ErrorView> {
        if lock(&self.checks).is_empty() {
            return Ok(Value::List(Vec::new()));
        }
        let (installed, machine) = self.here().await?;
        let checks = lock(&self.checks).clone();
        Ok(list(self.by_title(&installed).into_iter().filter_map(
            |g| {
                let found = checks.get(&g.id)?;
                let counts = map([
                    ("ok", num(found.ok)),
                    ("warn", num(found.warn)),
                    ("fail", num(found.fail)),
                ]);
                Some(map([
                    ("game", record(summary(g.id, &g.title, &machine))),
                    ("summary", counts),
                ]))
            },
        )))
    }

    /// What the last run found about `id`; neutral if there was none, or the game is no
    /// longer built here.
    pub(super) async fn game_doctor(&self, id: u64) -> Value {
        let built = self
            .installed()
            .await
            .is_ok_and(|games| games.get(&id).is_some_and(Built::checkable));
        if !built {
            return values::nothing("game.doctor");
        }
        let checks = lock(&self.checks);
        let Some(found) = checks.get(&id) else {
            return values::nothing("game.doctor");
        };
        let rows = found.rows.iter().map(|c| {
            map([
                ("name", str(c.name)),
                ("result", str(c.result)),
                ("message", str(c.message.clone())),
                ("hint", str(c.hint.clone())),
                // Nothing maps a finding to an action yet.
                ("fix", Value::Null),
            ])
        });
        map([
            ("checked_at", Value::Num(found.checked_at)),
            (
                "summary",
                map([
                    ("ok", num(found.ok)),
                    ("warn", num(found.warn)),
                    ("fail", num(found.fail)),
                ]),
            ),
            ("checks", list(rows)),
        ])
    }

    /// Claim the one doctor run there may be. `false` when one is going.
    pub(super) fn start_checking(&self) -> bool {
        !self.checking.swap(true, Ordering::AcqRel)
    }

    /// What was found about `id` no longer holds.
    pub(super) fn forget_checks(&self, id: u64) {
        lock(&self.checks).remove(&id);
    }

    /// The run [`start_checking`](Self::start_checking) claimed: the built games
    /// ([`Built::checkable`]), or `only`, one at a time. `checked` is called after each.
    pub(super) async fn run_doctor(
        &self,
        only: Option<u64>,
        checked: impl Fn(),
    ) -> Result<(), ErrorView> {
        let _running = Running(self);
        let installed = self.here_installed().await?;
        let mut games: Vec<(u64, bool)> = installed
            .iter()
            .filter(|(id, built)| built.checkable() && only.is_none_or(|o| o == **id))
            .map(|(&id, built)| (id, built.linux))
            .collect();
        games.sort_unstable();
        // Only a Linux game's Galaxy check asks, and the keyring may prompt.
        let signed_in =
            games.iter().any(|&(_, linux)| linux) && self.session().await.ok().flatten().is_some();
        let (mut missed, epoch) = (0, self.account_epoch());
        for (id, linux) in games {
            let found = self.check(id, linux, signed_in).await;
            // Signed out meanwhile: what was found is of before.
            if self.account_epoch() != epoch {
                return Ok(());
            }
            match found {
                Some(mut found) => {
                    found.checked_at = super::pages::now();
                    lock(&self.checks).insert(id, found);
                }
                None => {
                    self.forget_checks(id);
                    missed += 1;
                }
            }
            checked();
        }
        if missed == 0 {
            Ok(())
        } else {
            Err(errors::unchecked(missed))
        }
    }
}
