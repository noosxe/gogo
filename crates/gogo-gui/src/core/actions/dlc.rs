//! `dlc.add`, `dlc.remove`, `dlc.finish` and `dlc.abandon` over
//! `gogo::linuxapp::dlc_change` (design 19 §8.1). Planning reads GOG and writes
//! nothing; each confirmed change is a job. A download can be stopped and files being
//! changed can't; on the offline-installer lane a stop also takes effect between two
//! installers.
//!
//! Every word is the app's: core's own name commands and folders, so they go to the
//! log only.

use crate::core::SendChecked;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gogo::app::AppContext;
use gogo::auth::TokenProvider;
use gogo::engine::events::ProgressEvent;
use gogo::gog::content::Lane;
use gogo::gog::depot::{self, DepotError, DepotEvent};
use gogo::gog::dlc::DlcSelectError;
use gogo::gog::error::ApiError;
use gogo::gog::language;
use gogo::gog::lay::Direction;
use gogo::linuxapp::dlc::{self, AddError, CacheFate, Game};
use gogo::linuxapp::dlc_change::{
    self as dc, AbandonError, Change, InstallersError, Keep, Pending, PlanError, PlanOptions,
    Planned, Refusal, RunError, Stage, Wanted,
};
use gogo::linuxapp::dlc_remove::RestoreFrom;
use gogo::linuxapp::game;
use gogo::linuxapp::rollback;
use gogo_contract::{PlanFacts, Value};
use gogo_gui_model::{
    Call, ErrorView, JobKind, Plan, PlanHandle, PlanReply, PlanStep, PromptAnswer, PromptSpec,
    StepKind,
};
use tokio_util::sync::CancellationToken;

use super::super::download::Tokens;
use super::super::engine::Engine;
use super::super::install::{DlcAsk, DlcDepotRun, DlcInstallerRun};
use super::super::meter::Counted;
use super::super::{errors, lock};
use super::counted;
use super::update::Ended;
use super::{Actions, Agreed, built, refused};

pub(super) const ACTIONS: &[&str] = &["dlc.add", "dlc.remove", "dlc.finish", "dlc.abandon"];

/// Progress is reported at most this often (design 25 §3).
const PACE: Duration = Duration::from_millis(100);

const CANT: &str = "Can't change DLC";

const STAY: &str = "The prefix, saves and settings stay";

const CHANGED: &str = "The game changed since you agreed. Try again.";

const TRY_CACHE: &str = "Another download is writing into the download cache. Try again once it \
                         has finished.";

/// What a card was made over. A job that finds the game otherwise does nothing:
/// another process may have changed it while the job waited.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Seen {
    build_id: Option<String>,
    version: Option<String>,
    language: Option<String>,
    /// The game's folder.
    dir: PathBuf,
    installed: Vec<u64>,
    stopped: Option<(Change, Stage, Vec<u64>, bool)>,
}

impl Seen {
    fn of(game: &Game, pending: Option<&Pending>) -> Seen {
        Seen {
            build_id: game.content.build_id.clone(),
            version: game.content.version.clone(),
            language: game.content.language.clone(),
            dir: game.dirs.root.clone(),
            installed: game.installed(),
            stopped: pending.map(|p| (p.change, p.stage, p.ids(), p.complete)),
        }
    }
}

enum Work {
    /// Add, remove or finish, as planned.
    Run(Box<Planned>),
    Abandon,
}

/// A confirmed DLC change.
pub(super) struct Dlc {
    work: Work,
    pub title: String,
    change: Change,
    /// The DLC it is about, as lines say them.
    named: String,
    seen: Seen,
}

impl Dlc {
    pub(super) fn kind(&self) -> JobKind {
        match self.change {
            Change::Add => JobKind::DlcAdd,
            Change::Remove => JobKind::DlcRemove,
        }
    }

    /// What its failure is titled.
    pub(super) fn failure(&self) -> &'static str {
        match (&self.work, self.change) {
            (Work::Abandon, _) => "The stopped DLC change was not abandoned",
            (_, Change::Add) => "The DLC was not added",
            (_, Change::Remove) => "The DLC was not removed",
        }
    }

    /// Whether it downloads, itself or a runtime: it takes a download's slot then.
    pub(super) fn takes_slot(&self) -> bool {
        let Work::Run(planned) = &self.work else {
            return false;
        };
        match planned.as_ref() {
            Planned::DepotAdd(a) => !a.plan.downloading().is_empty(),
            Planned::DepotRemove(r) => r.plan.downloads(),
            Planned::InstallerAdd(_) => true,
            Planned::InstallerRemove(r) => r.runtime.proton || r.runtime.umu,
            _ => false,
        }
    }

    /// Whether it may put a runtime into the store: setup follows a depot change, and
    /// installers run on one.
    pub(super) fn provisions(&self) -> bool {
        matches!(&self.work, Work::Run(p) if !matches!(p.as_ref(), Planned::Clear { .. }))
    }

    /// Whether a stop can be taken once it runs.
    pub(super) fn stoppable_at_start(&self) -> bool {
        let Work::Run(planned) = &self.work else {
            return false;
        };
        match planned.as_ref() {
            Planned::DepotAdd(a) => !a.plan.downloading().is_empty(),
            Planned::DepotRemove(r) => r.plan.downloads(),
            Planned::InstallerAdd(_) => true,
            Planned::InstallerRemove(r) => r.plan.removing.iter().any(|d| d.uninstaller.is_some()),
            _ => false,
        }
    }
}

