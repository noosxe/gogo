//! The runtime and renderer actions (design 26 §4.9): what `gogo runtimes` and
//! `gogo renderers` `install` and `prune` do, planned first, then run as a job.
//!
//! The runtime store takes no lock of its own (#653), so the app has one: an install
//! or a prune holds it alone, and the jobs that may provision a runtime share it.

use crate::core::SendChecked;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use gogo::engine::events::ProgressEvent;
use gogo::linuxapp::preview::{Answers, EntryPreview};
use gogo::linuxapp::proton::{ProtonRef, default_ref};
use gogo::macapp::MacAppError;
use gogo::macapp::store::{self, PrunePlan, Reference, Shelf};
use gogo_contract::PlanFacts;
use gogo_gui_model::{
    Call, ErrorView, JobControl, JobKind, JobSink, JobState, JobStatus, Jobs, Plan, PlanHandle,
    PlanReply, PlanStep, Planned, PromptAnswer, Step, StepKind, StepState,
};
use tokio::sync::OwnedRwLockWriteGuard;
use tokio_util::sync::CancellationToken;

use super::super::engine::Engine;
use super::super::install::{answered, digest, saved};
use super::super::meter::{self, Meter};
use super::super::{errors, lock};
use super::Actions;

pub(super) const ACTIONS: &[&str] = &[
    "runtimes.install",
    "renderers.install",
    "runtimes.prune",
    "renderers.prune",
];

/// Progress is reported at most this often (design 25 §3).
const PACE: Duration = Duration::from_millis(100);

const CANT_PLAN: &str = "Install can't be planned";
const FAILED: &str = "Install failed";
const CANT_PRUNE: &str = "Prune can't be planned";
const PRUNE_FAILED: &str = "Prune failed";

/// Whether the catalogue still has `id` for the app to install.
fn installable(id: &str) -> bool {
    use gogo::macapp::catalog::{self, Status};
    catalog::find(id).is_some_and(|e| matches!(e.status, Status::Available | Status::Tool))
}

/// An install the user agreed to.
#[derive(Debug, Clone)]
pub(super) struct Install {
    preview: EntryPreview,
    answers: Answers,
}

struct State {
    sink: Option<JobSink>,
    status: JobStatus,
    cancel: CancellationToken,
}

impl State {
    fn report(&self) {
        if let Some(sink) = &self.sink {
            sink.report(self.status.clone());
        }
    }
}

pub(super) struct Job {
    agreed: Install,
    state: Mutex<State>,
}

pub(super) type Held = Weak<Job>;

impl Job {
    fn update(&self, change: impl FnOnce(&mut JobStatus)) {
        let mut state = lock(&self.state);
        change(&mut state.status);
        state.report();
    }

    fn stop(&self) {
        let mut state = lock(&self.state);
        if !state.status.stoppable || state.status.state.is_terminal() {
            return;
        }
        state.cancel.cancel();
        if state.status.state == JobState::Running {
            // The run says itself whether it stopped.
            state.status.stoppable = false;
        } else {
            state.status.state = JobState::Cancelled;
        }
        state.report();
    }

    fn live(&self) -> bool {
        !lock(&self.state).status.state.is_terminal()
    }
}

/// What a planning run found.
enum Computed {
    Ask(gogo_gui_model::PromptSpec),
    Card {
        agreed: Box<Install>,
        plan: Box<Plan>,
        facts: PlanFacts,
        inputs: u64,
    },
}

