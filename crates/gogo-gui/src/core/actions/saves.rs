//! `saves.pull`, `saves.push` and `saves.sync` (design 22): the CLI's runs, planned as a dry run of it. The card names
//! every save that is replaced or deleted, on either side. On confirm it is planned
//! again, and the job holds the run to what the card showed: core's last look
//! ([`Decide::review`]) refuses anything else with nothing changed.

use crate::core::SendChecked;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::Arc;

use gogo::cloud::backup;
use gogo::cloud::error::CloudError;
use gogo::cloud::locations::{Game, Skipped};
use gogo::cloud::pull::{
    self, Choice, Confirm, Consent, Decide, FileResult, Host, LeftReason, LiveHost, Mode, Op,
    PullOptions, PullReport, Seen, State,
};
use gogo::cloud::record;
use gogo::cloud::status::{FilePlan, Plan as CloudPlan};
use gogo::engine::events::ProgressEvent;
use gogo::linuxapp::snapshots::{AutoOptions, Backends};
use gogo_contract::PlanFacts;
use gogo_gui_model::{
    Call, ConflictFile, ErrorView, Plan, PlanHandle, PlanReply, PlanStep, Planned, PromptAnswer,
    PromptSpec, Side, StepKind,
};

use super::super::engine::Engine;
use super::super::saves::{self as cloud, Setup};
use super::super::{errors, text};
use super::counted;
use super::{Actions, Agreed, built, snapshots};
use crate::dialog::size_words;

pub(super) const ACTIONS: &[&str] = &["saves.pull", "saves.push", "saves.sync"];

/// What the call and the user's answers ask of a run.
#[derive(Debug, Clone)]
pub(super) struct Asked {
    pub id: u64,
    pub mode: Mode,
    /// `prefer`: settles the conflicts it can without asking.
    prefer: Option<Choice>,
    /// `prefer=newer`: settled by the times.
    newer: bool,
    no_delete: bool,
    /// `cloud_saves.keep_backups` as planning read it.
    keep_backups: usize,
    /// The conflicts answered, by cloud name.
    answers: HashMap<String, Choice>,
}

/// One file of the run, as the card showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    name: String,
    op: Option<Op>,
    choice: Option<Choice>,
    state: State,
    seen: Seen,
}

fn rows(files: &[FileResult]) -> Vec<Row> {
    files
        .iter()
        .map(|f| Row {
            name: f.name.clone(),
            op: f.op,
            choice: f.choice,
            state: f.state.clone(),
            seen: f.seen.clone(),
        })
        .collect()
}

/// A confirmed run.
pub(super) struct Run {
    pub asked: Asked,
    pub title: String,
    rows: Vec<Row>,
}

impl Run {
    /// What its job's failure is titled.
    pub(super) fn failure(&self) -> &'static str {
        failed_title(self.asked.mode)
    }
}

/// What planning comes to.
enum Computed {
    Card {
        run: Box<Run>,
        plan: Box<Plan>,
        facts: PlanFacts,
        inputs: u64,
    },
    /// Conflicts the user has to decide first.
    Ask(Vec<ConflictFile>),
}

/// The sides a mode lets `prefer` name, as the CLI's flags do.
fn prefer(mode: Mode, word: Option<&str>) -> Result<(Option<Choice>, bool), ErrorView> {
    match (mode, word) {
        (_, None) => Ok((None, false)),
        (Mode::Pull | Mode::Sync, Some("cloud")) => Ok((Some(Choice::Cloud), false)),
        (Mode::Push | Mode::Sync, Some("local")) => Ok((Some(Choice::Local), false)),
        (Mode::Sync, Some("newer")) => Ok((None, true)),
        _ => Err(ErrorView::usage(
            "This action can't run",
            "that side can't be preferred here",
        )),
    }
}

