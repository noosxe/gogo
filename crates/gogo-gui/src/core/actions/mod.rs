//! The actions that change one game's setup: gogo-core's own calls, as the CLI makes
//! them (design 26 §4.5).
//!
//! The setters take no lock in core, so every write goes through one queue, in the
//! order it was asked, and none runs while the game's set-up or build is in the
//! queue. A write lands in the game's override file; the next launch applies it.

mod runner;
#[cfg(all(test, target_os = "linux"))]
mod tests;

use std::sync::{Arc, Mutex};

use gogo_contract::PlanFacts;
use gogo_gui_model::{Call, ErrorView, Jobs, Plan, PlanHandle, PlanReply, Planned, Run};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};

use self::runner::{Computed, Edit};
use super::engine::Engine;
use super::install::{self, Installs};
use super::{errors, lock};

/// What a planned action runs.
enum Agreed {
    Write(Edit),
    Download(Box<install::Computed>),
}

/// One write, waiting its turn.
struct Write {
    id: u64,
    edit: Edit,
}

/// Hears of what a write changed, and of what failed.
struct Hears {
    changed: Box<dyn Fn(u64) + Send + Sync>,
    failed: Box<dyn Fn(ErrorView) + Send + Sync>,
}

pub(crate) struct Actions {
    engine: Arc<Engine>,
    installs: Arc<Installs>,
    runtime: Handle,
    /// Gone once the app is closing.
    queue: Mutex<Option<mpsc::UnboundedSender<Write>>>,
    /// Writes asked and not yet done.
    going: watch::Sender<usize>,
}

impl Actions {
    pub(super) fn new(
        engine: Arc<Engine>,
        installs: Arc<Installs>,
        runtime: Handle,
        going: watch::Sender<usize>,
        changed: impl Fn(u64) + Send + Sync + 'static,
        failed: impl Fn(ErrorView) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let (queue, mut writes) = mpsc::unbounded_channel::<Write>();
        let hears = Hears {
            changed: Box::new(changed),
            failed: Box::new(failed),
        };
        let (worker, done) = (Arc::clone(&engine), going.clone());
        runtime.spawn(async move {
            while let Some(write) = writes.recv().await {
                make(&worker, &hears, write).await;
                done.send_modify(|n| *n -= 1);
            }
        });
        Arc::new(Actions {
            engine,
            installs,
            runtime,
            queue: Mutex::new(Some(queue)),
            going,
        })
    }

    /// Whether `action` is one of these.
    pub(super) fn handles(action: &str) -> bool {
        runner::ACTIONS.contains(&action)
    }

    /// `Backend::plan`: returns at once.
    pub(super) fn plan(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        let (id, edit) = match self.asked(call) {
            Ok(asked) => asked,
            Err(e) => return reply.send(Err(e)),
        };
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        let given = reply.answers().to_vec();
        self.runtime.spawn(async move {
            let planned = runner::plan(&engine, &installs, id, edit, given).await;
            engine.persist().await;
            if reply.is_abandoned() {
                return;
            }
            let computed = match planned {
                Ok(Computed::Ask(question)) => return reply.ask(question),
                Ok(computed) => computed,
                Err(e) => return reply.send(Err(e)),
            };
            reply.send(Ok(match computed {
                Computed::Download(computed) => Planned {
                    plan: computed.plan.clone(),
                    facts: computed.facts(),
                    inputs: computed.inputs,
                    handle: PlanHandle::new(Agreed::Download(computed)),
                },
                Computed::Write(edit) => Planned {
                    plan: Plan::default(),
                    facts: PlanFacts::nothing_to_do(),
                    inputs: 0,
                    handle: PlanHandle::new(Agreed::Write(edit)),
                },
                Computed::Ask(_) => unreachable!("asked above"),
            }));
        });
    }

    /// `Backend::run`: queue the write.
    pub(super) fn run(&self, run: Run, jobs: &mut Jobs<'_>) -> Result<(), ErrorView> {
        let (id, edit) = self.asked(run.call())?;
        // A planned action runs what was planned.
        let edit = match run.into_plan() {
            Some(handle) => match handle.take::<Agreed>() {
                Some(Agreed::Write(edit)) => edit,
                Some(Agreed::Download(computed)) => {
                    return self.installs.queue(id, *computed, jobs);
                }
                None => {
                    return Err(ErrorView::failed("This action can't run", "it has no plan"));
                }
            },
            None => edit,
        };
        let queue = lock(&self.queue);
        let Some(queue) = queue.as_ref() else {
            return Ok(());
        };
        self.going.send_modify(|n| *n += 1);
        if queue.send(Write { id, edit }).is_err() {
            self.going.send_modify(|n| *n -= 1);
        }
        Ok(())
    }

    /// The game and the edit `call` asks for, checked as far as the arguments go.
    fn asked(&self, call: &Call) -> Result<(u64, Edit), ErrorView> {
        if !cfg!(target_os = "linux") {
            return Err(errors::unavailable());
        }
        let id = call
            .text("id")
            .and_then(|id| id.parse::<u64>().ok())
            .ok_or_else(|| refused("the game is unknown"))?;
        if self.installs.live(id) {
            return Err(ErrorView::usage(
                "The game is being set up",
                "Change its settings once the queue has finished with it.",
            ));
        }
        Ok((id, runner::edit(call)?))
    }

    /// Whether a write is asked and not yet done.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn busy(&self) -> bool {
        *self.going.borrow() > 0
    }

    /// The count of writes asked and not yet done.
    #[cfg(test)]
    pub(crate) fn writes(&self) -> &watch::Sender<usize> {
        &self.going
    }

    /// Take nothing more, and wait for what was asked to be written.
    pub(crate) async fn shutdown(&self) {
        lock(&self.queue).take();
        let mut going = self.going.subscribe();
        // The sender lives as long as `self`, so this only ends at zero.
        let _ = going.wait_for(|&n| n == 0).await;
    }
}

/// An argument the app can't take. The message never quotes it.
fn refused(why: &str) -> ErrorView {
    ErrorView::usage("This action can't run", why)
}

/// Only a game set up for Linux here has these settings.
async fn built(engine: &Engine, id: u64) -> Result<(), ErrorView> {
    let installed = engine.installed().await.map_err(|e| {
        ErrorView::failed("The game could not be read", errors::clean(&e.to_string()))
    })?;
    if installed.get(&id).is_some_and(|game| game.linux) {
        Ok(())
    } else {
        Err(ErrorView::usage(
            "Not set up on this machine",
            "Set the game up first.",
        ))
    }
}

async fn make(engine: &Engine, hears: &Hears, write: Write) {
    let Write { id, edit } = write;
    if let Err(e) = built(engine, id).await {
        return (hears.failed)(e);
    }
    let done = tokio::task::spawn_blocking(move || edit.apply(&id.to_string()))
        .await
        .unwrap_or_else(|_| Err(ErrorView::failed("Not changed", "it stopped")));
    match done {
        // Nothing shows them yet (#817).
        Ok(warnings) => {
            for warning in warnings {
                tracing::warn!("{}", errors::clean(&warning));
            }
        }
        Err(e) => (hears.failed)(e),
    }
    // Also after a failure: part of it may be written.
    (hears.changed)(id);
}
