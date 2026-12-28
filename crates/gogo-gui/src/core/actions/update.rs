//! `game.update`: `gogo linux-app update` from the app (design 21 §11g). Planning
//! reads GOG and writes nothing; the job downloads, which can be stopped, then lays
//! the files, which can't.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gogo::engine::events::ProgressEvent;
use gogo::gog::content::Lane;
use gogo::gog::depot::{self, DepotError, DepotEvent};
use gogo::gog::lay::Direction;
use gogo::gog::materialize::Reflink;
use gogo::linuxapp::dlc::{self, AddError, Game};
use gogo::linuxapp::game;
use gogo::linuxapp::rollback;
use gogo::linuxapp::snapshots::auto_skipped;
use gogo::linuxapp::update::{self, HalfLaid, Refusal, RefusalKind, UpdateOutcome, UpdatePlan};
use gogo::linuxapp::update_fetch::{PrepareError, Prepared};
use gogo_contract::PlanFacts;
use gogo_gui_model::{ErrorView, JobState, JobStatus, Plan, PlanStep, Step, StepKind, StepState};
use tokio_util::sync::CancellationToken;

use super::super::engine::Engine;
use super::super::errors;
use super::super::install::UpdateRun;
use super::super::meter::{self, Counted};
use super::counted;

pub(super) const ACTIONS: &[&str] = &[
    "game.update",
    "updates.apply_all",
    "game.update_finish",
    "game.update_undo",
];

/// Progress is reported at most this often (design 25 §3).
const PACE: Duration = Duration::from_millis(100);

const CANT: &str = "Can't update";

/// A confirmed update.
pub(super) struct Update {
    pub plan: Box<UpdatePlan>,
    pub title: String,
}

/// What planning one game's update came to.
pub(super) enum Computed {
    UpToDate,
    Card {
        agreed: Box<Update>,
        plan: Box<Plan>,
        facts: PlanFacts,
        inputs: u64,
    },
}

fn usage(title: &str, message: impl Into<String>) -> ErrorView {
    ErrorView::usage(title, message)
}

fn again(message: &str) -> ErrorView {
    usage("Set the game up again", message)
}

/// Core's refusal in the app's words: its own name commands and folders.
pub(super) fn refusal(r: &Refusal) -> ErrorView {
    tracing::info!("{CANT}: {}", errors::log_line(&r.message));
    const KEEPS: &str = "Setting it up again updates it and keeps the prefix. Saves in the \
                          game's own folder stay with the old files.";
    let rebuild = |why: &str| again(&format!("{why} {KEEPS}"));
    match r.kind {
        RefusalKind::InstallerLane => usage(
            "Not updated in place",
            "This game was set up from GOG's offline installer. Download the new \
             installers, then set the game up again. It starts without your saves, which \
             stay with the old files.",
        ),
        RefusalKind::UnknownInstalledBuild => rebuild("The installed build isn't recorded."),
        RefusalKind::DlcPending => usage(
            "A DLC download stopped part way",
            "Finish or abandon it on the game's DLC tab before updating the game.",
        ),
        RefusalKind::OtherUpdatePending => usage(
            "Another update stopped part way",
            "Press Update to continue it first.",
        ),
        RefusalKind::RemovingChanged => rebuild("The game's DLC changed since the update stopped."),
        RefusalKind::NoManifest => rebuild("GOG no longer describes the installed build."),
        RefusalKind::Generation1 => rebuild("This build is too old to update in place."),
        RefusalKind::OtherInstallDir => rebuild("The new build installs into another folder."),
        RefusalKind::Language => usage(CANT, "The new build lacks the game's language."),
        RefusalKind::DlcUnlisted => usage(
            CANT,
            "The new build drops an installed DLC and its files couldn't be listed. Try \
             again.",
        ),
        RefusalKind::NoCache => rebuild("The downloaded game files it updates from are gone."),
        RefusalKind::BadManifest => rebuild("The new build can't be laid over this one."),
        RefusalKind::UnknownBuild => usage(CANT, "GOG lists no such build."),
        RefusalKind::PendingTargetUnlisted => {
            rebuild("GOG no longer lists the build a stopped update was getting.")
        }
        RefusalKind::NoBuild => usage(CANT, "GOG lists no public build of this game."),
    }
}

fn unreached(e: &dyn std::fmt::Display) -> ErrorView {
    tracing::warn!("{CANT}: {}", errors::log_line(&e.to_string()));
    ErrorView::new(
        "Network",
        "Updates could not be checked",
        "GOG could not be reached. Try again.",
        "",
        "5",
    )
}