fn asked(
    call: &Call,
    id: u64,
    answers: &[PromptAnswer],
    keep_backups: usize,
) -> Result<Asked, ErrorView> {
    let mode = match call.name() {
        "saves.push" => Mode::Push,
        "saves.sync" => Mode::Sync,
        _ => Mode::Pull,
    };
    let (prefer, newer) = prefer(mode, call.text("prefer"))?;
    // Later answers are to later questions, about files not decided before.
    let answers = answers
        .iter()
        .filter_map(|a| match a {
            PromptAnswer::Sides(sides) => Some(sides),
            _ => None,
        })
        .flatten()
        .map(|(name, side)| {
            let choice = match side {
                Side::Local => Choice::Local,
                Side::Cloud => Choice::Cloud,
                Side::Both => Choice::Both,
                Side::Skip => Choice::Skip,
            };
            (name.clone(), choice)
        })
        .collect();
    Ok(Asked {
        id,
        mode,
        prefer,
        newer,
        no_delete: call.bool("no_delete").unwrap_or(false),
        keep_backups,
        answers,
    })
}

impl Asked {
    /// What this run does with the conflict over `name`, if that is settled.
    fn settled(&self, name: &str, choices: &[Choice]) -> Option<Choice> {
        self.prefer
            .filter(|c| choices.contains(c))
            .or_else(|| {
                self.answers
                    .get(name)
                    .copied()
                    .filter(|c| choices.contains(c))
            })
            // A conflict with nothing but "skip" to it is nothing to ask.
            .or_else(|| (choices == [Choice::Skip]).then_some(Choice::Skip))
    }

    fn options(&self, engine: &Engine, dry_run: bool) -> PullOptions {
        PullOptions {
            mode: self.mode,
            dry_run,
            no_delete: self.no_delete,
            // The model refuses a closed gate before this; core refuses it again.
            cloud_writes: engine.cloud().writes(),
            newer: self.newer,
            keep_backups: self.keep_backups,
            now: jiff::Timestamp::now(),
            stop_before_rename: None,
        }
    }
}

/// The dry run's answers: it settles what is settled and notes the rest.
struct Preview<'a> {
    asked: &'a Asked,
    open: Vec<ConflictFile>,
}

impl Decide for Preview<'_> {
    fn conflict(&mut self, file: &FilePlan, choices: &[Choice]) -> Choice {
        self.asked.settled(&file.name, choices).unwrap_or_else(|| {
            self.open.push(conflict(file, choices));
            Choice::Skip
        })
    }

    fn confirm(&mut self, _: &Consent) -> Confirm {
        Confirm::No
    }
}

/// A dry run takes no lock and no snapshot.
struct NoHost;

impl Host for NoHost {
    fn lock(&mut self) -> Result<(), CloudError> {
        Err(CloudError::Refused("a preview takes no lock".into()))
    }

    fn snapshot(&mut self) -> Result<Option<String>, CloudError> {
        Err(CloudError::Refused("a preview takes no snapshot".into()))
    }
}

/// The confirmed run's answers, held to what the card showed.
struct Agreement<'a> {
    run: &'a Run,
    changed: bool,
}

impl Decide for Agreement<'_> {
    fn conflict(&mut self, file: &FilePlan, choices: &[Choice]) -> Choice {
        self.run
            .asked
            .settled(&file.name, choices)
            .unwrap_or(Choice::Skip)
    }

    fn confirm(&mut self, _: &Consent) -> Confirm {
        Confirm::Yes
    }

    fn review(&mut self, _: &CloudPlan, files: &[FileResult]) -> bool {
        self.changed = rows(files) != self.run.rows;
        !self.changed
    }
}

/// A size to the byte, its digits grouped in threes.
fn exact_words(bytes: u64) -> String {
    let digits = bytes.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out + " bytes"
}