fn usage(title: &str, message: impl Into<String>) -> ErrorView {
    ErrorView::usage(title, message)
}

fn cant(message: impl Into<String>) -> ErrorView {
    usage(CANT, message)
}

fn sign_in() -> ErrorView {
    usage(
        "Sign in to change DLC",
        "Changing DLC reads the game's DLC from GOG.",
    )
}

/// A title as a card's line may hold it.
fn word(text: &str) -> String {
    errors::clean(text)
}

fn names(titles: impl IntoIterator<Item = String>) -> String {
    word(&titles.into_iter().collect::<Vec<_>>().join(", "))
}

fn pending_names(p: &Pending) -> String {
    names(
        p.dlcs
            .iter()
            .map(|d| d.title.clone().unwrap_or_else(|| format!("DLC {}", d.id))),
    )
}

/// The built game `id`, with nothing running and no rollback stopped. Blocks.
fn at_rest(id: u64) -> Result<Game, ErrorView> {
    let gogid = id.to_string();
    let cache = depot::default_cache_dir();
    let game = dlc::load_game(&gogid, cache.as_deref()).map_err(|e| {
        tracing::warn!("{CANT}: {}", errors::logged(&e));
        cant("The game's files could not be read.")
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

/// The DLC change of `game` that stopped. Blocks.
fn stopped(game: &Game) -> Result<Option<Pending>, ErrorView> {
    dc::pending(game).map_err(|e| unread(&e))
}

fn unread(e: &std::io::Error) -> ErrorView {
    tracing::warn!("{CANT}: {}", errors::log_line(&e.to_string()));
    if e.kind() == std::io::ErrorKind::InvalidData {
        cant("The record of the stopped change can't be read.")
    } else {
        cant("The game's files could not be read.")
    }
}

/// Core's refusal in the app's words.
fn refusal(r: &Refusal) -> ErrorView {
    tracing::info!("{CANT}: {}", errors::log_line(&r.to_string()));
    match r {
        Refusal::Pending(_) => usage(
            "A DLC change stopped part way",
            "Finish or abandon it on the game's DLC tab first.",
        ),
        Refusal::UpdatePending => usage(
            "An update stopped part way",
            "Finish, continue or undo it from the game's page first.",
        ),
        Refusal::NothingPending => usage(
            "Nothing to finish",
            "No DLC change of this game stopped part way.",
        ),
        Refusal::Selection(e) => cant(match e.as_ref() {
            DlcSelectError::Unowned { title, .. } => format!("You don't own {}.", word(title)),
            DlcSelectError::NotInBuild { title, .. } => format!(
                "{} isn't in the installed build. Update the game, or set it up again.",
                word(title)
            ),
            _ => "That isn't one of this game's DLC.".to_string(),
        }),
        Refusal::NoInstaller { title, .. } => {
            cant(format!("GOG has no Windows installer of {}.", word(title)))
        }
        Refusal::LanguageMismatch { .. } => cant("The game was installed in another language."),
        Refusal::VersionDiffers { installed, current } => cant(format!(
            "The installed game is version {}, and GOG's DLC installers are for {}. Set the \
             game up again from the newer installer.",
            word(installed),
            word(current)
        )),
        Refusal::BuildGone { .. } => {
            cant("GOG no longer serves the installed build. Set the game up again.")
        }
        Refusal::BuildUnknown => cant("The installed build isn't recorded. Set the game up again."),
        Refusal::Generation1 => {
            cant("This build is too old for this. Set the game up again with the DLC you want.")
        }
        Refusal::NoManifest { .. } => cant(
            "GOG no longer describes the installed build, so the DLC's files can't be told \
             apart. Set the game up again.",
        ),
        Refusal::CannotUninstall { detail } => {
            tracing::info!("{CANT}: {}", errors::log_line(detail));
            cant("The DLC has no uninstaller that can be used. Set the game up again without it.")
        }
        Refusal::NoUmuChoice => {
            cant("How Windows installers run hasn't been chosen yet. Run the game's set-up first.")
        }
    }
}

fn unreached() -> ErrorView {
    ErrorView::new(
        "Network",
        CANT,
        "GOG could not be reached. Try again.",
        "",
        "5",
    )
}

fn plan_failed(e: PlanError) -> ErrorView {
    match &e {
        PlanError::Refused(r) => return refusal(r),
        PlanError::Game(e) => tracing::warn!("{CANT}: {}", errors::logged(e)),
        other => tracing::warn!("{CANT}: {}", errors::log_line(&other.to_string())),
    }
    match e {
        PlanError::Auth(_) | PlanError::Api(ApiError::Unauthorized) => sign_in(),
        PlanError::Api(_) | PlanError::Depot(DepotError::Library(_)) => unreached(),
        PlanError::Depot(_) => cant("GOG's description of the build can't be used."),
        PlanError::Game(_) => cant("The game's files could not be read."),
        PlanError::Io(e) => unread(&e),
        PlanError::Refused(r) => refusal(&r),
    }
}

/// Why a stopped download can't be given up.
fn kept(keep: Keep) -> ErrorView {
    const TITLE: &str = "Can't be abandoned";
    usage(
        TITLE,
        match keep {
            Keep::CacheBusy => TRY_CACHE,
            Keep::FilesChanging => "It stopped while files were being changed: finish it instead.",
            Keep::CacheScratch | Keep::CacheChanged | Keep::UnknownSource => {
                "What it downloaded can't be told apart safely: finish it instead."
            }
        },
    )
}

fn step(kind: StepKind, text: impl Into<String>) -> PlanStep {
    PlanStep {
        kind,
        text: text.into(),
        bytes: None,
    }
}

fn sized(kind: StepKind, text: impl Into<String>, bytes: u64) -> PlanStep {
    PlanStep {
        kind,
        text: text.into(),
        bytes: Some(bytes),
    }
}

/// The lines of a card as they gather.
#[derive(Default)]
struct Lines {
    steps: Vec<PlanStep>,
    warnings: Vec<String>,
    download: Option<u64>,
    autosnapshot: bool,
}

impl Lines {
    fn push(&mut self, kind: StepKind, text: impl Into<String>) {
        self.steps.push(step(kind, text));
    }

    fn snapshot(&mut self, resume: bool, taken: bool) {
        self.autosnapshot = taken;
        if resume {
            self.push(StepKind::Info, "Continues a change that stopped");
        } else if taken {
            self.push(StepKind::Snapshot, "The game as it is, first");
        } else {
            self.warnings.push(
                "No snapshot is taken first (they are off or unavailable), so this can't be \
                 undone."
                    .to_string(),
            );
        }
    }

    fn download(&mut self, text: &str, bytes: u64) {
        self.download = Some(bytes);
        self.steps.push(sized(StepKind::Download, text, bytes));
    }

    fn saves(&mut self, names: &str) {
        self.warnings
            .push(format!("Saves made with {names} may not load without it."));
    }

    fn runtime(&mut self, needs: dc::RuntimeNeeds) {
        let what = match (needs.proton, needs.umu) {
            (true, true) => "Proton and umu",
            (true, false) => "Proton",
            (false, true) => "umu",
            (false, false) => return,
        };
        self.push(StepKind::Download, format!("{what}, first"));
    }
}

/// The change `planned` makes, the DLC it names and the card's lines.
fn lines(planned: &Planned) -> Option<(Change, String, Lines)> {
    let mut l = Lines::default();
    let (change, named) = match planned {
        Planned::DepotAdd(a) => {
            let p = &a.plan;
            let named = names(p.dlcs.iter().map(|d| d.title.clone()));
            l.push(StepKind::Info, format!("DLC: {named}"));
            l.snapshot(a.resume, a.autosnapshot);
            if p.download_size > 0 {
                l.download("The DLC's files, at most", p.download_size);
            } else {
                l.push(StepKind::Info, "Nothing needs downloading");
            }
            l.steps.push(sized(
                StepKind::Replace,
                "Its files are put into the game",
                p.disk_size,
            ));
            l.push(
                StepKind::Info,
                if matches!(p.depot_cache, CacheFate::Kept { .. }) {
                    "The DLC stays in the download cache"
                } else {
                    "The DLC isn't kept in the download cache"
                },
            );
            if !p.scripts.is_empty() {
                l.push(StepKind::Info, "GOG's install scripts of the DLC run");
            }
            l.push(
                StepKind::Info,
                "The game is set up again afterwards; Proton or umu are downloaded if missing",
            );
            if p.newer.is_some() {
                l.warnings.push(
                    "GOG has a newer build of the game; the DLC is added for the installed one."
                        .to_string(),
                );
            }
            (Change::Add, named)
        }
        Planned::DepotRemove(r) => {
            let p = &r.plan;
            let named = names(p.removing.iter().map(|d| d.title.clone()));
            l.push(StepKind::Info, format!("DLC: {named}"));
            l.snapshot(r.resume, p.autosnapshot);
            let fetched: u64 = p
                .restored
                .iter()
                .filter(|f| matches!(f.from, RestoreFrom::Download))
                .filter_map(|f| f.file.size)
                .sum();
            if p.downloads() {
                l.download("The versions without the DLC", fetched);
            }
            l.steps.push(sized(
                StepKind::Delete,
                format!("{} of the DLC", counted(p.removed.len(), "file")),
                p.removed_bytes,
            ));
            if !p.restored.is_empty() {
                l.steps.push(sized(
                    StepKind::Replace,
                    format!(
                        "{} the DLC changed, put back",
                        counted(p.restored.len(), "file")
                    ),
                    p.restored_bytes,
                ));
            }
            if !p.cache_keeps.is_empty() {
                l.push(StepKind::Info, "It stays in the download cache");
            }
            l.push(StepKind::Info, STAY);
            l.saves(&named);
            (Change::Remove, named)
        }
        Planned::InstallerAdd(a) => {
            let named = names(a.dlcs.iter().map(|d| d.title.clone()));
            l.push(StepKind::Info, format!("DLC: {named}"));
            l.snapshot(a.resume, a.autosnapshot);
            l.runtime(a.runtime);
            if a.download_size > 0 {
                l.download("The DLC installers", a.download_size);
            } else {
                l.push(StepKind::Info, "The installers are already downloaded");
            }
            l.push(
                StepKind::Info,
                format!("Installer language: {}", word(&a.language)),
            );
            l.push(
                StepKind::Replace,
                "GOG's installers run in the game's prefix",
            );
            if a.dlcs.iter().any(|d| d.resumed) {
                l.push(StepKind::Info, "Installers that ran before run again");
            }
            l.warnings
                .push("An installer can't be stopped midway.".to_string());
            if a.version_unchecked {
                l.warnings.push(
                    "gogo couldn't check that these installers fit the installed version."
                        .to_string(),
                );
            }
            (Change::Add, named)
        }
        Planned::InstallerRemove(r) => {
            let removing = &r.plan.removing;
            let named = names(removing.iter().map(|d| d.title.clone()));
            l.snapshot(r.resume, r.plan.autosnapshot);
            l.runtime(r.runtime);
            for d in removing {
                let title = word(&d.title);
                if d.uninstaller.is_some() {
                    l.push(StepKind::Delete, format!("Run the uninstaller of {title}"));
                } else {
                    l.push(
                        StepKind::Info,
                        format!("Only the record of {title} is dropped: its files are gone"),
                    );
                }
                if d.log_missing && d.uninstaller.is_some() {
                    l.warnings.push(format!(
                        "gogo can't tell which files {title} replaced, so some may stay changed."
                    ));
                }
            }
            l.push(StepKind::Info, STAY);
            if removing.iter().any(|d| d.uninstaller.is_some()) {
                l.warnings
                    .push("An uninstaller can't be stopped midway.".to_string());
            }
            l.saves(&named);
            (Change::Remove, named)
        }
        Planned::Recover { change, dlcs } => {
            let named = names(dlcs.iter().map(|d| d.title.clone()));
            l.push(
                StepKind::Info,
                format!("A change of {named} stopped while it changed files"),
            );
            l.push(StepKind::Replace, "The files still to be changed are laid");
            match change {
                Change::Add => l.push(
                    StepKind::Info,
                    "The game is set up again afterwards; Proton or umu are downloaded if missing",
                ),
                Change::Remove => l.saves(&named),
            }
            l.warnings
                .push("If files it needs are gone, the change is undone instead.".to_string());
            (*change, named)
        }
        Planned::Clear { change } => {
            l.push(
                StepKind::Info,
                "The change is recorded already; only its leftover record is dropped",
            );
            (*change, "the DLC".to_string())
        }
        Planned::Nothing(_) | Planned::NeedsLanguage { .. } => return None,
    };
    Some((change, named, l))
}

pub(super) enum Computed {
    Ask(PromptSpec),
    Card {
        agreed: Box<Dlc>,
        plan: Box<Plan>,
        facts: PlanFacts,
        inputs: u64,
    },
}

fn nothing(ask: &DlcAsk, change: Change) -> ErrorView {
    match (ask, change) {
        (DlcAsk::Finish, _) => refusal(&Refusal::NothingPending),
        (DlcAsk::Add(Wanted::All), _) => usage(
            "Nothing to add",
            "Every DLC you own for the installed build is installed.",
        ),
        (_, Change::Add) => usage("Nothing to add", "It is already installed."),
        (_, Change::Remove) => usage("Nothing to remove", "It isn't installed."),
    }
}

/// The installer languages to ask about, the suggested one first.
fn ordered(mut choices: Vec<String>, suggested: Option<String>) -> Vec<String> {
    if let Some(at) =
        suggested.and_then(|s| choices.iter().position(|c| language::same_language(c, &s)))
    {
        let first = choices.remove(at);
        choices.insert(0, first);
    }
    choices
}

/// Whether planning `ask` of `game` reads anything from GOG, which takes a sign-in.
/// Removing on the offline-installer lane, settling a lay and dropping a leftover
/// record read local files only. Blocks.
fn needs_gog(game: &Game, ask: &DlcAsk) -> Result<bool, ErrorView> {
    Ok(match ask {
        DlcAsk::Add(_) => true,
        DlcAsk::Remove(_) => game.content.lane == Lane::Depot,
        DlcAsk::Finish => stopped(game)?.is_some_and(|p| match p.stage {
            Stage::Laying => false,
            Stage::Downloading => !p.complete,
            Stage::Installers => p.change == Change::Add,
        }),
    })
}

/// The card of the change `ask` of the game `id`, or the question before it. Blocks.
fn plan_change(
    engine: &Arc<Engine>,
    session: Option<Arc<dyn TokenProvider>>,
    ctx: &Arc<AppContext>,
    id: u64,
    title: &str,
    ask: &DlcAsk,
    answers: &[PromptAnswer],
) -> Result<Computed, ErrorView> {
    let game = at_rest(id)?;
    let session = match session {
        Some(session) => session,
        None if needs_gog(&game, ask)? => return Err(sign_in()),
        // Nothing asks GOG: a provider that has no session either.
        None => Arc::new(Tokens(Arc::clone(engine))),
    };
    let pipelines = engine.pipelines();
    let mut opts = PlanOptions {
        snapshots: pipelines.auto_snapshots(),
        cache_base: depot::default_cache_dir(),
        language: None,
    };
    let make = |opts: &PlanOptions| {
        pipelines
            .dlc_plan(Arc::clone(&session), ctx, &game, ask, opts)
            .map_err(plan_failed)
    };
    let mut planned = make(&opts)?;
    if let Planned::NeedsLanguage { choices, suggested } = planned {
        let options = ordered(choices, suggested);
        if options.is_empty() {
            return Err(cant("GOG lists no installer language for this game."));
        }
        let answered = answers.iter().find_map(|a| match a {
            PromptAnswer::Choice(i) => options.get(*i),
            _ => None,
        });
        let Some(language) = answered else {
            return Ok(Computed::Ask(PromptSpec::Choice {
                label: "The game's language isn't recorded. Which language was it installed \
                        in?"
                .to_string(),
                options: options.iter().map(|o| word(o)).collect(),
            }));
        };
        opts.language = Some(language.clone());
        planned = make(&opts)?;
    }
    if let Planned::Nothing(change) = planned {
        return Err(nothing(ask, change));
    }
    let seen = Seen::of(&game, stopped(&game)?.as_ref());
    let Some((change, named, l)) = lines(&planned) else {
        return Err(cant("It could not be planned."));
    };
    let mut h = DefaultHasher::new();
    (planned.digest(), &seen, &opts.language).hash(&mut h);
    let finish = matches!(ask, DlcAsk::Finish);
    let game_title = word(title);
    let (verb, heading) = match (finish, change) {
        (true, Change::Add) => ("Finish", format!("Finish adding to {game_title}?")),
        (true, Change::Remove) => ("Finish", format!("Finish removing from {game_title}?")),
        (false, Change::Add) => ("Add", format!("Add {named} to {game_title}?")),
        (false, Change::Remove) => ("Remove", format!("Remove {named} from {game_title}?")),
    };
    let plan = Plan {
        verb: verb.to_string(),
        title: heading,
        subject: title.to_string(),
        steps: l.steps,
        download: l.download,
        disk_delta: None,
        free: None,
        warnings: l.warnings,
        reversible: l.autosnapshot,
    };
    Ok(Computed::Card {
        facts: PlanFacts {
            removes_dlc: change == Change::Remove,
            ..PlanFacts::changes()
        },
        inputs: h.finish(),
        plan: Box::new(plan),
        agreed: Box::new(Dlc {
            work: Work::Run(Box::new(planned)),
            title: title.to_string(),
            change,
            named,
            seen,
        }),
    })
}

/// The card of giving up the stopped change of the game `id`. Blocks.
fn plan_abandon(id: u64, title: &str) -> Result<Computed, ErrorView> {
    let game = at_rest(id)?;
    let Some(p) = stopped(&game)? else {
        return Err(usage(
            "Nothing to abandon",
            "No DLC change of this game stopped part way.",
        ));
    };
    if let Some(keep) = p.keep {
        return Err(kept(keep));
    }
    let named = pending_names(&p);
    let mut l = Lines::default();
    match (p.stage, p.change) {
        (Stage::Installers, change) => {
            l.push(
                StepKind::Delete,
                format!("gogo gives up the stopped change of {named}"),
            );
            l.warnings.push(
                match change {
                    Change::Add => {
                        "Files the installers already wrote stay, and the game may be half \
                         installed."
                    }
                    Change::Remove => {
                        "What the uninstallers already removed stays removed, and the game may \
                         be half installed."
                    }
                }
                .to_string(),
            );
            l.warnings.push(
                "Roll back to the snapshot taken before it, if there is one, to undo that."
                    .to_string(),
            );
        }
        _ if p.complete => l.push(
            StepKind::Delete,
            "Only the leftover record of the change is dropped",
        ),
        _ => {
            l.push(
                StepKind::Delete,
                format!("What was partly downloaded for {named} is deleted"),
            );
            l.push(StepKind::Info, "The game's own files stay as they are");
        }
    }
    let seen = Seen::of(&game, Some(&p));
    let mut h = DefaultHasher::new();
    (&seen, p.keep.is_none()).hash(&mut h);
    let what = match p.change {
        Change::Add => "adding to",
        Change::Remove => "removing from",
    };
    Ok(Computed::Card {
        facts: PlanFacts::changes(),
        inputs: h.finish(),
        plan: Box::new(Plan {
            verb: "Abandon".to_string(),
            title: format!("Abandon {what} {}?", word(title)),
            subject: title.to_string(),
            steps: l.steps,
            download: None,
            disk_delta: None,
            free: None,
            warnings: l.warnings,
            reversible: false,
        }),
        agreed: Box::new(Dlc {
            work: Work::Abandon,
            title: title.to_string(),
            change: p.change,
            named,
            seen,
        }),
    })
}

/// What `call` asks to plan; `None` for `dlc.abandon`.
fn asked(call: &Call) -> Result<Option<DlcAsk>, ErrorView> {
    let ids = |v: Option<&Value>| match v {
        Some(Value::List(ids)) => ids
            .iter()
            .map(|id| id.as_str()?.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()
            .filter(|ids| !ids.is_empty())
            .ok_or_else(|| refused("the DLC is unknown")),
        _ => Err(refused("no DLC was named")),
    };
    Ok(match call.name() {
        "dlc.add" => Some(DlcAsk::Add(if call.text("dlc") == Some("all") {
            Wanted::All
        } else {
            Wanted::Ids(ids(call.arg("dlc"))?)
        })),
        "dlc.remove" => Some(DlcAsk::Remove(ids(call.arg("dlc"))?)),
        "dlc.finish" => Some(DlcAsk::Finish),
        _ => None,
    })
}

/// The signed-in session, with its token fresh.
async fn session(engine: &Engine) -> Option<Arc<dyn TokenProvider>> {
    engine.access_token().await.ok()?;
    engine.session().await.ok().flatten()
}

/// Read the record of downloads again, as a download job does before it runs. A
/// run is agreed already, so one that can't be read keeps the records held.
fn reload(ctx: &AppContext) {
    match gogo::state::State::load() {
        Ok(state) => *ctx.state.lock().expect("state lock") = state,
        Err(_) => tracing::warn!("the record of downloads could not be read again"),
    }
}

impl Actions {
    pub(super) fn plan_dlc(
        self: &Arc<Self>,
        call: &Call,
        answer: Option<&PromptAnswer>,
        reply: PlanReply,
    ) {
        let planned = self.game(call).and_then(|id| Ok((id, asked(call)?)));
        let (id, ask) = match planned {
            Ok(planned) => planned,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let answers: Vec<PromptAnswer> = answer
            .cloned()
            .into_iter()
            .chain(reply.answers().to_vec())
            .collect();
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let planned = this.dlc_card(id, ask, answers).await;
            this.engine.persist().await;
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
                }) => reply.send_checked(Ok(gogo_gui_model::Planned {
                    plan: *plan,
                    facts,
                    inputs,
                    handle: PlanHandle::new(Agreed::Dlc(agreed)),
                })),
                Err(e) => reply.send_checked(Err(e)),
            }
        });
    }

    async fn dlc_card(
        &self,
        id: u64,
        ask: Option<DlcAsk>,
        answers: Vec<PromptAnswer>,
    ) -> Result<Computed, ErrorView> {
        built(&self.engine, id).await?;
        let title = self.installs.title(id).await;
        let failed = |_| cant("It stopped.");
        let Some(ask) = ask else {
            return tokio::task::spawn_blocking(move || plan_abandon(id, &title))
                .await
                .map_err(failed)?;
        };
        // Not every change needs one: `plan_change` says.
        let session = session(&self.engine).await;
        let ctx = self.downloads.context().await?;
        let engine = Arc::clone(&self.engine);
        tokio::task::spawn_blocking(move || {
            super::super::download::reread(&ctx)?;
            plan_change(&engine, session, &ctx, id, &title, &ask, &answers)
        })
        .await
        .map_err(failed)?
    }

    /// What running `dlc` needs from the app: a session for a depot change, and the
    /// download context.
    pub(super) async fn dlc_needs(&self, dlc: &Dlc) -> Result<Needs, ErrorView> {
        let Work::Run(planned) = &dlc.work else {
            return Ok(Needs::default());
        };
        let depot = matches!(
            planned.as_ref(),
            Planned::DepotAdd(_) | Planned::DepotRemove(_)
        );
        let session = if depot {
            Some(session(&self.engine).await.ok_or_else(sign_in)?)
        } else {
            None
        };
        Ok(Needs {
            session,
            ctx: Some(self.downloads.context().await?),
        })
    }
}

