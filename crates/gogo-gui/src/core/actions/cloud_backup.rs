//! `saves.backup` (design 22 §7.5): a full copy of a game's cloud saves in a new
//! folder, by core's own run ([`full`]). The card is a dry run of it; the job runs it
//! again, downloads no more than the card said (give or take [`margin`]), and can be
//! cancelled.
//!
//! It only reads the cloud and writes only its own folder, so it is not behind the
//! cloud-writes gate, and a running game doesn't refuse it. Another job or a set-up
//! of the game does, as for every job on a game.

use crate::core::SendChecked;
use std::sync::Arc;

use gogo::cloud::error::CloudError;
use gogo::cloud::full;
use gogo::cloud::locations::{Game, Lane};
use gogo::cloud::record;
use gogo::engine::Fs4FreeSpace;
use gogo::engine::events::ProgressEvent;
use gogo_contract::PlanFacts;
use gogo_gui_model::{Call, ErrorView, Plan, PlanHandle, PlanReply, PlanStep, Planned, StepKind};
use tokio_util::sync::CancellationToken;

use super::super::engine::Engine;
use super::super::saves as cloud;
use super::super::{errors, text};
use super::counted;
use super::{Actions, Agreed, built, snapshots};

pub(super) const ACTIONS: &[&str] = &["saves.backup"];

/// What its job's failure is titled.
pub(super) const FAILED: &str = "The cloud saves were not backed up";

/// What the card said of the cloud, which the job is held to.
#[derive(Debug, Clone, Copy)]
pub(super) struct Held {
    files: usize,
    bytes: u64,
}

/// How much more than the card's download the job still takes.
fn margin(bytes: u64) -> u64 {
    (bytes / 20).max(1 << 20)
}

fn no_cloud_saves() -> ErrorView {
    ErrorView::usage(
        "This game has no cloud saves",
        "GOG keeps none for its build.",
    )
}

/// The app's screen for `error`: [`cloud::view`], with the two causes that read
/// differently for a run that only writes its own folder. Core refuses a backup for
/// one reason: more to download than was agreed.
fn failed(error: &CloudError) -> ErrorView {
    let mut view = cloud::view(FAILED, error);
    match error {
        CloudError::Disk { .. } => {
            view.message = "The backup could not be written.".into();
            view.hint = "Check the free space; gogo's log says why.".into();
        }
        CloudError::Refused(_) => {
            view.message =
                "The cloud saves grew since you confirmed, so nothing was downloaded.".into();
            view.hint = "Try again.".into();
        }
        _ => {}
    }
    view
}

/// A backup folder as the card and the job show it: home as `~`, a folder outside it
/// not named.
fn folder(path: &std::path::Path) -> String {
    text::shown(&path.display().to_string(), errors::home().as_deref())
}