impl Actions {
    pub(super) fn plan_install(
        self: &Arc<Self>,
        call: &Call,
        answer: Option<&PromptAnswer>,
        reply: PlanReply,
    ) {
        if !cfg!(target_os = "linux") {
            return reply.send_checked(Err(errors::unavailable()));
        }
        let renderer = call.name() == "renderers.install";
        let Some(id) = call.text("id").map(str::to_string) else {
            return reply.send_checked(Err(super::refused("nothing was named")));
        };
        if self.installing(&id) {
            return reply.send_checked(Err(ErrorView::usage(
                "Already in the queue",
                "It is being installed; see the queue.",
            )));
        }
        let version = call.text("version").map(str::to_string);
        let answers: Vec<PromptAnswer> = answer
            .cloned()
            .into_iter()
            .chain(reply.answers().to_vec())
            .collect();
        let engine = Arc::clone(&self.engine);
        self.runtime.spawn(async move {
            // Only what the matching list shows.
            let listed = engine.shelf(renderer).await.iter().any(|e| e.id == id);
            let planned = if listed && !installable(&id) {
                Err(ErrorView::usage(
                    CANT_PLAN,
                    "It can no longer be installed.",
                ))
            } else if listed {
                let engine = Arc::clone(&engine);
                tokio::task::spawn_blocking(move || {
                    plan(&engine, renderer, &id, version.as_deref(), &answers)
                })
                .await
                .unwrap_or_else(|_| Err(ErrorView::failed(CANT_PLAN, "it stopped")))
            } else {
                Err(ErrorView::usage(
                    CANT_PLAN,
                    "It is not in the list of what can be installed here.",
                ))
            };
            if reply.is_abandoned() {
                return;
            }
            match planned {
                Ok(Computed::Ask(question)) => reply.ask(question),
                Ok(Computed::Card {
                    agreed,
                    plan,
                    facts,
                    inputs,
                }) => reply.send_checked(Ok(Planned {
                    plan: *plan,
                    facts,
                    inputs,
                    handle: PlanHandle::new(super::Agreed::Install(agreed)),
                })),
                Err(e) => reply.send_checked(Err(e)),
            }
        });
    }

    /// Whether an install of `id` is queued or running.
    fn installing(&self, id: &str) -> bool {
        self.shelf_jobs()
            .iter()
            .any(|j| j.agreed.preview.id == id && j.live())
    }

    /// Whether any runtime or renderer install is queued or running.
    pub(super) fn installing_any(&self) -> bool {
        self.shelf_jobs().iter().any(|j| j.live())
    }

    fn shelf_jobs(&self) -> Vec<Arc<Job>> {
        let mut jobs = lock(&self.installing);
        jobs.retain(|j| j.strong_count() > 0);
        jobs.iter().filter_map(Weak::upgrade).collect()
    }

    pub(super) fn queue_install(
        self: &Arc<Self>,
        agreed: Install,
        jobs: &mut Jobs<'_>,
    ) -> Result<(), ErrorView> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.installing(agreed.preview.id) {
            return Err(ErrorView::usage(
                "Already in the queue",
                "It is being installed; see the queue.",
            ));
        }
        let mut status = JobStatus::queued(JobKind::RuntimeInstall);
        status.steps = steps(&agreed.preview, StepState::Pending, StepState::Pending);
        status.total = Some(agreed.preview.bytes);
        let cancel = CancellationToken::new();
        let job = Arc::new(Job {
            agreed,
            state: Mutex::new(State {
                sink: None,
                status: status.clone(),
                cancel: cancel.clone(),
            }),
        });
        // Listed even for a plain plan: it downloads.
        let sink = jobs.add_listed(
            status,
            Box::new(Control {
                actions: Arc::clone(self),
                job: Arc::clone(&job),
            }),
        );
        lock(&job.state).sink = Some(sink);
        lock(&self.installing).push(Arc::downgrade(&job));
        self.going.send_modify(|n| *n += 1);
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            this.run_install(&job, &cancel).await;
            this.going.send_modify(|n| *n -= 1);
        });
        Ok(())
    }

    async fn run_install(&self, job: &Arc<Job>, cancel: &CancellationToken) {
        let Some(store) = cancel.run_until_cancelled(self.engine.store.write()).await else {
            return;
        };
        {
            let mut state = lock(&job.state);
            if cancel.is_cancelled() || self.closing.load(Ordering::Acquire) {
                return;
            }
            state.status.state = JobState::Running;
            state.status.steps = steps(&job.agreed.preview, StepState::Now, StepState::Pending);
            state.report();
        }
        let (pipelines, running, stop) = (self.engine.pipelines(), Arc::clone(job), cancel.clone());
        let done = tokio::task::spawn_blocking(move || {
            let preview = &running.agreed.preview;
            let mut reported = Instant::now();
            let mut meter = Meter::default();
            let mut emit = |event: &ProgressEvent| {
                let ProgressEvent::WorkProgress {
                    bytes: Some(bytes), ..
                } = event
                else {
                    return;
                };
                if reported.elapsed() >= PACE {
                    reported = Instant::now();
                    running.update(|s| {
                        let total = s.total;
                        meter.at(s, *bytes, total);
                        s.fraction = s
                            .total
                            .filter(|&t| t > 0)
                            .map(|t| (*bytes as f64 / t as f64).min(1.0));
                    });
                }
            };
            let mut committed = || {
                // A stop takes the same lock: one that got in is honoured, and
                // none gets in after.
                let mut state = lock(&running.state);
                if stop.is_cancelled() {
                    return false;
                }
                state.status.stoppable = false;
                state.status.fraction = None;
                state.status.steps = steps(preview, StepState::Done, StepState::Now);
                state.report();
                true
            };
            pipelines.install_entry(
                preview,
                &running.agreed.answers,
                &stop,
                &mut committed,
                &mut emit,
            )
        })
        .await;
        let ended = match done {
            Ok(Ok(installed)) => Ok(installed),
            Ok(Err(e)) => Err(failure(FAILED, &e)),
            Err(_) => Err(ErrorView::failed(FAILED, "it stopped")),
        };
        job.update(|s| {
            finish(s, ended, || {
                steps(&job.agreed.preview, StepState::Done, StepState::Done)
            });
        });
        drop(store);
        (self.shelved)();
    }

    /// Stop what can be stopped of the installs; the app is closing.
    pub(super) fn close_installs(&self) {
        for job in self.shelf_jobs() {
            let state = lock(&job.state);
            if state.status.stoppable {
                state.cancel.cancel();
            } else {
                tracing::warn!("waiting for a runtime to unpack");
            }
        }
    }
}

