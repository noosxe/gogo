//! `game.verify` and `game.verify_fix` (design 26 §4.3): the downloaded files of a game
//! checked against GOG's checksums, as `gogo verify` checks them, and the damaged ones
//! downloaded again.
//!
//! A check holds its game against downloads, needs no network while the checksums are
//! cached, and can be stopped between two reads. What it found is kept for the session
//! alone: it is what a repair fetches and what `game.files` says is verified.

use crate::core::SendChecked;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Instant, SystemTime};

use gogo::state::records::InstallRecord;
use gogo_gui_model::{
    Call, ErrorView, JobControl, JobKind, JobSink, JobState, JobStatus, Jobs, PlanReply, Step,
    StepState,
};
use tokio_util::sync::CancellationToken;

use super::super::{errors, lock, text};
use super::plan::Request;
use super::{Downloads, Going, PACE};

/// What a check found.
#[derive(Debug, Clone, Default)]
pub(crate) struct Verdict {
    /// The files that differ from their checksums.
    failed: Vec<InstallRecord>,
    /// Each file that could be checked, by DLC and file id.
    files: HashMap<(Option<u64>, String), Checked>,
}

#[derive(Debug, Clone)]
struct Checked {
    matched: bool,
    path: PathBuf,
    /// What the file was when it was read.
    stamp: Stamp,
}

/// When a file was last written and how long it is; `None` if it isn't there.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    Some((meta.modified().ok()?, meta.len()))
}

impl Verdict {
    /// Whether the file matched; `None` if it was not checked.
    pub(crate) fn of(&self, dlc: Option<u64>, file_id: &str) -> Option<bool> {
        self.files
            .get(&(dlc, file_id.to_string()))
            .map(|f| f.matched)
    }

    /// Whether every file checked is still what was read: another gogo, or anything
    /// else, may have changed one since.
    pub(crate) fn current(&self) -> bool {
        self.files.values().all(|f| stamp(&f.path) == f.stamp)
    }

    fn add(&mut self, record: &InstallRecord, path: PathBuf, stamp: Stamp, matched: bool) {
        self.files.insert(
            (record.dlc_id, record.file_id.clone()),
            Checked {
                matched,
                path,
                stamp,
            },
        );
        if !matched {
            self.failed.push(record.clone());
        }
    }
}

struct State {
    sink: Option<JobSink>,
    status: JobStatus,
    cancel: CancellationToken,
}

pub(super) struct Check {
    product: u64,
    state: Mutex<State>,
}

impl Check {
    /// Change and report the status, unless the run of `cancel` has been stopped.
    fn update(&self, cancel: &CancellationToken, change: impl FnOnce(&mut JobStatus)) {
        let mut state = lock(&self.state);
        if cancel.is_cancelled() {
            return;
        }
        change(&mut state.status);
        if let Some(sink) = &state.sink {
            sink.report(state.status.clone());
        }
    }

    fn stop(&self, to: JobState) {
        let mut state = lock(&self.state);
        if state.status.state.is_terminal() {
            return;
        }
        state.cancel.cancel();
        state.status.state = to;
        if let Some(sink) = &state.sink {
            sink.report(state.status.clone());
        }
    }

    fn live(&self) -> bool {
        !lock(&self.state).status.state.is_terminal()
    }
}

fn game_of(call: &Call) -> Result<u64, ErrorView> {
    call.text("id")
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| ErrorView::usage("This action can't run", "the game is unknown"))
}

/// The recorded downloads of `product`, by path.
fn records(product: u64) -> Result<Vec<InstallRecord>, ErrorView> {
    let mut records = gogo::state::State::load()
        .map_err(|_| {
            ErrorView::failed(
                "The files can't be checked",
                "the record of downloads could not be read",
            )
        })?
        .installs;
    records.retain(|r| r.product_id == product);
    records.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(records)
}

fn nothing_downloaded() -> ErrorView {
    ErrorView::usage(
        "Nothing downloaded to check",
        "Only downloaded installer files are checked, and this game has none.",
    )
}

fn file_name(record: &InstallRecord) -> String {
    let name = record.path.file_name().unwrap_or_default();
    text::line(&name.to_string_lossy())
}

impl Downloads {
    fn checks(&self) -> Vec<Arc<Check>> {
        let mut checks = lock(&self.checks);
        checks.retain(|c| c.strong_count() > 0);
        checks.iter().filter_map(Weak::upgrade).collect()
    }

