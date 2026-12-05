//! The jobs of the actions that change a game's files: snapshots, removals and moves.
//! Except for a move, one can be cancelled only while it waits for its game: core takes
//! no stop signal (#652), so once it runs the app refuses to stop it and to close the
//! window, and waits for it when the window goes anyway. A move can be stopped while it
//! copies. A killed run is settled by core's journals.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gogo_gui_model::{
    ErrorView, JobControl, JobKind, JobSink, JobState, JobStatus, Jobs, Step, StepState,
};
use tokio_util::sync::CancellationToken;

use super::super::lock;
use super::super::meter::{self, Counted, Meter};
use super::Actions;
use super::dlc;
use super::relocate;
use super::snapshots::{Op, failed};
use super::update;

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
        if matches!(
            self.op,
            Op::Move(_) | Op::Update(_) | Op::Backup(_) | Op::Dlc(_)
        ) && state.status.state == JobState::Running
        {
            // A running move, update, backup or DLC change says itself whether it
            // stopped.
            state.status.stoppable = false;
        } else {
            state.status.state = to;
        }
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
        // A backup only reads the cloud: it runs beside the game.
        if !matches!(op, Op::Backup(_)) {
            self.engine.refuse_starting(id)?;
        }
        let mut status = JobStatus::queued(match &op {
            Op::Rollback(_) | Op::Settle => JobKind::Rollback,
            Op::Remove { .. } => JobKind::Remove,
            Op::Move(_) => JobKind::Move,
            Op::Update(_) | Op::SettleUpdate(_) => JobKind::Update,
            Op::Saves(_) | Op::Backup(_) => JobKind::Saves,
            Op::Dlc(agreed) => agreed.kind(),
            _ => JobKind::Snapshot,
        });
        status.game = Some(match op {
            Op::Remove { .. } | Op::Move(_) | Op::Update(_) | Op::SettleUpdate(_) | Op::Dlc(_) => {
                self.engine.plain_game(id, title)
            }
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
        let update = matches!(job.op, Op::Update(_));
        // One update at a time. Only an update takes a place in that line: one
        // never waited for would hold up everything behind it.
        let mut one = update.then(|| self.updates.join(job.game));
        if let Some(place) = &mut one
            && cancel.run_until_cancelled(place.turn()).await.is_none()
        {
            return;
        }
        // No download, set-up or build of the game meanwhile; an update, and a DLC
        // change that downloads, takes a download's slot too.
        let slot = update || matches!(&job.op, Op::Dlc(agreed) if agreed.takes_slot());
        let mut game = if slot {
            self.downloads.join(job.game)
        } else {
            self.downloads.lease(job.game)
        };
        if cancel.run_until_cancelled(game.turn()).await.is_none() {
            return;
        }
        // An update or DLC change may provision a runtime: not while one is installed
        // or pruned.
        let _store = if job.op.provisions() {
            let shared = cancel.run_until_cancelled(self.engine.store.read()).await;
            if shared.is_none() {
                return;
            }
            shared
        } else {
            None
        };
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
            if !matches!(job.op, Op::Backup(_))
                && let Err(error) = self.engine.refuse_starting(job.game)
            {
                state.status.state = JobState::Failed;
                state.status.error = Some(error);
                if let Some(sink) = &state.sink {
                    sink.report(state.status.clone());
                }
                return;
            }
            state.status.state = JobState::Running;
            // Only a move, an update, a backup and some DLC changes take a stop once
            // they run.
            state.status.stoppable = match &job.op {
                Op::Move(_) | Op::Update(_) | Op::Backup(_) => true,
                Op::Dlc(agreed) => agreed.stoppable_at_start(),
                _ => false,
            };
            if let Some(sink) = &state.sink {
                sink.report(state.status.clone());
            }
        }
        if update {
            self.run_update(job.game, job, cancel).await;
            drop(game);
            return (self.reshaped)(job.game);
        }
        if matches!(job.op, Op::Dlc(_)) {
            self.run_dlc(job, cancel).await;
            drop(game);
            // However it ended: a stopped or failed one leaves its change behind.
            return (self.reshaped)(job.game);
        }
        if matches!(job.op, Op::SettleUpdate(_)) {
            let running = Arc::clone(job);
            let ended = tokio::task::spawn_blocking(move || {
                let Op::SettleUpdate(agreed) = &running.op else {
                    return update::Ended::Cancelled;
                };
                update::run_settle(running.game, agreed)
            })
            .await
            .unwrap_or_else(|_| {
                update::Ended::Failed(ErrorView::failed(job.op.failure(), "it stopped"))
            });
            job.update(|s| update::end(s, ended));
            drop(game);
            return (self.reshaped)(job.game);
        }
        if matches!(job.op, Op::Saves(_)) {
            self.run_saves(job).await;
            drop(game);
            return (self.changed)(job.game);
        }
        // Nothing of the game changed, so the last saves check stands.
        if matches!(job.op, Op::Backup(_)) {
            self.run_backup(job, cancel).await;
            return;
        }
        let pipelines = self.engine.pipelines();
        let running = Arc::clone(job);
        let stop = cancel.clone();
        let done = tokio::task::spawn_blocking(move || {
            let (backends, keep_auto) = pipelines.snapshots();
            let gogid = running.game.to_string();
            if let Op::Move(agreed) = &running.op {
                let mut reported = Instant::now();
                let mut meter = Meter::default();
                let mut progress = |at: relocate::Progress| {
                    // That it can no longer be stopped is said at once.
                    if !at.stoppable || reported.elapsed() >= PACE {
                        reported = Instant::now();
                        running.update(|s| {
                            s.fraction = Some(at.fraction);
                            s.stoppable = at.stoppable && !stop.is_cancelled();
                            meter.count(s, at.counted);
                        });
                    }
                };
                return relocate::run(
                    agreed,
                    &gogid,
                    &backends,
                    pipelines.move_faults(),
                    &stop,
                    &mut progress,
                );
            }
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
                .run(&gogid, &backends, keep_auto, &progress)
                .map(Some)
        })
        .await;
        let ended = match done {
            Ok(Ok(None)) => None,
            Ok(Ok(Some(said))) => Some(Ok(said)),
            Ok(Err(e)) => Some(Err(failed(job.op.failure(), &e))),
            Err(_) => Some(Err(ErrorView::failed(job.op.failure(), "it stopped"))),
        };
        job.update(|s| finish(s, ended));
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

    /// Whether any job of these actions, runtime installs and prunes among them, is
    /// queued, running or paused, or still ending.
    pub(in crate::core) fn holds_jobs(&self) -> bool {
        *self.going.borrow() > 0
            || self.installing_any()
            || lock(&self.jobs)
                .iter()
                .filter_map(std::sync::Weak::upgrade)
                .any(|j| !lock(&j.state).status.state.is_terminal())
    }

    /// Whether a job that may use the runtime store (an update, the settling of
    /// one, a DLC change) is queued, running or paused.
    pub(super) fn updating_any(&self) -> bool {
        let jobs = lock(&self.jobs);
        jobs.iter()
            .filter_map(std::sync::Weak::upgrade)
            .any(|j| j.op.provisions() && !lock(&j.state).status.state.is_terminal())
    }

    /// Start nothing more, and stop what can be stopped.
    pub(super) fn close_jobs(&self) {
        self.closing.store(true, Ordering::Release);
        for job in lock(&self.jobs).iter().filter_map(std::sync::Weak::upgrade) {
            let state = lock(&job.state);
            if state.status.stoppable {
                state.cancel.cancel();
            } else {
                tracing::warn!("waiting for a job that can't be stopped");
            }
        }
    }
}