/// The two copies' sizes as they are shown: rounded, unless rounding would make two
/// copies read alike, then both to the byte.
fn size_pair(local: Option<u64>, cloud: Option<u64>) -> (String, String) {
    let words = |bytes: Option<u64>| bytes.map(size_words).unwrap_or_default();
    match (local, cloud) {
        (Some(l), Some(c)) if l >= 1000 && size_words(l) == size_words(c) => {
            (exact_words(l), exact_words(c))
        }
        _ => (words(local), words(cloud)),
    }
}

fn conflict(file: &FilePlan, choices: &[Choice]) -> ConflictFile {
    let (local_size, cloud_size) = size_pair(
        file.local.as_ref().map(|l| l.size),
        file.cloud
            .as_ref()
            .filter(|c| !c.tombstone)
            .map(|c| c.bytes),
    );
    let local = file.local.as_ref().map_or_else(
        || "no file".to_string(),
        |l| format!("{local_size}, changed {}", when(&l.mtime)),
    );
    let cloud = match &file.cloud {
        None => "no file".to_string(),
        Some(c) if c.tombstone => "deleted".to_string(),
        Some(c) => format!(
            "{cloud_size} stored, uploaded {}",
            c.last_modified.as_deref().map_or_else(|| "?".into(), when)
        ),
    };
    ConflictFile {
        id: file.name.clone(),
        name: shown(&file.name),
        local,
        cloud,
        choices: choices
            .iter()
            .map(|c| match c {
                Choice::Cloud => Side::Cloud,
                Choice::Local => Side::Local,
                Choice::Both => Side::Both,
                Choice::Skip => Side::Skip,
            })
            .collect(),
    }
}

/// Server text (a cloud name, a time) as a line on screen.
fn shown(name: &str) -> String {
    text::shown(name, errors::home().as_deref())
}

/// A time as the card writes it; the text as it came when it isn't one.
fn when(at: &str) -> String {
    // The listing writes its times in UTC without saying so.
    at.parse::<jiff::Timestamp>()
        .or_else(|_| format!("{at}Z").parse::<jiff::Timestamp>())
        .map(|t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|_| shown(at))
}

fn no_cloud_saves() -> ErrorView {
    ErrorView::usage(
        "This game has no cloud saves",
        "GOG keeps none for its build.",
    )
}

fn failed_title(mode: Mode) -> &'static str {
    match mode {
        Mode::Pull => "The saves were not pulled",
        Mode::Push => "The saves were not pushed",
        Mode::Sync => "The saves were not synced",
    }
}

fn at_rest(game: &Game) -> Result<(), ErrorView> {
    if gogo::linuxapp::rebuild::pending(&game.gogid) {
        return Err(ErrorView::usage(
            "A rebuild is running or stopped part way",
            "If none is running, set the game up again: that undoes it.",
        ));
    }
    gogo::linuxapp::game::refuse_running(&game.gogid, &game.root, &game.layout.prefix).map_err(
        |e| {
            tracing::warn!("{}", errors::logged(&e));
            ErrorView::usage("The game is running", "Quit it first.")
        },
    )
}

/// One run of `asked`'s game, dry or real.
async fn attempt(
    engine: &Arc<Engine>,
    asked: &Asked,
    found: &cloud::Found,
    options: &PullOptions,
    host: &mut dyn Host,
    decide: &mut dyn Decide,
) -> Result<PullReport, CloudError> {
    debug_assert_eq!(found.game.id().ok(), Some(asked.id));
    let session = cloud::session(engine).await?;
    let provider = engine.one_refresh(session.as_ref());
    let gog = engine.cloud();
    let auth = gog.auth(&provider)?;
    let storage = gog.storage()?;
    let report = pull::pull(
        &pull::Inputs {
            game: &found.game,
            client_id: &found.client_id,
            resolved: &found.resolved,
            source: found.source,
            auth: &auth,
            storage: &storage,
            record_dir: &record::default_dir(),
        },
        options,
        host,
        decide,
    )
    .await;
    drop(auth);
    engine.persist().await;
    report
}

