//! `runtimes.install` and `renderers.install` (design 26 §4.9): what `gogo runtimes
//! install` and `gogo renderers install` do, planned first, then run as a job.
//!
//! The runtime store takes no lock of its own (#653), so the app has one: an install
//! holds it alone, and the jobs that may provision a runtime share it.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use gogo::engine::events::ProgressEvent;
use gogo::linuxapp::preview::{Answers, EntryPreview};
use gogo::macapp::MacAppError;
use gogo_contract::PlanFacts;
use gogo_gui_model::{
    Call, ErrorView, JobControl, JobKind, JobSink, JobState, JobStatus, Jobs, Plan, PlanHandle,
    PlanReply, PlanStep, Planned, PromptAnswer, Step, StepKind, StepState,
};
use tokio_util::sync::CancellationToken;

use super::super::engine::Engine;
use super::super::install::{answered, digest, saved};
use super::super::{errors, lock};
use super::Actions;

pub(super) const ACTIONS: &[&str] = &["runtimes.install", "renderers.install"];

/// Progress is reported at most this often (design 25 §3).
const PACE: Duration = Duration::from_millis(100);

const CANT_PLAN: &str = "Install can't be planned";
const FAILED: &str = "Install failed";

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
            return reply.send(Err(errors::unavailable()));
        }
        let renderer = call.name() == "renderers.install";
        let Some(id) = call.text("id").map(str::to_string) else {
            return reply.send(Err(super::refused("nothing was named")));
        };
        if self.installing(&id) {
            return reply.send(Err(ErrorView::usage(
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
                }) => reply.send(Ok(Planned {
                    plan: *plan,
                    facts,
                    inputs,
                    handle: PlanHandle::new(super::Agreed::Install(agreed)),
                })),
                Err(e) => reply.send(Err(e)),
            }
        });
    }

    /// Whether an install of `id` is queued or running.
    fn installing(&self, id: &str) -> bool {
        self.shelf_jobs()
            .iter()
            .any(|j| j.agreed.preview.id == id && j.live())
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
                        s.bytes = *bytes;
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
        job.update(|s| {
            s.stoppable = true;
            match done {
                Ok(Ok(true)) => {
                    s.state = JobState::Done;
                    s.fraction = Some(1.0);
                    s.steps = steps(&job.agreed.preview, StepState::Done, StepState::Done);
                }
                Ok(Ok(false)) => s.state = JobState::Cancelled,
                Ok(Err(e)) => {
                    s.state = JobState::Failed;
                    s.error = Some(failure(FAILED, &e));
                }
                Err(_) => {
                    s.state = JobState::Failed;
                    s.error = Some(ErrorView::failed(FAILED, "it stopped"));
                }
            }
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