impl Actions {
    /// A cloud-save run, once it can't be stopped any more.
    async fn run_saves(&self, job: &Arc<Job>) {
        let (engine, running) = (Arc::clone(&self.engine), Arc::clone(job));
        let runtime = self.runtime.clone();
        let done = tokio::task::spawn_blocking(move || {
            let Op::Saves(agreed) = &running.op else {
                return Ok(Vec::new());
            };
            let (backends, keep_auto) = engine.pipelines().snapshots();
            let progress = paced(&running);
            super::saves::run(&engine, &runtime, agreed, &backends, keep_auto, &progress)
        })
        .await
        .unwrap_or_else(|_| Err(ErrorView::failed(job.op.failure(), "it stopped")));
        say(job, done);
    }

    /// A full backup of a game's cloud saves.
    async fn run_backup(&self, job: &Arc<Job>, cancel: &CancellationToken) {
        let (engine, running) = (Arc::clone(&self.engine), Arc::clone(job));
        let (runtime, stop) = (self.runtime.clone(), cancel.clone());
        let done = tokio::task::spawn_blocking(move || {
            let Op::Backup(held) = running.op else {
                return Ok(Some(Vec::new()));
            };
            let progress = paced(&running);
            let id = running.game;
            super::cloud_backup::run(&engine, &runtime, id, held, stop, &progress)
        })
        .await
        .unwrap_or_else(|_| Err(ErrorView::failed(job.op.failure(), "it stopped")));
        match done {
            Ok(None) => job.update(|s| {
                s.state = JobState::Cancelled;
                s.stoppable = true;
            }),
            Ok(Some(said)) => say(job, Ok(said)),
            Err(error) => say(job, Err(error)),
        }
    }