/// Plan `asked` as a dry run of it. Blocks.
fn preview(
    engine: &Arc<Engine>,
    runtime: &tokio::runtime::Handle,
    asked: Asked,
    title: &str,
) -> Result<Computed, ErrorView> {
    let title_of_failure = failed_title(asked.mode);
    let failed = |e: CloudError| cloud::view(title_of_failure, &e);
    let body = async {
        let found = match cloud::find(engine, asked.id).await.map_err(failed)? {
            Setup::Off(_) => return Err(no_cloud_saves()),
            Setup::On(found) => found,
        };
        at_rest(&found.game)?;
        let mut decide = Preview {
            asked: &asked,
            open: Vec::new(),
        };
        let options = asked.options(engine, true);
        let report = attempt(engine, &asked, &found, &options, &mut NoHost, &mut decide)
            .await
            .map_err(failed)?;
        if !decide.open.is_empty() {
            return Ok(Computed::Ask(decide.open));
        }
        let (plan, facts) = card(title, &asked, &report);
        let rows = rows(&report.files);
        let mut hash = DefaultHasher::new();
        format!(
            "{rows:?} {:?} {} {} {} {}",
            asked.mode,
            asked.no_delete,
            report.plan.client_id_changed,
            report.plan.rolled_back,
            options.keep_backups,
        )
        .hash(&mut hash);
        Ok(Computed::Card {
            run: Box::new(Run {
                asked,
                title: title.to_string(),
                rows,
            }),
            plan: Box::new(plan),
            facts,
            inputs: hash.finish(),
        })
    };
    runtime.block_on(async {
        let out = body.await;
        // On every way out: the content system's calls refresh on their own.
        engine.persist().await;
        out
    })
}

/// What a file of the plan holds on each side, in the card's words.
struct Sides {
    local: String,
    cloud: String,
    /// The cloud has a file, not a deletion marker.
    live: bool,
    bytes: u64,
}

fn sides(file: Option<&FilePlan>) -> Sides {
    let local = file.and_then(|f| f.local.as_ref());
    let cloud = file.and_then(|f| f.cloud.as_ref()).filter(|c| !c.tombstone);
    let (local_size, cloud_size) = size_pair(local.map(|l| l.size), cloud.map(|c| c.bytes));
    Sides {
        local: local.map_or_else(
            || "no file".to_string(),
            |l| format!("{local_size}, {}", when(&l.mtime)),
        ),
        cloud: cloud.map_or_else(
            || "no file".to_string(),
            |c| {
                let at = c.last_modified.as_deref().map_or_else(|| "?".into(), when);
                format!("{cloud_size} stored, {at}")
            },
        ),
        live: cloud.is_some(),
        bytes: cloud.map_or(0, |c| c.bytes),
    }
}

fn step(kind: StepKind, text: impl Into<String>) -> PlanStep {
    PlanStep {
        kind,
        text: text.into(),
        bytes: None,
    }
}

fn files(count: usize) -> String {
    counted(count, "file")
}