/// The built game `id`, with nothing running and no rollback stopped. Blocks.
fn at_rest(id: u64) -> Result<Game, ErrorView> {
    let gogid = id.to_string();
    let cache = depot::default_cache_dir();
    let game = dlc::load_game(&gogid, cache.as_deref()).map_err(|e| {
        tracing::warn!("{CANT}: {}", errors::logged(&e));
        usage(CANT, "The game's files could not be read.")
    })?;
    if rollback::pending(&gogid) {
        return Err(usage(
            "A rollback stopped part way",
            "Finish it from the game's snapshots first.",
        ));
    }
    if let Err(e) = game::refuse_running(&gogid, &game.dirs.root, &game.dirs.prefix) {
        tracing::info!("{CANT}: {}", errors::logged(&e));
        return Err(usage("The game is running", "Quit it, then try again."));
    }
    Ok(game)
}

/// The built game `id` as an update may start on it. Blocks.
fn ready(id: u64) -> Result<Game, ErrorView> {
    let game = at_rest(id)?;
    if game.content.lane == Lane::Installer {
        return Err(refusal(&update::installer_refusal(&game.gogid)));
    }
    if dlc::journal_exists(&game.dirs.root) {
        // Only an update's can be finished or undone from the app.
        return Err(match update::half_laid(&game) {
            Ok(Some(_)) => usage(
                "An update stopped part way",
                "Finish or undo it before updating the game.",
            ),
            _ => dlc_stopped(),
        });
    }
    Ok(game)
}

const STAY: &str = "The prefix, saves and settings stay";

/// One game's card among [`combined`].
pub(super) struct One {
    pub id: u64,
    pub agreed: Box<Update>,
    pub plan: Box<Plan>,
    pub facts: PlanFacts,
    pub inputs: u64,
}

/// The one card of `updates.apply_all`: every game's lines under its title, and
/// what is left out. A game that loses DLC or downgrades makes it all destructive.
pub(super) fn combined(
    games: Vec<One>,
    skipped: &[String],
    unchecked: usize,
) -> (Vec<(u64, Box<Update>)>, Plan, PlanFacts, u64) {
    let mut h = DefaultHasher::new();
    (skipped, unchecked).hash(&mut h);
    let count = games.len();
    let mut all = Plan {
        verb: "Update all".to_string(),
        title: format!("Update {count} game{}?", if count == 1 { "" } else { "s" }),
        // No one title to type: a destructive batch asks for a hold.
        subject: String::new(),
        steps: Vec::new(),
        download: Some(0),
        disk_delta: None,
        free: None,
        warnings: Vec::new(),
        reversible: true,
    };
    let mut facts = PlanFacts::changes();
    let mut agreed = Vec::new();
    for game in games {
        let title = word(&game.agreed.title);
        all.steps.push(step(StepKind::Info, title.clone()));
        all.steps
            .extend(game.plan.steps.into_iter().filter(|s| s.text != STAY));
        let warnings = game.plan.warnings.into_iter();
        all.warnings
            .extend(warnings.map(|w| format!("{title}: {w}")));
        all.download = all
            .download
            .map(|sum| sum.saturating_add(game.plan.download.unwrap_or(0)));
        all.reversible &= game.plan.reversible;
        facts.removes_dlc |= game.facts.removes_dlc;
        facts.downgrades |= game.facts.downgrades;
        (game.id, game.inputs).hash(&mut h);
        agreed.push((game.id, game.agreed));
    }
    all.steps.push(step(StepKind::Info, STAY));
    all.warnings.extend_from_slice(skipped);
    if unchecked > 0 {
        let (games, were) = if unchecked == 1 {
            ("game", "was")
        } else {
            ("games", "were")
        };
        let are = if unchecked == 1 { "is" } else { "are" };
        all.warnings.push(format!(
            "{unchecked} {games} {were} never checked and {are} not included."
        ));
    }
    (agreed, all, facts, h.finish())
}

/// A confirmed finish or undo of a half-laid update.
pub(super) struct Settle {
    pub way: Direction,
    agreed: HalfLaid,
}

fn dlc_stopped() -> ErrorView {
    usage(
        "A DLC change stopped part way",
        "It isn't an update: finish or abandon it on the game's DLC tab.",
    )
}