fn steps(preview: &EntryPreview, download: StepState, unpack: StepState) -> Vec<Step> {
    let step = |name: String, state| Step {
        name,
        state,
        took: None,
    };
    vec![
        step(
            format!("Download {} {}", preview.id, preview.version),
            download,
        ),
        step("Unpack".to_string(), unpack),
    ]
}

struct Control {
    actions: Arc<Actions>,
    job: Arc<Job>,
}

impl Control {
    /// A confirmation covers one run.
    fn again(&self) {
        (self.actions.failed)(ErrorView::usage(
            "Not started again",
            "Start the install again from the Runtimes page.",
        ));
    }
}

impl JobControl for Control {
    fn cancel(&mut self) {
        self.job.stop();
    }

    /// There is nothing to pause: a partial download isn't kept. The built-in skins
    /// offer no Pause, and one asked for anyway must not cancel.
    fn pause(&mut self) {}

    fn resume(&mut self, _: JobSink) {
        self.again();
    }

    fn retry(&mut self, _: JobSink) {
        self.again();
    }
}

/// A failure in the app's own words: core's text holds paths and addresses, and goes
/// to the log only.
fn failure(title: &str, error: &MacAppError) -> ErrorView {
    tracing::warn!("{title}: {}", errors::logged(error));
    let (class, message) = match error {
        MacAppError::CatalogUnreachable { .. } | MacAppError::RuntimeDownloadFailed { .. } => (
            "Network",
            "The release could not be had from GitHub. Check the connection, then try again.",
        ),
        MacAppError::PinGone { .. } => (
            "Error",
            "The version gogo uses is no longer available upstream. A newer gogo may use \
             one that is.",
        ),
        MacAppError::RuntimeChecksumMismatch { .. } => (
            "Corrupt",
            "The download does not match its checksum and was discarded.",
        ),
        MacAppError::RuntimeInvalid { .. } => ("Error", "The download is not what was expected."),
        MacAppError::Io(_) => (
            "Error",
            "A file could not be written. Is there room on the disk?",
        ),
        _ => ("Error", "The install could not be carried out."),
    };
    ErrorView::new(class, title, message, "", "7")
}

fn free_at(engine: &Engine, dir: &Path) -> Option<u64> {
    let there = dir.ancestors().find(|p| p.exists())?;
    engine.free_space().available_bytes(there).ok()
}

