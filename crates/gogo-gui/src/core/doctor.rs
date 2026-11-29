//! The `doctor.all` source and the `doctor.run` action. Reading the source runs
//! nothing: every skin's shell reads it, and a check starts processes and walks the
//! game's folders. It holds what the runs the user asked for found.

use std::sync::atomic::Ordering;

use gogo_contract::Value;
use gogo_gui_model::ErrorView;

use super::engine::{Engine, lock, record, summary};
use super::errors;
use super::values::{list, map, num};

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

    /// Claim the one doctor run there may be. `false` when one is going.
    pub(super) fn start_checking(&self) -> bool {
        !self.checking.swap(true, Ordering::AcqRel)
    }

    /// What was found about `id` no longer holds.
    pub(super) fn forget_checks(&self, id: u64) {
        lock(&self.checks).remove(&id);
    }

    /// The run [`start_checking`](Self::start_checking) claimed: the built Linux
    /// games, or `only`, one at a time. `checked` is called after each.
    pub(super) async fn run_doctor(
        &self,
        only: Option<u64>,
        checked: impl Fn(),
    ) -> Result<(), ErrorView> {
        let _running = Running(self);
        let (installed, _) = self.here().await?;
        let signed_in = self.session().await.ok().flatten().is_some();
        let mut ids: Vec<u64> = installed
            .iter()
            .filter(|(id, built)| built.linux && only.is_none_or(|o| o == **id))
            .map(|(&id, _)| id)
            .collect();
        ids.sort_unstable();
        let mut missed = 0;
        for id in ids {
            match self.check(id, signed_in).await {
                Some(found) => {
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