/// What running a change needs from the app.
#[derive(Default)]
pub(super) struct Needs {
    session: Option<Arc<dyn TokenProvider>>,
    ctx: Option<Arc<AppContext>>,
}

/// What a running change reports: how far it is, and whether it can be stopped.
pub(super) struct Report {
    pub fraction: Option<f64>,
    pub stoppable: bool,
    /// The bytes of the step under way.
    pub counted: Counted,
}

/// Paces the progress of one run.
struct Paced<'a> {
    report: &'a (dyn Fn(Report) + Send + Sync),
    last: Mutex<Instant>,
}

impl Paced<'_> {
    fn at(&self, fraction: f64, stoppable: bool, counted: Counted) {
        let mut last = lock(&self.last);
        if last.elapsed() >= PACE {
            *last = Instant::now();
            (self.report)(Report {
                fraction: Some(fraction.min(1.0)),
                stoppable,
                counted,
            });
        }
    }

    /// Said at once: what can be stopped changed.
    fn now(&self, fraction: Option<f64>, stoppable: bool) {
        (self.report)(Report {
            fraction,
            stoppable,
            counted: Counted::Nothing,
        });
    }
}

/// One confirmed change to run.
pub(super) struct Run<'a> {
    pub engine: &'a Engine,
    pub id: u64,
    pub dlc: &'a Dlc,
    /// Bytes a second, for a depot download.
    pub limit: Option<u64>,
    pub cancel: &'a CancellationToken,
    pub report: &'a (dyn Fn(Report) + Send + Sync),
}