/// Call it off the runtime's workers. Reads the release from GitHub; writes nothing.
fn plan(
    engine: &Engine,
    renderer: bool,
    id: &str,
    version: Option<&str>,
    given: &[PromptAnswer],
) -> Result<Computed, ErrorView> {
    let pipelines = engine.pipelines();
    let (answers, preview) = match answered(CANT_PLAN, Answers::default(), given, |answers| {
        pipelines.preview_entry(id, version, answers)
    })? {
        Ok(ready) => ready,
        Err(question) => return Ok(Computed::Ask(question)),
    };
    let into = preview.into.as_ref().map_or_else(
        || "gogo's store".to_string(),
        |p| errors::path(&p.display().to_string()),
    );
    let what = format!("{} {}", preview.id, preview.version);
    let step = |kind, text: String, bytes| PlanStep { kind, text, bytes };
    let mut steps = Vec::new();
    let facts = if preview.cached {
        steps.push(step(
            StepKind::Info,
            format!("{what} is here already"),
            None,
        ));
        PlanFacts::nothing_to_do()
    } else {
        steps.push(step(
            StepKind::Download,
            format!("{what} into {into}"),
            Some(preview.bytes),
        ));
        steps.extend(saved(&answers));
        PlanFacts::changes()
    };
    let target: PathBuf = preview
        .into
        .clone()
        .unwrap_or_else(|| pipelines.data_root());
    let plan = Plan {
        verb: "Install".to_string(),
        title: format!("Install {what}?"),
        subject: String::new(),
        steps,
        download: (!preview.cached).then_some(preview.bytes),
        disk_delta: None,
        free: free_at(engine, &target),
        warnings: Vec::new(),
        reversible: true,
    };
    let inputs = digest(&(renderer, &preview, &answers));
    Ok(Computed::Card {
        agreed: Box::new(Install { preview, answers }),
        plan: Box::new(plan),
        facts,
        inputs,
    })
}

/// A prune the user agreed to.
#[derive(Debug)]
pub(super) struct Prune {
    shelf: Shelf,
    /// `unused`, or a listed id.
    which: String,
    /// What the card showed.
    inputs: u64,
}

/// What a prune would do now, and its card. Reads only.
struct Pruning {
    plan: PrunePlan,
    card: Plan,
    inputs: u64,
}

/// A job that runs to its end: there is nothing to stop in it, and nothing to take
/// up again.
struct Unstoppable;

impl JobControl for Unstoppable {
    fn cancel(&mut self) {}
    fn pause(&mut self) {}
    fn resume(&mut self, _: JobSink) {}
    fn retry(&mut self, _: JobSink) {}
}

fn in_use() -> ErrorView {
    ErrorView::usage(
        "The runtimes are in use",
        "Try again once the queue has finished with them.",
    )
}

impl Actions {
    /// The runtime store to oneself, unless anything that may use it is queued or
    /// running, or a game is starting.
    fn sole_store(&self) -> Result<OwnedRwLockWriteGuard<()>, ErrorView> {
        if self.installs.any_live()
            || self.updating_any()
            || self.shelf_jobs().iter().any(|j| j.live())
            || self.engine.any_starting()
        {
            return Err(in_use());
        }
        Arc::clone(&self.engine.store)
            .try_write_owned()
            .map_err(|_| in_use())
    }

    pub(super) fn plan_prune(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        if !cfg!(target_os = "linux") {
            return reply.send_checked(Err(errors::unavailable()));
        }
        let shelf = if call.name() == "renderers.prune" {
            Shelf::Renderers
        } else {
            Shelf::Runtimes
        };
        let Some(which) = call.text("which").map(str::to_string) else {
            return reply.send_checked(Err(super::refused("nothing was named")));
        };
        if let Err(busy) = self.sole_store() {
            return reply.send_checked(Err(busy));
        }
        let engine = Arc::clone(&self.engine);
        self.runtime.spawn(async move {
            // Only `unused` or what the matching list shows reaches core.
            let renderers = shelf == Shelf::Renderers;
            let listed =
                which == "unused" || engine.shelf(renderers).await.iter().any(|e| e.id == which);
            let planned = if listed {
                let (engine, named) = (Arc::clone(&engine), which.clone());
                tokio::task::spawn_blocking(move || pruning(&engine, shelf, &named))
                    .await
                    .unwrap_or_else(|_| Err(ErrorView::failed(CANT_PRUNE, "it stopped")))
            } else {
                Err(ErrorView::usage(CANT_PRUNE, "It is not in the list."))
            };
            if reply.is_abandoned() {
                return;
            }
            reply.send_checked(planned.map(|p| Planned {
                plan: p.card,
                facts: PlanFacts::changes(),
                inputs: p.inputs,
                handle: PlanHandle::new(super::Agreed::Prune(Box::new(Prune {
                    shelf,
                    which,
                    inputs: p.inputs,
                }))),
            }));
        });
    }