    fn checking(&self, product: u64) -> bool {
        self.checks()
            .iter()
            .any(|c| c.product == product && c.live())
    }

    /// `game.verify`: queue a check of what the install records name.
    pub(crate) fn verify(
        self: &Arc<Self>,
        call: &Call,
        jobs: &mut Jobs<'_>,
    ) -> Result<(), ErrorView> {
        let product = game_of(call)?;
        if self.checking(product) {
            return Err(ErrorView::usage(
                "Already in the queue",
                "This game is being checked; see the queue.",
            ));
        }
        let records = records(product)?;
        let Some(first) = records.first() else {
            return Err(nothing_downloaded());
        };
        let title = first.product_title.clone().unwrap_or_default();
        let mut status = JobStatus::queued(JobKind::Verify);
        status.game = Some(self.engine.plain_game(product, &title));
        status.total = Some(records.iter().map(|r| r.size).sum());
        let cancel = CancellationToken::new();
        let check = Arc::new(Check {
            product,
            state: Mutex::new(State {
                sink: None,
                status: status.clone(),
                cancel: cancel.clone(),
            }),
        });
        let sink = jobs.add(
            status,
            Box::new(Control {
                downloads: Arc::clone(self),
                check: Arc::clone(&check),
            }),
        );
        lock(&check.state).sink = Some(sink);
        lock(&self.checks).push(Arc::downgrade(&check));
        self.start_check(check, cancel);
        Ok(())
    }

    /// `game.verify_fix`: plan to download what the last check found damaged.
    pub(crate) fn plan_repair(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        let request = game_of(call).and_then(|product| {
            self.engine.refuse_starting(product)?;
            if self.checking(product) {
                return Err(ErrorView::usage(
                    "The game is being checked",
                    "Repair it once the check has ended.",
                ));
            }
            match self.engine.verdict(product) {
                None => Err(ErrorView::usage(
                    "Verify the files first",
                    "A repair downloads only what a check found damaged.",
                )),
                Some(v) if v.failed.is_empty() => Err(ErrorView::usage(
                    "Nothing to repair",
                    "The last check found no damaged file.",
                )),
                Some(v) => Ok(Request::repair(product, v.failed)),
            }
        });
        match request {
            Ok(request) => self.plan_request(request, reply),
            Err(e) => reply.send_checked(Err(e)),
        }
    }

    pub(super) fn checking_any(&self) -> bool {
        self.checks().iter().any(|check| check.live())
    }

    pub(super) fn stop_checks(&self) {
        for check in self.checks() {
            lock(&check.state).cancel.cancel();
        }
    }