/// The card of a dry run and what it says about the tier: a line for every save that
/// is replaced or deleted, the rest counted.
fn card(title: &str, asked: &Asked, report: &PullReport) -> (Plan, PlanFacts) {
    let by_name: HashMap<&str, &FilePlan> =
        report.plan.files().map(|f| (f.name.as_str(), f)).collect();
    let mut facts = PlanFacts::nothing_to_do();
    let (mut lost, mut downloads, mut uploads, mut records) = (Vec::new(), 0, 0, 0);
    let mut download_bytes = 0;
    let (mut kept_both, mut writes_cloud) = (false, false);
    let mut left: Vec<(&str, usize)> = Vec::new();
    let mut note = |why: &'static str| match left.iter_mut().find(|(w, _)| *w == why) {
        Some((_, n)) => *n += 1,
        None => left.push((why, 1)),
    };
    for file in &report.files {
        if let Some(why) = kept(file) {
            note(why);
        }
        let (State::Planned, Some(op)) = (&file.state, file.op) else {
            continue;
        };
        facts.changes = true;
        let name = shown(&file.name);
        let side = sides(by_name.get(file.name.as_str()).copied());
        let settled = match file.choice {
            Some(_) if asked.answers.contains_key(&file.name) => ", a conflict you settled",
            Some(_) => ", settled by the skin's choice",
            None => "",
        };
        writes_cloud |= matches!(op, Op::Upload | Op::DeleteCloud)
            || (op == Op::KeepBoth && asked.mode == Mode::Sync);
        match op {
            Op::Download => {
                downloads += 1;
                download_bytes += side.bytes;
            }
            Op::Upload if !side.live => uploads += 1,
            Op::Record | Op::Forget => records += 1,
            Op::Overwrite => {
                facts.overwrites_saves = true;
                download_bytes += side.bytes;
                lost.push(step(
                    StepKind::Replace,
                    format!(
                        "On this computer: {name} ({}), with the cloud's ({}){settled}",
                        side.local, side.cloud
                    ),
                ));
            }
            Op::KeepBoth => {
                // Nothing is lost, and core takes no snapshot for it.
                kept_both = true;
                download_bytes += side.bytes;
                lost.push(step(
                    StepKind::Info,
                    format!(
                        "Keep both: {name}: a copy of this computer's ({}) is kept under \
                         another name{}, and the cloud's ({}) takes its place",
                        side.local,
                        if asked.mode == Mode::Sync {
                            " and uploaded"
                        } else {
                            ""
                        },
                        side.cloud
                    ),
                ));
            }
            Op::DeleteLocal => {
                facts.overwrites_saves = true;
                lost.push(step(
                    StepKind::Delete,
                    format!("On this computer: {name} ({}){settled}", side.local),
                ));
            }
            Op::Upload => {
                facts.replaces_cloud_saves = true;
                lost.push(step(
                    StepKind::Replace,
                    format!(
                        "In the cloud: {name} ({}), with this computer's ({}){settled}",
                        side.cloud, side.local
                    ),
                ));
            }
            Op::DeleteCloud => {
                facts.replaces_cloud_saves = true;
                lost.push(step(
                    StepKind::Delete,
                    format!("In the cloud: {name} ({}){settled}", side.cloud),
                ));
            }
        }
    }

    let mut steps = Vec::new();
    if facts.overwrites_saves {
        steps.push(step(
            StepKind::Snapshot,
            "The game first, if it has automatic snapshots",
        ));
    }
    if facts.overwrites_saves || facts.replaces_cloud_saves || kept_both {
        let dir = backup::game_dir(&record::default_dir(), asked.id);
        let folder = errors::path(&dir.to_string_lossy());
        steps.push(step(
            StepKind::Info,
            format!("First keep a copy of everything replaced or deleted in {folder}"),
        ));
    }
    steps.append(&mut lost);
    if downloads > 0 {
        steps.push(step(
            StepKind::Download,
            format!("{} not on this computer yet", files(downloads)),
        ));
    }
    if uploads > 0 {
        steps.push(step(
            StepKind::Info,
            format!("{} not in the cloud yet, to upload", files(uploads)),
        ));
    }
    if records > 0 {
        steps.push(step(
            StepKind::Info,
            format!("{} recorded as the same on both sides", files(records)),
        ));
    }

    let mut warnings: Vec<String> = left
        .iter()
        .map(|(why, n)| format!("{why}: {}", files(*n)))
        .collect();
    if report.plan.rolled_back {
        warnings.push("The game was rolled back since the last sync".into());
    }
    if report.plan.client_id_changed {
        warnings.push(
            "The game's cloud client changed: this is a first sync, and the old record is \
             kept"
                .into(),
        );
    }
    warnings.extend(skipped_warning(&report.plan.skipped));

    let verb = match asked.mode {
        Mode::Pull => "Pull",
        Mode::Push => "Push",
        Mode::Sync => "Sync",
    };
    let plan = Plan {
        verb: verb.to_string(),
        title: format!("{verb} the saves"),
        subject: title.to_string(),
        steps,
        download: (download_bytes > 0).then_some(download_bytes),
        disk_delta: None,
        free: None,
        warnings,
        // Nothing in the app takes back what it writes to the cloud.
        reversible: !writes_cloud,
    };
    (plan, facts)
}