impl Run<'_> {
    /// Do the agreed change. Blocks; off the runtime's workers.
    pub(super) fn go(&self, needs: Needs) -> Ended {
        let Needs { session, ctx } = needs;
        let found = at_rest(self.id).and_then(|game| {
            let seen = Seen::of(&game, stopped(&game)?.as_ref());
            if seen == self.dlc.seen {
                Ok(game)
            } else {
                Err(usage(self.dlc.failure(), CHANGED))
            }
        });
        let mut game = match found {
            Ok(game) => game,
            Err(e) => return Ended::Failed(e),
        };
        let planned = match &self.dlc.work {
            Work::Abandon => return self.abandon(&mut game),
            Work::Run(planned) => planned.as_ref(),
        };
        let paced = Paced {
            report: self.report,
            last: Mutex::new(Instant::now()),
        };
        let warned = Mutex::new(Vec::<String>::new());
        let done = match (planned, ctx.as_ref()) {
            (Planned::DepotAdd(_) | Planned::DepotRemove(_), Some(ctx)) => {
                let Some(session) = session else {
                    return Ended::Failed(sign_in());
                };
                self.depot(session, ctx, &mut game, planned, &paced, &warned)
            }
            (Planned::InstallerAdd(add), Some(ctx)) => {
                self.installer_add(ctx, &mut game, add, &paced, &warned)
            }
            (Planned::InstallerRemove(remove), _) => {
                self.installers(&mut game, &paced, &warned, |pipelines, run| {
                    pipelines.dlc_installer_remove(remove, run)
                })
            }
            (Planned::Recover { .. }, _) => {
                let mut emit = |event: &ProgressEvent| hear(&warned, event);
                match self.engine.pipelines().dlc_recover(&mut game, &mut emit) {
                    Ok(Some(Direction::Back)) => {
                        return Ended::Done(vec![
                            "Undone instead: files the change needed are gone".to_string(),
                        ]);
                    }
                    Ok(_) => Ok(Vec::new()),
                    Err(e) => Err(Ended::Failed(self.failed(&e))),
                }
            }
            (Planned::Clear { .. }, _) => match dc::finish_clear(&mut game) {
                Ok(()) => return Ended::Done(vec!["The leftover record is dropped".to_string()]),
                Err(e) => Err(Ended::Failed(self.not_abandoned(&e))),
            },
            _ => Err(Ended::Failed(ErrorView::failed(
                self.dlc.failure(),
                "it has no plan",
            ))),
        };
        match done {
            Ok(mut warnings) => {
                warnings.append(&mut lock(&warned));
                Ended::Done(self.said(&warnings))
            }
            Err(ended) => ended,
        }
    }

    fn depot(
        &self,
        session: Arc<dyn TokenProvider>,
        ctx: &Arc<AppContext>,
        game: &mut Game,
        planned: &Planned,
        paced: &Paced<'_>,
        warned: &Mutex<Vec<String>>,
    ) -> Result<Vec<String>, Ended> {
        // From here files are changed, and nothing is stopped.
        let laying = AtomicBool::new(!self.dlc.stoppable_at_start());
        let lay = || {
            if !laying.swap(true, Ordering::AcqRel) {
                paced.now(None, false);
            }
        };
        let done = self.engine.pipelines().dlc_depot_run(DlcDepotRun {
            session,
            ctx,
            game,
            planned,
            limit: self.limit,
            cancel: self.cancel,
            fetched: &lay,
            progress: &mut |event| {
                if let DepotEvent::Downloading {
                    downloaded,
                    total_download,
                    ..
                } = event
                    && *total_download > 0
                {
                    paced.at(
                        *downloaded as f64 / *total_download as f64,
                        !laying.load(Ordering::Acquire),
                        Counted::Measured {
                            done: *downloaded,
                            total: *total_download,
                        },
                    );
                }
            },
            emit: &mut |event| {
                hear(warned, event);
                match event {
                    // A download that was whole already is only laid.
                    ProgressEvent::GameFilesStarted { .. } => lay(),
                    ProgressEvent::GameFilesProgress { copied, total } if *total > 0 => {
                        // At each tenth: too seldom for a rate.
                        let counted = Counted::Unmeasured {
                            done: *copied,
                            total: *total,
                        };
                        paced.at(*copied as f64 / *total as f64, false, counted);
                    }
                    _ => {}
                }
            },
        });
        done.map_err(|e| {
            if self.cancel.is_cancelled() && !laying.load(Ordering::Acquire) {
                return Ended::Cancelled;
            }
            Ended::Failed(match e {
                RunError::Refused(r) => refusal(&r),
                RunError::Change(e) => self.failed(&e),
                RunError::Depot(e) => self.failed(&AddError::Depot(e)),
            })
        })
    }

    fn installer_add(
        &self,
        ctx: &Arc<AppContext>,
        game: &mut Game,
        add: &dc::InstallerAdd,
        paced: &Paced<'_>,
        warned: &Mutex<Vec<String>>,
    ) -> Result<Vec<String>, Ended> {
        reload(ctx);
        let scope = ctx.job();
        let download = scope.cancel_token();
        let stop = self.cancel.clone();
        let linked = download.clone();
        // The job's cancel reaches the download.
        let link = tokio::runtime::Handle::current().spawn(async move {
            stop.cancelled().await;
            linked.cancel();
        });
        if self.cancel.is_cancelled() {
            download.cancel();
        }
        let mut files: HashMap<_, u64> = HashMap::new();
        let mut progress = |event: &ProgressEvent| {
            match event {
                ProgressEvent::FileStart { id, done_bytes, .. } => {
                    files.insert(*id, *done_bytes);
                }
                ProgressEvent::ChunkDone { id, file_bytes, .. } => {
                    files.insert(*id, *file_bytes);
                }
                ProgressEvent::Warn { message } => {
                    tracing::info!("dlc: {}", errors::log_line(message));
                }
                _ => return,
            }
            if add.download_size > 0 {
                let done: u64 = files.values().sum();
                let counted = Counted::Measured {
                    done,
                    total: add.download_size,
                };
                paced.at(done as f64 / add.download_size as f64, true, counted);
            }
        };
        let got = self
            .engine
            .pipelines()
            .dlc_installers(ctx, &scope, add, &mut progress);
        link.abort();
        let installers = match got {
            _ if self.cancel.is_cancelled() => return Err(Ended::Cancelled),
            Ok(installers) => installers,
            Err(InstallersError::Cancelled) => return Err(Ended::Cancelled),
            Err(e) => return Err(Ended::Failed(self.not_downloaded(&e))),
        };
        paced.now(None, true);
        self.installers(game, paced, warned, |pipelines, run| {
            pipelines.dlc_installer_add(add, installers, run)
        })
    }

    /// Run installers or uninstallers, which a stop only comes between.
    fn installers(
        &self,
        game: &mut Game,
        paced: &Paced<'_>,
        warned: &Mutex<Vec<String>>,
        run: impl FnOnce(
            &dyn super::super::install::Pipelines,
            DlcInstallerRun<'_>,
        ) -> Result<Vec<String>, AddError>,
    ) -> Result<Vec<String>, Ended> {
        let pipelines = self.engine.pipelines();
        let done = run(
            pipelines.as_ref(),
            DlcInstallerRun {
                game,
                stop: &|| self.cancel.is_cancelled(),
                starting: &mut |after| paced.now(None, after > 0),
                emit: &mut |event| hear(warned, event),
            },
        );
        done.map_err(|e| match e {
            AddError::Interrupted(..) if self.cancel.is_cancelled() => Ended::Cancelled,
            e => Ended::Failed(self.failed(&e)),
        })
    }

    fn abandon(&self, game: &mut Game) -> Ended {
        match dc::abandon(game) {
            Ok(Some(_)) => Ended::Done(vec![format!(
                "Abandoned the stopped change of {}",
                self.dlc.named
            )]),
            Ok(None) => Ended::Done(vec!["Nothing was left to abandon".to_string()]),
            Err(e) => Ended::Failed(self.not_abandoned(&e)),
        }
    }

    fn not_abandoned(&self, e: &AbandonError) -> ErrorView {
        let title = self.dlc.failure();
        match e {
            AbandonError::Game(e) => tracing::warn!("{title}: {}", errors::logged(e)),
            other => tracing::warn!("{title}: {}", errors::log_line(&other.to_string())),
        }
        match e {
            AbandonError::Kept(keep) => {
                let why = kept(*keep);
                ErrorView::usage(title, why.message)
            }
            AbandonError::Game(_) => ErrorView::failed(
                title,
                "gogo could not change the game's files. Its log says why.",
            ),
            AbandonError::Io(_) => {
                ErrorView::new("Disk", title, "A file could not be deleted.", "", "6")
            }
        }
    }

    fn not_downloaded(&self, e: &InstallersError) -> ErrorView {
        let title = self.dlc.failure();
        tracing::warn!("{title}: {}", errors::log_line(&e.to_string()));
        let (class, message, code) = match e {
            InstallersError::Space => ("Disk", "There isn't enough free space.", "6"),
            InstallersError::Missing(_) => (
                "Error",
                "A DLC installer isn't among what was downloaded.",
                "1",
            ),
            InstallersError::Cancelled | InstallersError::Failed(_) => (
                "Network",
                "The installers could not be downloaded. Try again to continue.",
                "5",
            ),
        };
        ErrorView::new(class, title, message, "", code)
    }

    fn failed(&self, e: &AddError) -> ErrorView {
        let title = self.dlc.failure();
        match e {
            AddError::Game(e) => tracing::warn!("{title}: {}", errors::logged(e)),
            other => tracing::warn!("{title}: {}", errors::log_line(&other.to_string())),
        }
        let (class, message, code) = match e {
            AddError::Depot(DepotError::Space { .. }) => {
                ("Disk", "There isn't enough free space.", "6")
            }
            AddError::Depot(DepotError::Library(_)) => (
                "Network",
                "The download failed. The game's DLC tab can finish it.",
                "5",
            ),
            AddError::Depot(DepotError::Io(_)) | AddError::Io(_) => {
                ("Disk", "A file could not be written.", "6")
            }
            AddError::Depot(_) => (
                "Error",
                "GOG's description of the build can't be used.",
                "7",
            ),
            AddError::Interrupted(..) => (
                "Error",
                "It stopped part way. Finish or abandon it on the game's DLC tab.",
                "1",
            ),
            AddError::Changed(_) => ("Error", CHANGED, "1"),
            AddError::Game(_) => (
                "Error",
                "gogo could not change the game's files. Its log says why. The game's DLC tab \
                 shows whether a change is left to finish.",
                "1",
            ),
        };
        ErrorView::new(class, title, message, "", code)
    }

    /// The lines a finished change leaves on its job.
    fn said(&self, warnings: &[String]) -> Vec<String> {
        let named = &self.dlc.named;
        let mut lines = vec![match self.dlc.change {
            Change::Add => format!("Added {named}"),
            Change::Remove => format!("Removed {named}"),
        }];
        for warning in warnings {
            tracing::warn!("dlc: {}", errors::log_line(warning));
        }
        if warnings
            .iter()
            .any(|w| w.contains("setup (GOG's install scripts) failed"))
        {
            lines.push("GOG's install scripts did not run: set the game up again.".to_string());
        } else if !warnings.is_empty() {
            lines.push("Finished with warnings: gogo's log has them".to_string());
        }
        lines
    }
}

fn hear(warned: &Mutex<Vec<String>>, event: &ProgressEvent) {
    if let ProgressEvent::Warn { message } = event {
        lock(warned).push(message.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suggested_language_is_asked_first() {
        let choices = vec!["de".to_string(), "en".to_string(), "fr".to_string()];
        assert_eq!(
            ordered(choices.clone(), Some("en".into())),
            ["en", "de", "fr"]
        );
        assert_eq!(ordered(choices, None), ["de", "en", "fr"]);
    }
}