    /// Delete what the card showed, if that is still what a prune would delete. A
    /// `remove` job that can't be stopped or run again.
    pub(super) fn queue_prune(
        self: &Arc<Self>,
        agreed: Prune,
        jobs: &mut Jobs<'_>,
    ) -> Result<(), ErrorView> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        let store = self.sole_store()?;
        let mut status = JobStatus::queued(JobKind::Remove);
        status.state = JobState::Running;
        status.stoppable = false;
        let sink = jobs.add_listed(status.clone(), Box::new(Unstoppable));
        self.going.send_modify(|n| *n += 1);
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let engine = Arc::clone(&this.engine);
            let done = tokio::task::spawn_blocking(move || prune(&engine, &agreed))
                .await
                .unwrap_or_else(|_| Err(ErrorView::failed(PRUNE_FAILED, "it stopped")));
            match done {
                Ok(removed) => {
                    status.state = JobState::Done;
                    status.fraction = Some(1.0);
                    status.steps = removed
                        .into_iter()
                        .map(|name| Step {
                            name,
                            state: StepState::Done,
                            took: None,
                        })
                        .collect();
                }
                Err(e) => {
                    status.state = JobState::Failed;
                    status.error = Some(e);
                }
            }
            status.stoppable = true;
            sink.report(status);
            drop(store);
            (this.shelved)();
            this.going.send_modify(|n| *n -= 1);
        });
        Ok(())
    }
}

/// The store has been held since before the card was confirmed again, so what is
/// planned here is what is deleted.
fn prune(engine: &Engine, agreed: &Prune) -> Result<Vec<String>, ErrorView> {
    let now = pruning(engine, agreed.shelf, &agreed.which)?;
    if now.inputs != agreed.inputs {
        return Err(ErrorView::usage(
            PRUNE_FAILED,
            "What it would remove changed; nothing was removed. Ask for it again.",
        ));
    }
    let removed = now
        .plan
        .remove
        .iter()
        .map(|t| format!("Removed {}", t.target));
    let removed = removed.collect();
    store::apply_prune(now.plan).map_err(|e| {
        tracing::warn!("{PRUNE_FAILED}: {}", errors::logged(&e));
        ErrorView::failed(PRUNE_FAILED, "Not everything could be removed.")
    })?;
    Ok(removed)
}

/// Call it off the runtime's workers.
fn pruning(engine: &Engine, shelf: Shelf, which: &str) -> Result<Pruning, ErrorView> {
    let (targets, rules) = if which == "unused" {
        let sweep = store::sweep_shelf(shelf);
        (sweep.targets, sweep.kept)
    } else {
        // As `gogo runtimes prune <id>`: the id as one target.
        (vec![which.to_string()], Vec::new())
    };
    let plan = store::plan_prune(&targets).map_err(|e| {
        tracing::warn!("{CANT_PRUNE}: {}", errors::logged(&e));
        let message = if gogo::macapp::launch::unreachable_games().is_empty() {
            "The runtime store could not be read."
        } else {
            "A game's drive is not there, so what it uses is unknown. Mount it, or remove the game."
        };
        ErrorView::failed(CANT_PRUNE, message)
    })?;
    if plan.remove.is_empty() {
        let message = match plan.kept.iter().find(|(target, _)| target == which) {
            Some((_, users)) => format!(
                "{which} is used by {}, so none of its versions is removed.",
                used_by(engine, users)
            ),
            None if plan.shared.is_empty() => "Every cached version is in use or kept.".to_string(),
            None => "What is left is in a Steam's tools folder, which the app never deletes from."
                .to_string(),
        };
        return Err(ErrorView::usage("Nothing to prune", message));
    }
    let step = |kind, text: String, bytes| PlanStep { kind, text, bytes };
    let mut steps = Vec::new();
    let mut freed = 0;
    for tree in &plan.remove {
        let bytes = tree.bytes();
        freed += bytes;
        let versions = tree.versions.join(", ");
        let what = if tree.target.contains('/') || versions.is_empty() {
            tree.target.clone()
        } else {
            format!("{} ({versions})", tree.target)
        };
        steps.push(step(StepKind::Delete, what, Some(bytes)));
    }
    for (target, users) in &plan.kept {
        let text = format!("Keeps {target}: used by {}", used_by(engine, users));
        steps.push(step(StepKind::Info, text, None));
    }
    for (target, why) in &rules {
        steps.push(step(StepKind::Info, format!("Keeps {target}: {why}"), None));
    }
    for shared in &plan.shared {
        let text = format!(
            "Leaves {} in {}: other launchers may use it",
            shared.target,
            errors::path(&shared.path.display().to_string())
        );
        steps.push(step(StepKind::Info, text, None));
    }
    let removed: Vec<_> = plan
        .remove
        .iter()
        .map(|t| (&t.target, &t.versions, &t.path))
        .collect();
    let inputs = digest(&(shelf, which, removed, &plan.kept, &plan.shared, &rules));
    let card = Plan {
        verb: "Remove".to_string(),
        title: if which == "unused" {
            format!("Remove unused {}?", shelf.command())
        } else {
            format!("Remove unused versions of {which}?")
        },
        subject: String::new(),
        steps,
        download: None,
        disk_delta: Some(-i64::try_from(freed).unwrap_or(i64::MAX)),
        free: None,
        warnings: default_goes(engine, &plan),
        reversible: true,
    };
    Ok(Pruning { plan, card, inputs })
}