/// The card's warning for the save locations that can't be synced: how many, and where
/// they are named with their reasons. One line, so the card fits the smallest window.
pub(crate) fn skipped_warning(skipped: &[Skipped]) -> Option<String> {
    match skipped.len() {
        0 => None,
        1 => Some("1 save location can't be synced; the Cloud saves tab says why".into()),
        n => Some(format!(
            "{n} save locations can't be synced; the Cloud saves tab says why"
        )),
    }
}

/// Why a file the run leaves alone is left, for the card's warnings.
fn kept(file: &FileResult) -> Option<&'static str> {
    Some(match &file.state {
        State::Planned | State::Done | State::NotDone => return None,
        State::Left(LeftReason::Undecided) => "Skipped and left alone",
        State::Left(LeftReason::CaseClash) => "Left alone, two cloud names for one file",
        State::Left(LeftReason::LocationMissing) => "Left alone, the save folder is gone",
        State::Left(LeftReason::LocationEmptied) => "Left alone, the save folder is empty",
        State::Left(LeftReason::TooLarge) => "Left alone, too large for the cloud",
        State::Left(LeftReason::NoPrefix) => "Left alone, the game's folders aren't there",
        State::Left(LeftReason::ChangedSincePlan) => "Left alone, changed during the run",
        State::Left(LeftReason::PathRefused) => "Left alone, a link is in the way",
        State::ForPush => "To push, not done here",
        State::ForPull => "To pull, not done here",
        State::NotUploaded(pull::NotUploaded::NoDelete) => "Not deleted in the cloud",
        State::NotUploaded(pull::NotUploaded::EmptyFile) => "Not uploaded because it is empty",
        State::KeptLocal => "Kept as it is on this computer",
        State::Corrupt => "Left alone, damaged in the cloud",
        State::Unreadable => "Left alone, unreadable here",
    })
}

/// Do a confirmed run. `Ok` is what to say of it; `Err` why it failed, or what it
/// couldn't do. Blocks.
pub(super) fn run(
    engine: &Arc<Engine>,
    runtime: &tokio::runtime::Handle,
    agreed: &Run,
    backends: &Backends,
    keep_auto: usize,
    progress: &dyn Fn(f64),
) -> Result<Vec<String>, ErrorView> {
    let asked = &agreed.asked;
    let title = failed_title(asked.mode);
    let failed = |e: CloudError| cloud::view(title, &e);
    let body = async {
        let found = match cloud::find(engine, asked.id).await.map_err(failed)? {
            Setup::Off(_) => return Err(no_cloud_saves()),
            Setup::On(found) => found,
        };
        at_rest(&found.game)?;
        let auto = AutoOptions {
            skip: false,
            keep_auto,
            backends: backends.clone(),
        };
        // Each step counts its own files: the downloads, the backups, the uploads.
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
        let mut host = LiveHost::new(&found.game, auto, &mut emit);
        let mut decide = Agreement {
            run: agreed,
            changed: false,
        };
        let options = asked.options(engine, false);
        let report = attempt(engine, asked, &found, &options, &mut host, &mut decide).await;
        if decide.changed {
            return Err(ErrorView::usage(
                title,
                "The saves changed since you confirmed, so nothing was changed. Try again.",
            ));
        }
        outcome(title, &agreed.rows, &report.map_err(failed)?)
    };
    runtime.block_on(async {
        let out = body.await;
        // On every way out: the content system's calls refresh on their own.
        engine.persist().await;
        out
    })
}