/// The half-laid update of `id`, which must be there.
fn stopped(id: u64) -> Result<(Game, HalfLaid), ErrorView> {
    let game = at_rest(id)?;
    let unread = |e: &AddError| {
        tracing::warn!("{CANT}: {}", errors::log_line(&e.to_string()));
        usage(CANT, "The stopped update's record could not be read.")
    };
    match update::half_laid(&game).map_err(|e| unread(&e))? {
        Some(half) => Ok((game, half)),
        None if dlc::journal_exists(&game.dirs.root) => Err(dlc_stopped()),
        None => Err(usage(
            "No update to settle",
            "No update of this game stopped part way.",
        )),
    }
}

/// The card of finishing or undoing the stopped update of `id`. Blocks.
pub(super) fn plan_settle(
    id: u64,
    title: &str,
    way: Direction,
) -> Result<(Settle, Plan, PlanFacts, u64), ErrorView> {
    let (game, half) = stopped(id)?;
    let finish = way == Direction::Forward;
    if !half.can_finish && !half.can_undo {
        return Err(usage(
            "It can't be finished or undone",
            "Restore a snapshot of the game, or set it up again.",
        ));
    }
    if finish && !half.can_finish {
        return Err(usage(
            "It can only be undone",
            "Files the update needs are gone.",
        ));
    }
    if !finish && !half.can_undo {
        return Err(usage(
            "It can only be finished",
            "The new build is already recorded.",
        ));
    }
    let to = word(&half.to.label());
    let mut steps = vec![step(
        StepKind::Info,
        format!("An update to {to} stopped while it laid its files"),
    )];
    let mut warnings = Vec::new();
    if finish {
        steps.push(step(
            StepKind::Replace,
            "The files still to be put in place are laid",
        ));
        if !half.removing.is_empty() {
            let removed = names(half.removing.iter().map(String::as_str));
            steps.push(step(StepKind::Delete, format!("DLC: {removed}")));
        }
    } else {
        steps.push(step(
            StepKind::Replace,
            "The old files are put back, new ones are removed",
        ));
        warnings.push(
            "Afterwards the game can't be updated in place: set it up again to update.".to_string(),
        );
    }
    let verb = if finish { "Finish" } else { "Undo" };
    let plan = Plan {
        verb: verb.to_string(),
        title: format!("{verb} the update of {}?", word(title)),
        subject: title.to_string(),
        steps,
        download: None,
        disk_delta: None,
        free: None,
        warnings,
        reversible: false,
    };
    let mut h = DefaultHasher::new();
    (
        &half.from,
        &half.to.build_id,
        &half.removing,
        half.can_finish,
        half.can_undo,
        &game.dirs.game,
        finish,
    )
        .hash(&mut h);
    let facts = PlanFacts {
        removes_dlc: finish && !half.removing.is_empty(),
        ..PlanFacts::changes()
    };
    Ok((Settle { way, agreed: half }, plan, facts, h.finish()))
}

/// Do the agreed finish or undo. Blocks.
pub(super) fn run_settle(id: u64, agreed: &Settle) -> Ended {
    let (mut game, _) = match stopped(id) {
        Ok(found) => found,
        Err(e) => return Ended::Failed(e),
    };
    let done = update::settle_half_laid(
        &mut game,
        agreed.way,
        &agreed.agreed,
        Reflink::Try,
        &mut |event| {
            if let ProgressEvent::Warn { message } = event {
                tracing::info!("update: {}", errors::log_line(message));
            }
        },
    );
    let to = word(&agreed.agreed.to.label());
    match done {
        Ok(()) => Ended::Done(vec![match agreed.way {
            Direction::Forward => format!("Finished: now on {to}"),
            Direction::Back => "Undone: the game is as before".to_string(),
        }]),
        Err(e) => Ended::Failed(failure(&e)),
    }
}

