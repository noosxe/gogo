//! The jobs of the snapshot actions. One can be cancelled only while it waits for
//! its game: core takes no stop signal (#652), so once it runs the app refuses to
//! stop it and to close the window, and waits for it when the window goes anyway. A
//! killed run is settled by core's journals.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gogo_gui_model::{
    ErrorView, JobControl, JobKind, JobSink, JobState, JobStatus, Jobs, Step, StepState,
};
use tokio_util::sync::CancellationToken;

use super::super::lock;
use super::Actions;
use super::snapshots::{Op, failed, job_line};

/// Progress is reported at most this often (design 25 §3).
const PACE: Duration = Duration::from_millis(100);

struct State {
    sink: Option<JobSink>,
    status: JobStatus,
    cancel: CancellationToken,
}

pub(super) struct Job {
    game: u64,
    op: Op,
    state: Mutex<State>,
}

impl Job {
    fn update(&self, change: impl FnOnce(&mut JobStatus)) {
        let mut state = lock(&self.state);
        change(&mut state.status);
        if let Some(sink) = &state.sink {
            sink.report(state.status.clone());
        }
    }

    /// Stop a job that is waiting. One that runs is left alone.
    fn stop(&self, to: JobState) {
        let mut state = lock(&self.state);
        if !state.status.stoppable {
            return;
        }
        state.cancel.cancel();
        state.status.state = to;
        if let Some(sink) = &state.sink {
            sink.report(state.status.clone());
        }
    }
}