/// What a run did, or why it didn't do all it should.
fn outcome(title: &str, agreed: &[Row], report: &PullReport) -> Result<Vec<String>, ErrorView> {
    let done = |ops: &[Op]| {
        report
            .files
            .iter()
            .filter(|f| f.state == State::Done && f.op.is_some_and(|op| ops.contains(&op)))
            .count()
    };
    let mut said: Vec<String> = [
        (
            done(&[Op::Download, Op::Overwrite, Op::KeepBoth]),
            "downloaded",
        ),
        (done(&[Op::DeleteLocal]), "deleted on this computer"),
        (done(&[Op::Upload]), "uploaded"),
        (done(&[Op::DeleteCloud]), "deleted in the cloud"),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(n, what)| format!("{} {what}", files(n)))
    .collect();
    let skipped = report
        .files
        .iter()
        .filter(|f| f.state == State::Left(LeftReason::Undecided))
        .count();
    if skipped > 0 {
        said.push(format!("{} skipped", files(skipped)));
    }
    if let Some(dir) = &report.backup_dir {
        said.push(format!("Copies kept in {}", snapshots::job_path(dir)));
    }
    // Only what differs from the card is a failure: what it said would be left
    // alone (a skip, a damaged or unreadable file) was agreed to.
    let agreed: HashMap<&str, &State> =
        agreed.iter().map(|r| (r.name.as_str(), &r.state)).collect();
    let missed = report
        .files
        .iter()
        .filter(|f| {
            matches!(
                f.state,
                State::Left(_) | State::Corrupt | State::Unreadable | State::NotDone
            ) && agreed.get(f.name.as_str()) != Some(&&f.state)
        })
        .count();
    if report.needs_consent || report.declined {
        return Err(ErrorView::failed(title, "Nothing was changed."));
    }
    if let Some(error) = &report.error {
        let mut view = cloud::view(title, error);
        view.message = format!(
            "{} {} done before it stopped.",
            view.message,
            files(
                report
                    .files
                    .iter()
                    .filter(|f| f.state == State::Done)
                    .count()
            )
        );
        return Err(view);
    }
    if missed > 0 {
        return Err(ErrorView::failed(
            title,
            format!(
                "Left as they are because they could not be done: {}. The rest was. Check \
                 the saves again.",
                files(missed)
            ),
        ));
    }
    Ok(said)
}

