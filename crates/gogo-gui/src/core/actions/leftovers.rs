//! `doctor.stop_leftovers` (design 26 §4.9): end the processes a game left in its
//! prefix. The card names each; only those are signalled.

use crate::core::SendChecked;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gogo::linuxapp::leftovers::{self, Leftover};
use gogo::macapp::MacAppError;
use gogo_contract::PlanFacts;
use gogo_gui_model::{Call, ErrorView, Plan, PlanHandle, PlanReply, PlanStep, Planned, StepKind};

use super::super::errors;
use super::super::install::digest;
use super::{Actions, built};

pub(super) const ACTIONS: &[&str] = &["doctor.stop_leftovers"];

const CANT: &str = "Processes can't be stopped";

fn failed(error: &MacAppError) -> ErrorView {
    tracing::warn!("{CANT}: {}", errors::logged(error));
    let message = match error {
        MacAppError::Apps(_) => "The game is running. Quit it, then try again.",
        _ => "The game's folders could not be read.",
    };
    ErrorView::failed(CANT, message)
}

fn card(title: &str, left: &[Leftover]) -> Plan {
    Plan {
        verb: "Stop".to_string(),
        title: format!("Stop leftover processes of {title}?"),
        subject: title.to_string(),
        steps: left
            .iter()
            .map(|p| PlanStep {
                kind: StepKind::Delete,
                text: format!("Stop {} (pid {})", errors::clean(&p.name), p.pid),
                bytes: None,
            })
            .collect(),
        download: None,
        disk_delta: None,
        free: None,
        warnings: vec![
            "They are asked to end, and killed if they don't. Unsaved progress is lost."
                .to_string(),
        ],
        reversible: false,
    }
}

impl Actions {
    pub(super) fn plan_stop(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        // Linux only: elsewhere there are no pipelines to ask.
        if !self.engine.pipelines().supported() {
            return reply.send_checked(Err(errors::unavailable()));
        }
        let id = match self.game(call).and_then(|id| {
            self.refuse_busy(id)?;
            Ok(id)
        }) {
            Ok(id) => id,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        self.runtime.spawn(async move {
            let planned = async {
                built(&engine, id).await?;
                let title = installs.title(id).await;
                let pipelines = engine.pipelines();
                let left = tokio::task::spawn_blocking(move || {
                    leftovers::leftovers(&id.to_string(), pipelines.processes().as_ref())
                })
                .await
                .map_err(|_| ErrorView::failed(CANT, "it stopped"))?
                .map_err(|e| failed(&e))?;
                if left.is_empty() {
                    return Err(ErrorView::usage(
                        "Nothing to stop",
                        "No process is left from this game.",
                    ));
                }
                Ok((title, left))
            }
            .await;
            if reply.is_abandoned() {
                return;
            }
            reply.send_checked(planned.map(|(title, left)| {
                let seen: Vec<_> = left.iter().map(|p| (p.pid, &p.started, &p.name)).collect();
                Planned {
                    plan: card(&title, &left),
                    facts: PlanFacts::changes(),
                    inputs: digest(&seen),
                    handle: PlanHandle::new(super::Agreed::Stop(left)),
                }
            }));
        });
    }

    /// Stop them. Until it is done the game counts as starting, so that nothing
    /// launches it or changes it meanwhile.
    pub(super) fn stop_leftovers(
        self: &Arc<Self>,
        id: u64,
        agreed: Vec<Leftover>,
    ) -> Result<(), ErrorView> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        self.refuse_busy(id)?;
        if !self.engine.begin_start(id) {
            return Err(ErrorView::usage("The game is busy", "Try again shortly."));
        }
        self.going.send_modify(|n| *n += 1);
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let pipelines = this.engine.pipelines();
            let done = tokio::task::spawn_blocking(move || {
                let procs = pipelines.processes();
                let grace = pipelines.stop_grace();
                leftovers::stop(&id.to_string(), &agreed, procs.as_ref(), grace)
            })
            .await;
            this.engine.end_start(id);
            match done {
                Ok(Ok(left)) if left.is_empty() => {}
                Ok(Ok(left)) => {
                    let pids: Vec<String> = left.iter().map(|p| p.pid.to_string()).collect();
                    (this.failed)(ErrorView::failed(
                        "Some processes are still running",
                        format!("Not stopped: pid {}.", pids.join(", ")),
                    ));
                }
                Ok(Err(e)) => (this.failed)(failed(&e)),
                Err(_) => (this.failed)(ErrorView::failed(CANT, "it stopped")),
            }
            (this.stopped)(id);
            this.going.send_modify(|n| *n -= 1);
        });
        Ok(())
    }
}