    fn start_check(self: &Arc<Self>, check: Arc<Check>, cancel: CancellationToken) {
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let going = Going::new(&self.going);
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let _going = going;
            this.drive_check(check, cancel).await;
        });
    }

    async fn drive_check(&self, check: Arc<Check>, cancel: CancellationToken) {
        // No download of the game writes these files meanwhile.
        let mut game = self.lease(check.product);
        if cancel.run_until_cancelled(game.turn()).await.is_none() {
            return;
        }
        // Read now: what ran before this turn may have downloaded or removed files.
        let records = match records(check.product) {
            Ok(records) if !records.is_empty() => records,
            read => {
                let error = read.err().unwrap_or_else(nothing_downloaded);
                drop(game);
                check.update(&cancel, |s| {
                    s.state = JobState::Failed;
                    s.error = Some(error);
                });
                return;
            }
        };
        let total = records.iter().map(|r| r.size).sum();
        check.update(&cancel, |s| {
            s.state = JobState::Running;
            s.total = Some(total);
        });
        let root = self.engine.download_dir().to_path_buf();
        let http = self.engine.http();
        // Asked for only if a checksum is missing, and then once.
        let mut token = None;
        let mut verdict = Verdict::default();
        let mut steps = Vec::new();
        let mut before = 0;
        let mut gone = 0;
        for record in &records {
            let path = root.join(&record.path);
            // Before it is read, so that a change made meanwhile shows.
            let read = stamp(&path);
            let name = file_name(record);
            // A file that was removed is not a damaged one.
            if read.is_none() {
                gone += 1;
                steps.push(Step {
                    name: format!("{name}: the file is gone, not checked"),
                    state: StepState::Pending,
                    took: None,
                });
                continue;
            }
            let wanted = record.clone();
            let cached =
                tokio::task::spawn_blocking(move || gogo::engine::verify::cached_checksum(&wanted))
                    .await
                    .ok()
                    .flatten();
            let doc = match cached {
                Some(doc) => Some(doc),
                None => {
                    if token.is_none() {
                        // Never dropped half way: it can hold a token refresh.
                        token = Some(self.engine.access_token().await.ok());
                        self.engine.persist().await;
                    }
                    match token.as_ref().and_then(Option::as_ref) {
                        Some(token) => cancel
                            .run_until_cancelled(gogo::engine::verify::fetch_checksum(
                                &http, token, record,
                            ))
                            .await
                            .flatten(),
                        None => None,
                    }
                }
            };
            if cancel.is_cancelled() {
                return;
            }
            let Some(doc) = doc else {
                steps.push(Step {
                    name: format!("{name}: no checksum, not checked"),
                    state: StepState::Pending,
                    took: None,
                });
                continue;
            };
            let (hashed, running, stop) = (path.clone(), Arc::clone(&check), cancel.clone());
            let matched = tokio::task::spawn_blocking(move || {
                let mut reported = Instant::now();
                gogo::engine::verify_stoppable(
                    &hashed,
                    &doc,
                    &|| stop.is_cancelled(),
                    &mut |hashed| {
                        if reported.elapsed() >= PACE {
                            reported = Instant::now();
                            running.update(&stop, |s| progress(s, before + hashed));
                        }
                    },
                )
            })
            .await;
            let matched = match matched {
                Ok(Some(matched)) => matched,
                // Stopped: the control has said what the job shows.
                Ok(None) => return,
                Err(_) => false,
            };
            verdict.add(record, path, read, matched);
            steps.push(Step {
                name,
                state: if matched {
                    StepState::Done
                } else {
                    StepState::Failed
                },
                took: None,
            });
            before += record.size;
            check.update(&cancel, |s| progress(s, before));
        }
        let error = if !verdict.failed.is_empty() {
            Some(errors::corrupt(verdict.failed.len()))
        } else if verdict.files.is_empty() {
            Some(ErrorView::failed(
                "Nothing could be checked",
                if gone > 0 {
                    "the downloaded files are gone; download them again"
                } else {
                    "no checksum is at hand; sign in, then verify again"
                },
            ))
        } else {
            None
        };
        if cancel.is_cancelled() {
            return;
        }
        if verdict.files.is_empty() {
            self.engine.forget_verdict(check.product);
        } else {
            self.engine.set_verdict(check.product, verdict);
        }
        // The job holds the game no longer once it shows as ended.
        drop(game);
        check.update(&cancel, |s| {
            s.steps = steps;
            match error {
                Some(error) => {
                    s.state = JobState::Failed;
                    s.error = Some(error);
                }
                None => {
                    s.state = JobState::Done;
                    s.fraction = Some(1.0);
                }
            }
        });
        (self.ended)(check.product);
    }
}

fn progress(status: &mut JobStatus, bytes: u64) {
    status.bytes = Some(bytes);
    status.fraction = status
        .total
        .filter(|&total| total > 0)
        .map(|total| (bytes as f64 / total as f64).min(1.0));
}

struct Control {
    downloads: Arc<Downloads>,
    check: Arc<Check>,
}

impl Control {
    /// A check changes nothing, so it simply starts over.
    fn restart(&mut self, sink: JobSink) {
        let cancel = CancellationToken::new();
        {
            let mut state = lock(&self.check.state);
            state.cancel = cancel.clone();
            state.status.state = JobState::Queued;
            state.status.error = None;
            state.status.steps = Vec::new();
            state.status.bytes = None;
            state.status.fraction = None;
            sink.report(state.status.clone());
            state.sink = Some(sink);
        }
        self.downloads.start_check(Arc::clone(&self.check), cancel);
    }
}

impl JobControl for Control {
    fn cancel(&mut self) {
        self.check.stop(JobState::Cancelled);
    }

    fn pause(&mut self) {
        self.check.stop(JobState::Paused);
    }

    fn resume(&mut self, sink: JobSink) {
        self.restart(sink);
    }

    fn retry(&mut self, sink: JobSink) {
        self.restart(sink);
    }
}