impl Actions {
    pub(super) fn plan_saves(
        self: &Arc<Self>,
        call: &Call,
        answer: Option<&PromptAnswer>,
        reply: PlanReply,
    ) {
        let answers: Vec<PromptAnswer> = answer
            .cloned()
            .into_iter()
            .chain(reply.answers().to_vec())
            .collect();
        let keep_backups = self.engine.config().cloud_saves.keep_backups;
        let asked = self
            .game(call)
            .and_then(|id| asked(call, id, &answers, keep_backups));
        let asked = match asked {
            Ok(asked) => asked,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        let runtime = self.runtime.clone();
        self.runtime.spawn(async move {
            let planned = async {
                let id = asked.id;
                built(&engine, id).await?;
                let title = installs.title(id).await;
                let handle = runtime.clone();
                runtime
                    .spawn_blocking(move || preview(&engine, &handle, asked, &title))
                    .await
                    .unwrap_or_else(|_| Err(ErrorView::failed("Can't be done now", "it stopped")))
            }
            .await;
            if reply.is_abandoned() {
                return;
            }
            match planned {
                Ok(Computed::Ask(files)) => reply.ask(PromptSpec::Conflicts { files }),
                Ok(Computed::Card {
                    run,
                    plan,
                    facts,
                    inputs,
                }) => reply.send_checked(Ok(Planned {
                    plan: *plan,
                    facts,
                    inputs,
                    handle: PlanHandle::new(Agreed::Saves(run)),
                })),
                Err(e) => reply.send_checked(Err(e)),
            }
        });
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    /// A time the server sends is its text: nothing of it that names a place is shown.
    #[test]
    fn a_time_that_isnt_one_is_shown_as_server_text() {
        assert_eq!(when("2024-02-11T03:49:21.000000"), "2024-02-11 03:49 UTC");
        for odd in ["https://example.com/a", "/etc/passwd"] {
            let said = when(odd);
            assert!(
                !said.contains("example.com") && !said.contains("passwd"),
                "{said}"
            );
        }
        assert!(!shown("saves/https://example.com/a").contains("example.com"));
    }

    #[test]
    fn sizes_that_would_read_alike_are_shown_to_the_byte() {
        let pair = |l, c| size_pair(Some(l), Some(c));
        assert_eq!(
            pair(1_234_567, 1_239_999),
            ("1,234,567 bytes".into(), "1,239,999 bytes".into())
        );
        assert_eq!(
            pair(1_234_567, 2_000_000),
            ("1.2 MB".into(), "2.0 MB".into())
        );
        assert_eq!(pair(12, 12), ("12 B".into(), "12 B".into()));
        assert_eq!(size_pair(Some(4096), None).0, "4.1 KB");
    }

    use gogo::cloud::locations::SkipReason;

    fn skipped(n: usize) -> Vec<Skipped> {
        (0..n)
            .map(|i| Skipped {
                name: format!("loc{i}"),
                location: format!("<?INSTALL?>/../loc{i}"),
                message: SkipReason::EscapesPrefix.to_string(),
                reason: SkipReason::EscapesPrefix,
            })
            .collect()
    }

    /// The card counts the skipped locations in one line and names none: the Cloud
    /// saves tab names them with their reasons.
    #[test]
    fn the_card_counts_the_skipped_locations_in_one_line() {
        assert_eq!(skipped_warning(&[]), None);
        assert_eq!(
            skipped_warning(&skipped(1)).as_deref(),
            Some("1 save location can't be synced; the Cloud saves tab says why")
        );
        for n in [2, 4, 30] {
            let all = skipped(n);
            let said = skipped_warning(&all).expect("a warning");
            assert_eq!(
                said,
                format!("{n} save locations can't be synced; the Cloud saves tab says why")
            );
            assert!(all.iter().all(|s| !said.contains(&s.name)), "{said}");
        }
    }

    /// GOG's name can't turn the app's sentence around in a skin: no direction
    /// embedding, override, isolate or mark, and no zero-width character is left.
    #[test]
    fn a_location_name_is_made_plain() {
        let odd = |c: char| {
            matches!(c,
                '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                | '\u{200b}'..='\u{200f}' | '\u{061c}' | '\u{2060}' | '\u{feff}')
        };
        for (name, plain) in [
            ("x\u{202e}cnys", "xcnys"),
            ("\u{2066}saves\u{2069}", "saves"),
            ("sa\u{200f}ves\u{200e}", "saves"),
            ("sa\u{200b}v\u{feff}es\u{2060}", "saves"),
            (
                "\u{202a}a\u{202b}b\u{202c}c\u{202d}d\u{2067}e\u{2068}f\u{061c}",
                "abcdef",
            ),
        ] {
            let got = cloud::location_name(name).expect("a name");
            assert!(!got.chars().any(odd), "{got:?}");
            assert_eq!(got, plain);
        }
    }

    /// An empty name, an address and a long name.
    #[test]
    fn a_location_name_that_is_empty_an_address_or_long() {
        assert_eq!(cloud::location_name(" \u{202e}\u{200b} "), None);
        assert_eq!(
            cloud::location_name("https://example.com/x").as_deref(),
            Some(text::HIDDEN)
        );
        let cut = cloud::location_name(&"n".repeat(500)).expect("a name");
        assert!(
            cut.chars().count() <= 61 && cut.ends_with('\u{2026}'),
            "{cut}"
        );
    }
}