/// The games behind `users`, by title where it is known.
fn used_by(engine: &Engine, users: &[Reference]) -> String {
    let mut games: Vec<String> = users
        .iter()
        .map(|r| {
            let known = r.gogid.parse().ok().and_then(|id| engine.known_title(id));
            known.unwrap_or_else(|| r.gogid.clone())
        })
        .collect();
    games.dedup();
    games.join(", ")
}

/// A warning if `plan` removes the newest cached build of the default runtime.
fn default_goes(engine: &Engine, plan: &PrunePlan) -> Vec<String> {
    let stored = gogo::linuxapp::stored_key(engine.config_path(), "default_runtime");
    let Ok(ProtonRef::Catalog { id, .. }) = default_ref(stored.as_deref()) else {
        return Vec::new();
    };
    let mut cached = store::load_manifest();
    cached.retain(|m| m.id == id && !store::is_derived(&m.version));
    let Some(newest) = cached.iter().max_by_key(|m| &m.fetched_at) else {
        return Vec::new();
    };
    let goes = plan
        .remove
        .iter()
        .any(|t| t.versions.contains(&newest.version));
    goes.then(|| {
        format!(
            "This removes {id} {}, the newest of the default runtime: the next set-up \
             downloads it again.",
            newest.version
        )
    })
    .into_iter()
    .collect()
}

/// Write how a runtime install ended into its job's status: `Ok(true)` installed,
/// `Ok(false)` stopped, else why it failed. `done` gives the steps of one that is done.
fn finish(s: &mut JobStatus, ended: Result<bool, ErrorView>, done: impl FnOnce() -> Vec<Step>) {
    s.stoppable = true;
    meter::ended(s, matches!(ended, Ok(true)));
    match ended {
        Ok(true) => {
            s.state = JobState::Done;
            s.fraction = Some(1.0);
            s.steps = done();
        }
        Ok(false) => s.state = JobState::Cancelled,
        Err(error) => {
            s.state = JobState::Failed;
            s.error = Some(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use gogo_gui_model::JobKind;

    use super::*;

    /// An install halfway through its download, with figures a rate was measured for.
    fn fetching() -> JobStatus {
        JobStatus {
            state: JobState::Running,
            bytes: Some(3),
            total: Some(12),
            rate: Some(5),
            eta: Some(2.0),
            ..JobStatus::queued(JobKind::RuntimeInstall)
        }
    }

    #[test]
    fn an_ended_install_has_no_rate_and_a_done_one_all_its_bytes() {
        let mut done = fetching();
        finish(&mut done, Ok(true), Vec::new);
        assert_eq!(done.state, JobState::Done);
        assert_eq!(
            (done.bytes, done.total, done.rate, done.eta),
            (Some(12), Some(12), None, None)
        );
        for ended in [Ok(false), Err(ErrorView::failed("t", "m"))] {
            let mut stopped = fetching();
            finish(&mut stopped, ended, Vec::new);
            assert!(stopped.state.is_terminal());
            assert_eq!(
                (stopped.bytes, stopped.rate, stopped.eta),
                (Some(3), None, None)
            );
        }
    }
}