/// One run of the game `id`, dry or real. The core's futures are not `Send`: call it
/// from a blocking thread.
fn attempt(
    engine: &Arc<Engine>,
    runtime: &tokio::runtime::Handle,
    id: u64,
    options: full::Options,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<full::Report, ErrorView> {
    let body = async {
        let game = Game::find(&id.to_string(), Lane::host())?;
        let session = cloud::session(engine).await?;
        let provider = engine.one_refresh(session.as_ref());
        let gog = engine.cloud();
        let auth = gog.auth(&provider)?;
        let storage = gog.storage()?;
        full::run(
            &full::Inputs {
                game: &game,
                auth: &auth,
                storage: &storage,
                http: &engine.http(),
                config_base: &gog.config_base(),
                cache_dir: &gogo::state::cache::cache_dir(),
                record_dir: &record::default_dir(),
                space: &Fs4FreeSpace,
            },
            &options,
            emit,
        )
        .await
    };
    let report = runtime.block_on(async {
        let out = body.await;
        // On every way out: the content system's calls refresh on their own.
        engine.persist().await;
        out
    });
    let report = report.map_err(|e| failed(&e))?;
    // The core's words go to the log alone.
    for warning in &report.warnings {
        tracing::warn!("{}", errors::log_line(warning));
    }
    if report.no_cloud_saves {
        return Err(no_cloud_saves());
    }
    Ok(report)
}

/// The card of a dry run.
fn card(title: &str, id: u64, report: &full::Report) -> Result<(Plan, PlanFacts), ErrorView> {
    if report.is_empty() {
        return Err(ErrorView::usage(
            "Nothing to back up",
            "GOG's cloud holds no save of this game.",
        ));
    }
    let step = |kind, text: String| PlanStep {
        kind,
        text,
        bytes: None,
    };
    let into = folder(&full::game_dir(&record::default_dir(), id));
    let first = if report.files == 0 {
        step(
            StepKind::Info,
            format!(
                "The cloud holds no save files: only a note of its {} goes into a new folder in {into}",
                markers(report.deleted)
            ),
        )
    } else {
        step(
            StepKind::Download,
            format!(
                "{} from the cloud, into a new folder in {into}",
                files(report.files)
            ),
        )
    };
    let plan = Plan {
        verb: "Back up".to_string(),
        title: "Back up the cloud saves".to_string(),
        subject: title.to_string(),
        steps: vec![
            first,
            step(
                StepKind::Info,
                "Nothing in the game's folders or in the cloud changes".to_string(),
            ),
        ],
        download: (report.files > 0).then_some(report.bytes),
        disk_delta: None,
        free: None,
        warnings: Vec::new(),
        reversible: true,
    };
    let mut facts = PlanFacts::nothing_to_do();
    facts.changes = true;
    Ok((plan, facts))
}

fn files(count: usize) -> String {
    counted(count, "file")
}

fn markers(count: usize) -> String {
    format!(
        "{count} deletion marker{}",
        if count == 1 { "" } else { "s" }
    )
}

/// Do a confirmed backup. `Ok` is what to say of it, `None` when it was cancelled.
/// Blocks.
pub(super) fn run(
    engine: &Arc<Engine>,
    runtime: &tokio::runtime::Handle,
    id: u64,
    held: Held,
    cancel: CancellationToken,
    progress: &dyn Fn(f64),
) -> Result<Option<Vec<String>>, ErrorView> {
    let mut emit = |event: &ProgressEvent| {
        if let ProgressEvent::WorkProgress {
            files: Some(done),
            files_total: Some(total),
            ..
        } = event
        {
            progress((*done as f64 / (*total).max(1) as f64).min(1.0));
        }
    };
    let options = full::Options {
        dry_run: false,
        now: jiff::Timestamp::now(),
        cancel,
        max_bytes: Some(held.bytes.saturating_add(margin(held.bytes))),
    };
    let report = attempt(engine, runtime, id, options, &mut emit)?;
    if report.cancelled {
        return Ok(None);
    }
    let mut said = outcome(&report)?;
    if report.files != held.files {
        said.push(format!(
            "The card listed {}; the cloud held {}",
            files(held.files),
            report.files
        ));
    }
    Ok(Some(said))
}

/// What a run did, or why it didn't save everything.
fn outcome(report: &full::Report) -> Result<Vec<String>, ErrorView> {
    if report.is_empty() {
        return Ok(vec!["The cloud holds no save of this game now".to_string()]);
    }
    for file in &report.failed {
        tracing::warn!(
            "{}",
            errors::log_line(&format!("{}: {}", file.name, file.reason))
        );
    }
    let kept = report.dir.as_deref().map(folder).unwrap_or_default();
    let partly = format!(
        "{} of {} saved, in {kept}.",
        report.saved,
        files(report.files)
    );
    if let Some(error) = &report.error {
        let mut view = failed(error);
        view.message = format!("{} {partly}", view.message);
        return Err(view);
    }
    if !report.failed.is_empty() {
        return Err(ErrorView::failed(
            FAILED,
            format!(
                "{} could not be saved; gogo's log says which. {partly}",
                files(report.failed.len())
            ),
        ));
    }
    let got = if report.files == 0 {
        format!("{} noted", markers(report.deleted))
    } else {
        format!("{} downloaded", files(report.saved))
    };
    Ok(vec![got, format!("Backup in {kept}")])
}

impl Actions {
    pub(super) fn plan_backup(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        let id = match self.free_game(call) {
            Ok(id) => id,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        let runtime = self.runtime.clone();
        self.runtime.spawn(async move {
            let planned = async {
                built(&engine, id).await?;
                let title = installs.title(id).await;
                let (reading, handle) = (Arc::clone(&engine), runtime.clone());
                let report = runtime
                    .spawn_blocking(move || {
                        let dry = full::Options {
                            dry_run: true,
                            now: jiff::Timestamp::now(),
                            cancel: CancellationToken::new(),
                            max_bytes: None,
                        };
                        attempt(&reading, &handle, id, dry, &mut |_| {})
                    })
                    .await
                    .unwrap_or_else(|_| {
                        Err(ErrorView::failed("Can't be done now", "it stopped"))
                    })?;
                let (plan, facts) = card(&title, id, &report)?;
                let held = Held {
                    files: report.files,
                    bytes: report.bytes,
                };
                let said = format!("{} {} {}", report.files, report.bytes, report.deleted);
                Ok::<_, ErrorView>((title, plan, facts, said, held))
            }
            .await;
            if reply.is_abandoned() {
                return;
            }
            match planned {
                Ok((title, plan, facts, said, held)) => reply.send_checked(Ok(Planned {
                    plan,
                    facts,
                    inputs: snapshots::digest(&said),
                    handle: PlanHandle::new(Agreed::Backup { title, held }),
                })),
                Err(e) => reply.send_checked(Err(e)),
            }
        });
    }
}