    async fn run_dlc(&self, job: &Arc<Job>, cancel: &CancellationToken) {
        let Op::Dlc(agreed) = &job.op else { return };
        let ended = match self.dlc_needs(agreed).await {
            Err(e) => update::Ended::Failed(e),
            Ok(needs) => {
                let (engine, running) = (Arc::clone(&self.engine), Arc::clone(job));
                let (limit, stop) = (self.downloads.rate_limit(), cancel.clone());
                tokio::task::spawn_blocking(move || {
                    let Op::Dlc(agreed) = &running.op else {
                        return update::Ended::Cancelled;
                    };
                    let meter = Mutex::new(Meter::default());
                    let report = |at: dlc::Report| {
                        running.update(|s| {
                            s.fraction = at.fraction;
                            s.stoppable = at.stoppable && !stop.is_cancelled();
                            lock(&meter).count(s, at.counted);
                        });
                    };
                    dlc::Run {
                        engine: &engine,
                        id: running.game,
                        dlc: agreed,
                        limit,
                        cancel: &stop,
                        report: &report,
                    }
                    .go(needs)
                })
                .await
                .unwrap_or_else(|_| {
                    update::Ended::Failed(ErrorView::failed(job.op.failure(), "it stopped"))
                })
            }
        };
        self.engine.persist().await;
        job.update(|s| update::end(s, ended));
    }

    async fn run_update(&self, id: u64, job: &Arc<Job>, cancel: &CancellationToken) {
        let Op::Update(_) = &job.op else { return };
        let session = match self.engine.access_token().await {
            Ok(_) => self.engine.session().await.ok().flatten(),
            Err(_) => None,
        };
        let ended = match session {
            None => update::Ended::Failed(ErrorView::usage(
                "Sign in to update",
                "Updating reads the game's builds from GOG.",
            )),
            Some(session) => {
                let (engine, running) = (Arc::clone(&self.engine), Arc::clone(job));
                let (limit, stop) = (self.downloads.rate_limit(), cancel.clone());
                tokio::task::spawn_blocking(move || {
                    let Op::Update(agreed) = &running.op else {
                        return update::Ended::Cancelled;
                    };
                    let meter = Mutex::new(Meter::default());
                    let report = |fraction: Option<f64>, stoppable: bool, counted: Counted| {
                        running.update(|s| {
                            s.fraction = fraction;
                            s.stoppable = stoppable && !stop.is_cancelled();
                            lock(&meter).count(s, counted);
                        });
                    };
                    update::run(&engine, session, id, agreed, limit, &stop, &report)
                })
                .await
                .unwrap_or_else(|_| {
                    update::Ended::Failed(ErrorView::failed(job.op.failure(), "it stopped"))
                })
            }
        };
        self.engine.persist().await;
        job.update(|s| update::end(s, ended));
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

/// Report a job's progress, at most every [`PACE`].
fn paced(job: &Job) -> impl Fn(f64) + '_ {
    let reported = Mutex::new(Instant::now());
    move |fraction: f64| {
        let mut reported = lock(&reported);
        if reported.elapsed() >= PACE {
            *reported = Instant::now();
            job.update(|s| s.fraction = Some(fraction));
        }
    }
}

/// How a cloud-save job ended: what it said as its steps, or why it failed.
fn say(job: &Job, done: Result<Vec<String>, ErrorView>) {
    job.update(|s| {
        s.stoppable = true;
        match done {
            Ok(said) => {
                s.state = JobState::Done;
                s.fraction = Some(1.0);
                s.steps = said
                    .into_iter()
                    .map(|name| Step {
                        name,
                        state: StepState::Done,
                        took: None,
                    })
                    .collect();
            }
            Err(error) => {
                s.state = JobState::Failed;
                s.error = Some(error);
            }
        }
    });
}

/// Write how a snapshot action (a move among them) ended into its job's status: `None`
/// when it was stopped, else what it said or why it failed.
fn finish(s: &mut JobStatus, ended: Option<Result<Vec<String>, ErrorView>>) {
    s.stoppable = true;
    meter::ended(s, matches!(ended, Some(Ok(_))));
    match ended {
        None => s.state = JobState::Cancelled,
        Some(Ok(said)) => {
            s.state = JobState::Done;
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
        }
        Some(Err(error)) => {
            s.state = JobState::Failed;
            s.error = Some(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use gogo_gui_model::JobKind;

    use super::*;

    /// A move halfway through its copy, with figures a rate was measured for.
    fn copying() -> JobStatus {
        JobStatus {
            state: JobState::Running,
            bytes: Some(3),
            total: Some(12),
            rate: Some(5),
            eta: Some(2.0),
            ..JobStatus::queued(JobKind::Move)
        }
    }

    #[test]
    fn an_ended_move_has_no_rate_and_a_done_one_all_its_bytes() {
        let mut done = copying();
        finish(&mut done, Some(Ok(vec!["Moved".to_string()])));
        assert_eq!(done.state, JobState::Done);
        assert_eq!(
            (done.bytes, done.total, done.rate, done.eta),
            (Some(12), Some(12), None, None)
        );
        for ended in [None, Some(Err(ErrorView::failed("t", "m")))] {
            let mut stopped = copying();
            finish(&mut stopped, ended);
            assert!(stopped.state.is_terminal());
            assert_eq!(
                (stopped.bytes, stopped.rate, stopped.eta),
                (Some(3), None, None)
            );
        }
    }
}