/// Plan the update of `id`, to `build` when one is named. Reads GOG and writes
/// nothing in the game.
pub(super) async fn plan(
    engine: &Arc<Engine>,
    id: u64,
    title: String,
    build: Option<String>,
) -> Result<Computed, ErrorView> {
    engine.access_token().await.map_err(|_| {
        usage(
            "Sign in to update",
            "Updating reads the game's builds from GOG.",
        )
    })?;
    let Ok(Some(session)) = engine.session().await else {
        return Err(usage(
            "Sign in to update",
            "Updating reads the game's builds from GOG.",
        ));
    };
    let pipelines = engine.pipelines();
    tokio::task::spawn_blocking(move || {
        let game = ready(id)?;
        let prepared = pipelines.update_plan(session, &game, &title, build.as_deref());
        let mut plan = match prepared {
            Ok(Prepared::UpToDate(_)) => return Ok(Computed::UpToDate),
            Ok(Prepared::Update(plan)) => plan,
            Err(PrepareError::Refused(r)) => return Err(refusal(&r)),
            Err(PrepareError::Net(e)) => return Err(unreached(&e)),
        };
        let snapshots = pipelines.auto_snapshots();
        plan.autosnapshot =
            !plan.resume && matches!(auto_skipped(&game.gogid, &game.dirs, &snapshots), Ok(None));
        let card = card(&plan, &title);
        let facts = PlanFacts {
            removes_dlc: !plan.removing.is_empty(),
            downgrades: plan.downgrade,
            ..PlanFacts::changes()
        };
        let inputs = inputs(&plan);
        Ok(Computed::Card {
            agreed: Box::new(Update { plan, title }),
            plan: Box::new(card),
            facts,
            inputs,
        })
    })
    .await
    .unwrap_or_else(|_| Err(usage(CANT, "It stopped.")))
}

fn step(kind: StepKind, text: impl Into<String>) -> PlanStep {
    PlanStep {
        kind,
        text: text.into(),
        bytes: None,
    }
}

/// A version name or DLC title as a card's line may hold it.
fn word(text: &str) -> String {
    errors::clean(text)
}

fn names<'a>(titles: impl Iterator<Item = &'a str>) -> String {
    word(&titles.collect::<Vec<_>>().join(", "))
}

/// The card of `p`.
fn card(p: &UpdatePlan, title: &str) -> Plan {
    let (from, to) = (word(&p.from.label()), word(&p.to.label()));
    let mut steps = vec![step(
        StepKind::Info,
        match &p.to.branch {
            Some(branch) => format!("From {from} to {to}, on branch {}", word(branch)),
            None => format!("From {from} to {to}"),
        },
    )];
    let mut warnings = Vec::new();
    if p.resume {
        steps.push(step(StepKind::Info, "Continues a download that stopped"));
    } else if p.autosnapshot {
        steps.push(step(StepKind::Snapshot, "The game as it is, first"));
    } else {
        warnings.push(
            "No snapshot is taken first (they are off or unavailable), so the update \
             can't be undone."
                .to_string(),
        );
    }
    steps.push(PlanStep {
        kind: StepKind::Download,
        text: "Changed files only, at most".to_string(),
        bytes: Some(p.download_size),
    });
    steps.push(step(
        StepKind::Replace,
        "Changed and new files are put into the game",
    ));
    if p.dropped > 0 {
        steps.push(step(
            StepKind::Delete,
            format!("{} the new build drops", counted(p.dropped, "file")),
        ));
    }
    if !p.removing.is_empty() {
        let removed = names(p.removing.iter().map(|d| d.title.as_str()));
        steps.push(PlanStep {
            kind: StepKind::Delete,
            text: format!("DLC the new build lacks: {removed}"),
            bytes: Some(p.dlc_files.iter().filter_map(|e| e.size).sum()),
        });
        warnings.push(format!(
            "Saves made with {removed} may not load without it."
        ));
    }
    let keeping = p.keeping();
    if !keeping.is_empty() {
        let kept = names(keeping.iter().map(|d| d.title.as_str()));
        steps.push(step(StepKind::Info, format!("DLC kept: {kept}")));
    }
    steps.push(step(StepKind::Info, STAY));
    if p.downgrade {
        warnings.push(
            "This is, or may be, an older build: saves made by a newer version may not \
             load."
                .to_string(),
        );
    }
    // Core's notes quote the failure; the one that matters here is said plainly.
    if p.notes
        .iter()
        .any(|n| n.starts_with("couldn't list the files"))
    {
        warnings.push(
            "The files the new build drops couldn't all be listed; some may stay behind."
                .to_string(),
        );
    }
    for note in &p.notes {
        tracing::info!("update: {}", errors::log_line(note));
    }
    Plan {
        verb: "Update".to_string(),
        title: format!("Update {} to {to}?", word(title)),
        subject: title.to_string(),
        steps,
        download: Some(p.download_size),
        disk_delta: None,
        free: None,
        warnings,
        reversible: p.autosnapshot,
    }
}