impl Actions {
    /// Queue a confirmed snapshot action of the game `id`.
    pub(super) fn queue_job(
        self: &Arc<Self>,
        id: u64,
        title: &str,
        op: Op,
        jobs: &mut Jobs<'_>,
    ) -> Result<(), ErrorView> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        self.engine.refuse_starting(id)?;
        let mut status = JobStatus::queued(match op {
            Op::Rollback(_) | Op::Settle => JobKind::Rollback,
            Op::Remove { .. } => JobKind::Remove,
            _ => JobKind::Snapshot,
        });
        status.game = Some(match op {
            Op::Remove { .. } => self.engine.plain_game(id, title),
            _ => self.engine.setup_game(id, title),
        });
        let cancel = CancellationToken::new();
        let job = Arc::new(Job {
            game: id,
            op,
            state: Mutex::new(State {
                sink: None,
                status: status.clone(),
                cancel: cancel.clone(),
            }),
        });
        let control = Box::new(Control {
            actions: Arc::clone(self),
            job: Arc::clone(&job),
        });
        let sink = jobs.add_listed(status, control);
        lock(&job.state).sink = Some(sink);
        lock(&self.jobs).push(Arc::downgrade(&job));
        self.start(job, cancel);
        Ok(())
    }

    fn start(self: &Arc<Self>, job: Arc<Job>, cancel: CancellationToken) {
        if self.closing.load(Ordering::Acquire) {
            return;
        }
        self.going.send_modify(|n| *n += 1);
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            this.drive(&job, &cancel).await;
            this.going.send_modify(|n| *n -= 1);
        });
    }

    async fn drive(&self, job: &Arc<Job>, cancel: &CancellationToken) {
        // Beside the downloads: no download, set-up or build of the game meanwhile.
        let mut game = self.downloads.lease(job.game);
        if cancel.run_until_cancelled(game.turn()).await.is_none() {
            return;
        }
        // The writes asked before it come first.
        let mut writing = self.writing.subscribe();
        let _ = writing.wait_for(|&n| n == 0).await;
        {
            let mut state = lock(&job.state);
            // The last moment a cancel or a closing app is heeded.
            if cancel.is_cancelled() || self.closing.load(Ordering::Acquire) {
                return;
            }
            // A job taken up again may have been overtaken by a start.
            if let Err(error) = self.engine.refuse_starting(job.game) {
                state.status.state = JobState::Failed;
                state.status.error = Some(error);
                if let Some(sink) = &state.sink {
                    sink.report(state.status.clone());
                }
                return;
            }
            state.status.state = JobState::Running;
            state.status.stoppable = false;
            if let Some(sink) = &state.sink {
                sink.report(state.status.clone());
            }
        }
        let pipelines = self.engine.pipelines();
        let running = Arc::clone(job);
        let done = tokio::task::spawn_blocking(move || {
            let (backends, keep_auto) = pipelines.snapshots();
            let reported = Mutex::new(Instant::now());
            let progress = |fraction: f64| {
                let mut reported = lock(&reported);
                if reported.elapsed() >= PACE {
                    *reported = Instant::now();
                    running.update(|s| s.fraction = Some(fraction));
                }
            };
            running
                .op
                .run(&running.game.to_string(), &backends, keep_auto, &progress)
        })
        .await;
        match done {
            Ok(Ok(said)) => job.update(|s| {
                s.state = JobState::Done;
                s.stoppable = true;
                s.fraction = Some(1.0);
                // Where saves went is only said here.
                s.steps = said
                    .into_iter()
                    .map(|name| Step {
                        name,
                        state: StepState::Done,
                        took: None,
                    })
                    .collect();
            }),
            other => {
                let error = match other {
                    Ok(Err(e)) => {
                        let mut error = failed(job.op.failure(), &e);
                        if job.op.reshapes() {
                            error.message = job_line(&error.message);
                        }
                        error
                    }
                    _ => ErrorView::failed(job.op.failure(), "it stopped"),
                };
                job.update(|s| {
                    s.state = JobState::Failed;
                    s.stoppable = true;
                    s.error = Some(error);
                });
            }
        }
        drop(game);
        if job.op.reshapes() {
            (self.reshaped)(job.game);
        } else {
            (self.changed)(job.game);
        }
    }

    /// Whether a snapshot action of the game is queued or running.
    pub(in crate::core) fn working_on(&self, id: u64) -> bool {
        let mut jobs = lock(&self.jobs);
        jobs.retain(|j| j.strong_count() > 0);
        jobs.iter()
            .filter_map(std::sync::Weak::upgrade)
            .any(|j| j.game == id && !lock(&j.state).status.state.is_terminal())
    }

    /// Start nothing more, and stop what can be stopped.
    pub(super) fn close_jobs(&self) {
        self.closing.store(true, Ordering::Release);
        for job in lock(&self.jobs).iter().filter_map(std::sync::Weak::upgrade) {
            let state = lock(&job.state);
            if state.status.stoppable {
                state.cancel.cancel();
            } else {
                tracing::warn!("waiting for a snapshot to end");
            }
        }
    }
}

pub(super) type Held = std::sync::Weak<Job>;

struct Control {
    actions: Arc<Actions>,
    job: Arc<Job>,
}

impl Control {
    fn restart(&mut self, sink: JobSink) {
        // The user asks again, and sees what it would do then.
        if self.job.op.destructive() {
            return;
        }
        let cancel = CancellationToken::new();
        {
            let mut state = lock(&self.job.state);
            state.cancel = cancel.clone();
            state.status.state = JobState::Queued;
            state.status.stoppable = true;
            state.status.error = None;
            state.status.fraction = None;
            sink.report(state.status.clone());
            state.sink = Some(sink);
        }
        self.actions.start(Arc::clone(&self.job), cancel);
    }
}

impl JobControl for Control {
    fn cancel(&mut self) {
        self.job.stop(JobState::Cancelled);
    }

    fn pause(&mut self) {
        // A confirmation covers one run: a removal that is held would be taken up
        // again later without one, so it is cancelled instead.
        self.job.stop(if self.job.op.destructive() {
            JobState::Cancelled
        } else {
            JobState::Paused
        });
    }

    fn resume(&mut self, sink: JobSink) {
        self.restart(sink);
    }

    fn retry(&mut self, sink: JobSink) {
        self.restart(sink);
    }
}