/// A digest of everything the update would act on, shown or not.
fn inputs(p: &UpdatePlan) -> u64 {
    let mut h = DefaultHasher::new();
    for side in [&p.from, &p.to] {
        (&side.build_id, &side.version, &side.branch).hash(&mut h);
    }
    for dlcs in [&p.dlcs, &p.removing] {
        dlcs.len().hash(&mut h);
        for d in dlcs {
            (d.id, &d.title).hash(&mut h);
        }
    }
    for f in &p.dropped_paths {
        (&f.path, f.size, &f.md5).hash(&mut h);
    }
    for files in [&p.dlc_files, &p.dlc_restored] {
        files.len().hash(&mut h);
        for e in files {
            (&e.path, e.size, &e.md5).hash(&mut h);
        }
    }
    for paths in [&p.target_paths, &p.kept_dirs] {
        let mut sorted: Vec<&String> = paths.iter().collect();
        sorted.sort();
        sorted.hash(&mut h);
    }
    (&p.dlc_cache_paths, &p.from_tree).hash(&mut h);
    p.hash_manifest(&mut h);
    (
        p.download_size,
        p.disk_size,
        p.autosnapshot,
        p.resume,
        p.downgrade,
        &p.language,
        &p.game_dir,
        &p.cache_root,
        &p.tree_name,
        // That the listing failed, not how: an error's words differ every time.
        unlisted(p),
    )
        .hash(&mut h);
    h.finish()
}

/// Whether the files the new build drops couldn't all be listed.
fn unlisted(p: &UpdatePlan) -> bool {
    p.notes
        .iter()
        .any(|n| n.starts_with("couldn't list the files"))
}

/// A failed run in the app's words.
fn failure(e: &AddError) -> ErrorView {
    const TITLE: &str = "The game was not updated";
    let (class, message, code) = match e {
        AddError::Depot(DepotError::Space { .. }) => {
            ("Disk", "There isn't enough free space.", "6")
        }
        // The build or its DLC can't be taken: trying again gets the same.
        AddError::Depot(
            DepotError::Dlc(_)
            | DepotError::Language(_)
            | DepotError::Pick(_)
            | DepotError::Filter(_)
            | DepotError::NoBuilds(_)
            | DepotError::NoCacheDir,
        ) => (
            "Error",
            "This build can't be downloaded for the game. Set the game up again.",
            "7",
        ),
        AddError::Depot(DepotError::Io(_)) | AddError::Io(_) => {
            ("Disk", "A file could not be written.", "6")
        }
        AddError::Depot(DepotError::Library(_)) => (
            "Network",
            "The download failed. Press Update to continue it.",
            "5",
        ),
        AddError::Interrupted(..) => (
            "Error",
            "It stopped part way. Finish or undo it from the game's page.",
            "1",
        ),
        AddError::Changed(_) => (
            "Error",
            "The game changed since you agreed. Press Update again.",
            "1",
        ),
        AddError::Game(_) => (
            "Error",
            "gogo could not change the game's files. Its log says why.",
            "1",
        ),
    };
    match e {
        AddError::Game(e) => tracing::warn!("{TITLE}: {}", errors::logged(e)),
        other => tracing::warn!("{TITLE}: {}", errors::log_line(&other.to_string())),
    }
    ErrorView::new(class, TITLE, message, "", code)
}

/// The lines a finished update leaves on its job.
fn said(done: &UpdateOutcome) -> Vec<String> {
    let mut lines = vec![format!("Updated to {}", word(&done.to.label()))];
    if !done.dlcs_removed.is_empty() {
        let removed = names(done.dlcs_removed.iter().map(|d| d.title.as_str()));
        lines.push(format!("DLC removed: {removed}"));
    }
    for warning in &done.warnings {
        tracing::warn!("update: {}", errors::log_line(warning));
    }
    if done
        .warnings
        .iter()
        .any(|w| w.contains("launch file still starts"))
    {
        lines.push("The game starts another program now: set it up again.".to_string());
    } else if !done.warnings.is_empty() {
        lines.push("Finished with warnings: gogo's log has them".to_string());
    }
    lines
}

/// How a run ended.
pub(super) enum Ended {
    /// Stopped before any file was laid.
    Cancelled,
    Done(Vec<String>),
    Failed(ErrorView),
}

/// Run the agreed update of `id`. `report` gets how far it is, and from when it
/// can no longer be stopped. Blocks; off the runtime's workers.
pub(super) fn run(
    engine: &Engine,
    session: Arc<dyn gogo::auth::TokenProvider>,
    id: u64,
    agreed: &Update,
    limit: Option<u64>,
    cancel: &CancellationToken,
    report: &(dyn Fn(Option<f64>, bool, Counted) + Sync),
) -> Ended {
    let mut game = match ready(id) {
        Ok(game) => game,
        Err(e) => return Ended::Failed(e),
    };
    // A download that is already whole, whoever finished it, is only laid: core
    // fetches nothing then, so there is nothing to stop.
    let root = game.dirs.root.clone();
    let whole = move || update::read_download(&root).is_some_and(|r| r.fetched);
    let laid_already = whole();
    let laying = AtomicBool::new(laid_already);
    if laid_already {
        report(None, false, Counted::Nothing);
    }
    let last = Mutex::new(Instant::now());
    let paced = |done: u64, total: u64, counted: Counted| {
        let mut last = super::super::lock(&last);
        if last.elapsed() >= PACE {
            *last = Instant::now();
            let fraction = done as f64 / total as f64;
            report(Some(fraction), !laying.load(Ordering::Acquire), counted);
        }
    };
    let fetched = || {
        laying.store(true, Ordering::Release);
        report(Some(0.0), false, Counted::Nothing);
    };
    // The record says the download is whole before anything is laid, on every path.
    let stop = || cancel.is_cancelled() && !laying.load(Ordering::Acquire) && !whole();
    let done = engine.pipelines().update_run(UpdateRun {
        session,
        game: &mut game,
        plan: &agreed.plan,
        limit,
        cancel,
        stop: &stop,
        fetched: &fetched,
        progress: &mut |event| {
            if let DepotEvent::Downloading {
                downloaded,
                total_download,
                ..
            } = event
                && *total_download > 0
            {
                let counted = Counted::Measured {
                    done: *downloaded,
                    total: *total_download,
                };
                paced(*downloaded, *total_download, counted);
            }
        },
        emit: &mut |event| {
            if let ProgressEvent::GameFilesProgress { copied, total } = event
                && *total > 0
            {
                // At each tenth: too seldom for a rate.
                let counted = Counted::Unmeasured {
                    done: *copied,
                    total: *total,
                };
                paced(*copied, *total, counted);
            }
        },
    });
    match done {
        Ok(done) => Ended::Done(said(&done)),
        Err(_) if stop() => Ended::Cancelled,
        Err(e) => Ended::Failed(failure(&e)),
    }
}

/// Write how a run ended into its job's status.
pub(super) fn end(status: &mut JobStatus, ended: Ended) {
    status.stoppable = true;
    meter::ended(status, matches!(ended, Ended::Done(_)));
    match ended {
        Ended::Cancelled => status.state = JobState::Cancelled,
        Ended::Done(lines) => {
            status.state = JobState::Done;
            status.fraction = Some(1.0);
            status.steps = lines
                .into_iter()
                .map(|name| Step {
                    name,
                    state: StepState::Done,
                    took: None,
                })
                .collect();
        }
        Ended::Failed(error) => {
            status.state = JobState::Failed;
            status.error = Some(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ended_run_has_no_rate_and_a_done_one_all_its_bytes() {
        let running = || JobStatus {
            state: JobState::Running,
            bytes: Some(3),
            total: Some(12),
            rate: Some(5),
            eta: Some(2.0),
            ..JobStatus::queued(gogo_gui_model::JobKind::Update)
        };
        let mut done = running();
        end(&mut done, Ended::Done(Vec::new()));
        assert_eq!(
            (done.bytes, done.total, done.rate, done.eta),
            (Some(12), Some(12), None, None)
        );
        let mut stopped = running();
        end(&mut stopped, Ended::Cancelled);
        assert_eq!(
            (stopped.bytes, stopped.rate, stopped.eta),
            (Some(3), None, None)
        );
    }

    #[test]
    fn only_a_failed_download_says_to_press_update_again() {
        let said = |e: AddError| failure(&e).message;
        let library = AddError::Depot(DepotError::Library("lost".into()));
        assert!(said(library).contains("Press Update to continue"));
        let space = AddError::Depot(DepotError::Space {
            required: 2,
            free: 1,
        });
        assert!(said(space).contains("free space"));
        let filter = AddError::Depot(DepotError::Filter("/mnt/x".into()));
        let filter = said(filter);
        assert!(filter.contains("Set the game up again"), "{filter}");
        assert!(!filter.contains("/mnt"), "{filter}");
        let changed = AddError::Changed("10 changed".into());
        assert!(said(changed).contains("changed since you agreed"));
    }
}
