//! `snapshot.create`, `delete`, `rollback` and `set_auto` (design 20 §8, 26 §4.7),
//! as the CLI runs them: gogo-core plans, refuses and locks. A plan writes nothing.

use std::hash::{DefaultHasher, Hash, Hasher};

use gogo::linuxapp::rollback::{self, RollbackOptions, RollbackPlan};
use gogo::linuxapp::snapshots::{self, Backends, Convert, ConvertProgress};
use gogo::macapp::MacAppError;
use gogo::snapshot::saves::BuildFiles;
use gogo_contract::{PlanFacts, Value};
use gogo_gui_model::{
    Call, ErrorView, Plan, PlanStep, PromptAnswer, PromptSpec, StepKind, Wording,
};

use super::super::{errors, text};
use super::refused;

pub(super) const ACTIONS: &[&str] = &[
    "snapshot.create",
    "snapshot.delete",
    "snapshot.rollback",
    "snapshot.set_auto",
];

/// A confirmed rollback.
pub(super) struct Rollback {
    n: u32,
    plan: RollbackPlan,
    options: RollbackOptions,
}

/// What a confirmed snapshot action does.
pub(super) enum Op {
    Rollback(Box<Rollback>),
    /// Finish a rollback that stopped part way.
    Settle,
    /// `convert`: the card said the game's folder is converted first.
    Create {
        label: Option<String>,
        convert: bool,
    },
    Delete(Vec<u32>),
    Auto {
        on: bool,
        convert: bool,
    },
    /// `game.remove`, and one game of `apps.prune_orphaned` (see [`super::remove`]).
    Remove {
        target: super::remove::Target,
        keep_override: bool,
    },
    /// `game.move` (see [`super::relocate`]).
    Move(Box<super::relocate::Move>),
    /// `game.update` (see [`super::update`]).
    Update(Box<super::update::Update>),
    /// `game.update_finish` and `game.update_undo`.
    SettleUpdate(Box<super::update::Settle>),
    /// A cloud-save run (see [`super::saves`]).
    Saves(Box<super::saves::Run>),
    /// A full copy of a game's cloud saves; it only reads.
    Backup(super::cloud_backup::Held),
    /// `dlc.add`, `dlc.remove`, `dlc.finish` and `dlc.abandon` (see [`super::dlc`]).
    Dlc(Box<super::dlc::Dlc>),
}

/// A planned snapshot action.
pub(super) struct Planned {
    pub op: Op,
    pub plan: Plan,
    pub facts: PlanFacts,
    pub inputs: u64,
}

/// `Backend::prompt_for` of `snapshot.create`.
pub(super) fn prompt() -> PromptSpec {
    PromptSpec::Text {
        wording: Wording {
            title: "New snapshot",
            yes: "Create",
        },
        label: "A label for the snapshot (optional)".to_string(),
        default: String::new(),
    }
}

/// Core's words as a job or its error may show them, which a skin reads: as the
/// sources have it, home is `~` and a folder outside it is not named.
pub(super) fn said(text: &str) -> String {
    text::prose(text, errors::home().as_deref())
}

/// A path as a job's line may show it, which a skin reads: home as `~`, and a folder
/// outside it not named.
pub(super) fn job_path(path: &std::path::Path) -> String {
    text::shown(&path.display().to_string(), errors::home().as_deref())
}

/// Core's line as a job's error, or a removal's or a move's job, may show it. One that
/// names a folder outside home is not shown at all ([`text::core_line`]).
pub(super) fn job_line(line: &str) -> String {
    text::core_line(
        line,
        errors::home().as_deref(),
        "Something about a folder outside your home: gogo's log has it",
    )
}

/// A refusal or failure of core's. One about a settings file would quote it, and is
/// said in the app's words.
pub(super) fn failed(title: &str, error: &MacAppError) -> ErrorView {
    tracing::warn!("{title}: {}", errors::logged(error));
    let message = match error {
        MacAppError::Compat { .. } => "A settings file for this game could not be used.".into(),
        other => job_line(&other.to_string()),
    };
    ErrorView::new("Error", title, message, "", "7")
}

const CANT_PLAN: &str = "Can't be done now";

pub(super) fn digest(parts: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

pub(super) fn step(kind: StepKind, text: impl Into<String>) -> PlanStep {
    PlanStep {
        kind,
        text: text.into(),
        bytes: None,
    }
}

const CANT_STOP: &str =
    "It can't be stopped once it starts, and the window stays open until it ends.";

/// The lines of a conversion, if one comes first.
fn conversion(convert: Option<Vec<String>>, steps: &mut Vec<PlanStep>) {
    if let Some(lines) = convert {
        steps.push(step(
            StepKind::Move,
            "The game's folder, to a btrfs subvolume first",
        ));
        steps.extend(
            lines
                .iter()
                .map(|l| step(StepKind::Info, errors::clean(l.trim()))),
        );
    }
}

/// The snapshot numbers of a `snapshot.delete`.
fn numbers(call: &Call) -> Result<Vec<u32>, ErrorView> {
    let Some(Value::List(list)) = call.arg("n") else {
        return Err(refused("no snapshot is named"));
    };
    let mut ns = list
        .iter()
        .map(|v| match v {
            Value::Num(n) => u32::try_from(*n as u64).ok(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| refused("there is no such snapshot"))?;
    ns.sort_unstable();
    ns.dedup();
    Ok(ns)
}

/// What the action would do. Blocks, and writes nothing.
pub(super) fn plan(
    gogid: &str,
    title: &str,
    backends: &Backends,
    call: &Call,
    answers: &[PromptAnswer],
) -> Result<Planned, ErrorView> {
    let title = errors::path(title);
    let core = |e| failed(CANT_PLAN, &e);
    let card = |verb: &str, question: String, steps, warnings, reversible| Plan {
        verb: verb.to_string(),
        title: question,
        subject: title.clone(),
        steps,
        warnings,
        reversible,
        ..Plan::default()
    };
    let (op, plan, facts) = match call.name() {
        "snapshot.create" => {
            let Some(PromptAnswer::Text(label)) = answers.last() else {
                return Err(refused("an answer fits no question"));
            };
            let label = Some(label.trim().to_string()).filter(|l| !l.is_empty());
            let planned =
                snapshots::plan_create(gogid, backends, label.as_deref()).map_err(core)?;
            let mut steps = Vec::new();
            conversion(planned.convert.as_ref().map(|c| c.lines()), &mut steps);
            steps.push(step(
                StepKind::Snapshot,
                format!("The game, labelled \"{}\"", errors::clean(&planned.label)),
            ));
            let plan = card(
                "Create",
                format!("Create a snapshot of {title}?"),
                steps,
                vec![CANT_STOP.to_string()],
                true,
            );
            let op = Op::Create {
                convert: planned.convert.is_some(),
                label,
            };
            (op, plan, PlanFacts::changes())
        }
        "snapshot.delete" => {
            let ns = numbers(call)?;
            let planned = snapshots::plan_delete(gogid, backends, &ns).map_err(core)?;
            if !planned.unknown.is_empty() || planned.snapshots.is_empty() {
                return Err(refused("there is no such snapshot"));
            }
            let steps = planned
                .lines()
                .iter()
                .map(|l| step(StepKind::Delete, errors::clean(l)))
                .collect();
            let question = errors::clean(&planned.question());
            let mut question: Vec<char> = question.chars().collect();
            if let Some(first) = question.first_mut() {
                *first = first.to_ascii_uppercase();
            }
            let plan = card(
                "Delete",
                format!("{} ({title})", question.into_iter().collect::<String>()),
                steps,
                vec![CANT_STOP.to_string()],
                false,
            );
            (Op::Delete(ns), plan, PlanFacts::changes())
        }
        _ => {
            let on = call.bool("on") == Some(true);
            let now = snapshots::auto(gogid, backends, 0).map_err(core)?.auto;
            // Turning it off is immediate; what is already so changes nothing.
            if !on || now {
                let op = Op::Auto { on, convert: false };
                (op, Plan::default(), PlanFacts::nothing_to_do())
            } else {
                let planned = snapshots::plan_auto(gogid, backends, on).map_err(core)?;
                let mut steps = Vec::new();
                conversion(planned.convert.as_ref().map(|c| c.lines()), &mut steps);
                steps.push(step(
                    StepKind::Info,
                    "Takes a snapshot before updates, DLC changes and rollbacks",
                ));
                let warnings = match planned.convert {
                    Some(_) => vec![CANT_STOP.to_string()],
                    None => Vec::new(),
                };
                let plan = card(
                    "Turn on",
                    format!("Turn autosnapshot on for {title}?"),
                    steps,
                    warnings,
                    true,
                );
                let op = Op::Auto {
                    on,
                    convert: planned.convert.is_some(),
                };
                (op, plan, PlanFacts::changes())
            }
        }
    };
    let said: Vec<&str> = plan.steps.iter().map(|s| s.text.as_str()).collect();
    let inputs = digest(&(&plan.title, &said));
    Ok(Planned {
        op,
        plan,
        facts,
        inputs,
    })
}

impl Op {
    /// Whether it is never taken up again: it removes or replaces data, and what it
    /// would do then is asked anew.
    pub(super) fn destructive(&self) -> bool {
        matches!(
            self,
            Op::Delete(_)
                | Op::Rollback(_)
                | Op::Settle
                | Op::Remove { .. }
                | Op::Move(_)
                | Op::Update(_)
                | Op::SettleUpdate(_)
                | Op::Saves(_)
                | Op::Dlc(_)
                // Not for what it does to data: what it would do later is asked anew.
                | Op::Backup(_)
        )
    }

    /// Whether it may put a runtime into the store.
    pub(super) fn provisions(&self) -> bool {
        match self {
            Op::Update(_) | Op::SettleUpdate(_) => true,
            Op::Dlc(agreed) => agreed.provisions(),
            _ => false,
        }
    }

    /// Whether it changes which games there are, or where, so everything is read again.
    pub(super) fn reshapes(&self) -> bool {
        matches!(
            self,
            Op::Remove { .. } | Op::Move(_) | Op::Update(_) | Op::SettleUpdate(_) | Op::Dlc(_)
        )
    }

    /// What its failure is titled.
    pub(super) fn failure(&self) -> &'static str {
        match self {
            Op::Rollback(_) => "The rollback did not finish",
            Op::Settle => "The interrupted rollback was not finished",
            Op::Create { .. } => "The snapshot was not taken",
            Op::Delete(_) => "The snapshot was not deleted",
            Op::Auto { .. } => "Autosnapshot was not changed",
            Op::Remove { .. } => "The game was not removed",
            Op::Move(_) => "The game was not moved",
            Op::Update(_) => "The game was not updated",
            Op::SettleUpdate(_) => "The stopped update was not settled",
            Op::Saves(run) => run.failure(),
            Op::Backup(_) => super::cloud_backup::FAILED,
            Op::Dlc(agreed) => agreed.failure(),
        }
    }

    /// Do it, as the CLI does: an interrupted change is settled first, and core
    /// takes its locks and checks its refusals again. Blocks.
    ///
    /// What it says is what the user should still know: where saves went.
    pub(super) fn run(
        &self,
        gogid: &str,
        backends: &Backends,
        keep_auto: usize,
        progress: &dyn Fn(f64),
    ) -> Result<Vec<String>, MacAppError> {
        // Run by the job itself, which signs in and holds it to the card.
        if matches!(self, Op::Saves(_) | Op::Backup(_) | Op::Dlc(_)) {
            return Ok(Vec::new());
        }
        // Core settles what it must, once it knows the game is where it was.
        if let Op::Remove {
            target,
            keep_override,
        } = self
        {
            return super::remove::run(target, *keep_override, backends);
        }
        let mut lines: Vec<String> = rollback::settle_pending(gogid, backends)?
            .iter()
            .map(|line| said(line))
            .collect();
        for line in &lines {
            tracing::info!("{}", errors::log_line(line));
        }
        let copied = |p: ConvertProgress| match p {
            ConvertProgress::Copying { done, total } if total > 0 => {
                progress(done as f64 / total as f64 / 2.0)
            }
            ConvertProgress::Verifying { done, total } if total > 0 => {
                progress(0.5 + done as f64 / total as f64 / 2.0)
            }
            _ => {}
        };
        let conv = Convert {
            progress: &copied,
            ..Convert::default()
        };
        // A conversion the card didn't show is not agreed: core refuses it.
        let agreed = |convert: bool| convert.then_some(&conv);
        match self {
            Op::Settle => return Ok(lines),
            // A move and an update are run by their jobs, which can stop them.
            Op::Remove { .. }
            | Op::Move(_)
            | Op::Update(_)
            | Op::SettleUpdate(_)
            | Op::Saves(_)
            | Op::Backup(_)
            | Op::Dlc(_) => {}
            Op::Rollback(agreed) => {
                let Rollback { n, plan, options } = agreed.as_ref();
                let done = rollback::rollback(gogid, backends, *n, plan, options)?;
                for warning in &done.warnings {
                    tracing::warn!("{}", errors::log_line(warning));
                }
                lines.extend(done.recovered.iter().map(|l| said(l)));
                lines.push(said(&done.last_line()));
                return Ok(lines);
            }
            Op::Create { label, convert } => {
                snapshots::create_with(gogid, backends, label.as_deref(), agreed(*convert))?;
            }
            Op::Delete(ns) => {
                snapshots::delete(gogid, backends, ns)?;
            }
            Op::Auto { on, convert } => {
                snapshots::set_auto_with(gogid, backends, *on, keep_auto, agreed(*convert))?;
            }
        }
        Ok(Vec::new())
    }
}

/// How long a folder time stays with the rollback card that named it.
const PIN_FOR: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The time part of the folder a rollback copies newer saves to, kept per game for the
/// card that named it. A plan is made again when the name is typed, and the card is
/// shown again if it differs: a time taken afresh each plan would differ whenever the
/// clock ticked in between. Only the clock is pinned: what the plan says of the
/// snapshot and the saves is read again, so a real change still shows a new card. A
/// folder that exists by the time it runs is never used (core picks another name).
#[derive(Default)]
pub(super) struct Pins(
    std::sync::Mutex<std::collections::HashMap<u64, Pin>>,
    /// The last token handed out: never reused, so a dropped guard can't clear a later pin.
    std::sync::atomic::AtomicU64,
);

/// The snapshot and the saves choice a rollback card was asked for.
type Asked = (Option<u64>, Option<bool>);

struct Pin {
    stamp: String,
    asked: Asked,
    /// When the pin is forgotten: [`PIN_FOR`] after its last plan, or [`GRACE`] after a
    /// plan was dropped, whichever is sooner.
    expires: std::time::Instant,
    /// Which plan of the card last used the pin: see [`PinGuard`].
    token: u64,
}

/// Held by the rollback card's plan. The card is planned again when its name is typed,
/// and the plan it replaces is dropped just before the new one is made, so a drop does
/// not forget the time at once: the pin only has [`GRACE`] left, which the new plan
/// renews. A cancelled card's time is then gone within [`GRACE`], not [`PIN_FOR`]. A
/// plan that was answered ends it at once ([`PinGuard::clear`]). The guard carries the
/// token its own plan got, so a plan that has been replaced leaves the pin alone.
pub(super) struct PinGuard {
    pins: std::sync::Arc<Pins>,
    id: u64,
    token: u64,
}

/// How long a dropped plan leaves its time for the plan that replaces it.
const GRACE: std::time::Duration = std::time::Duration::from_secs(5);

impl PinGuard {
    /// The card was answered: forget its time now.
    pub(super) fn clear(self) {
        let mut pins = self.pins.0.lock().unwrap_or_else(|e| e.into_inner());
        if pins.get(&self.id).is_some_and(|p| p.token == self.token) {
            pins.remove(&self.id);
        }
    }
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        self.pins
            .release_at(self.id, self.token, std::time::Instant::now());
    }
}

impl Pins {
    /// The time for this plan of `call`'s rollback of game `id`: the one pinned for
    /// the same ask, else a new one, which is pinned; and the guard of this plan.
    pub(super) fn stamp(self: &std::sync::Arc<Self>, id: u64, call: &Call) -> (String, PinGuard) {
        let asked = (
            match call.arg("n") {
                Some(Value::Num(n)) => Some(*n as u64),
                _ => None,
            },
            call.bool("drop_saves"),
        );
        let (stamp, token) = self.pin_at(id, asked, std::time::Instant::now());
        let guard = PinGuard {
            pins: std::sync::Arc::clone(self),
            id,
            token,
        };
        (stamp, guard)
    }

    /// The plan holding `token` was dropped: the pin has only [`GRACE`] left.
    fn release_at(&self, id: u64, token: u64, now: std::time::Instant) {
        let mut pins = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pin) = pins.get_mut(&id).filter(|p| p.token == token) {
            pin.expires = pin.expires.min(now + GRACE);
        }
    }

    /// Whether no time is pinned: an interrupted rollback names no folder, so it pins none.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn is_empty(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// The pinned time and the token of this plan.
    fn pin_at(&self, id: u64, asked: Asked, now: std::time::Instant) -> (String, u64) {
        let mut pins = self.0.lock().unwrap_or_else(|e| e.into_inner());
        pins.retain(|_, p| p.expires > now);
        let token = self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let expires = now + PIN_FOR;
        if let Some(pin) = pins.get_mut(&id).filter(|p| p.asked == asked) {
            pin.token = token;
            pin.expires = expires;
            return (pin.stamp.clone(), token);
        }
        let stamp = rollback::new_stamp();
        pins.insert(
            id,
            Pin {
                stamp: stamp.clone(),
                asked,
                expires,
                token,
            },
        );
        (stamp, token)
    }
}

/// What tells a confirmed rollback from another: the snapshot, whether the saves
/// are dropped, and what the card says. `stamp` names the folder the saves would
/// be copied to. The time is pinned for a card, but the name is `<time>-N` when
/// the folder is taken by the next plan, so the name is masked: only what the
/// plan says of the snapshot and the saves tells one rollback from another.
fn rollback_inputs(asked: (u32, bool), plan: &Plan, stamp: Option<&str>) -> u64 {
    let still = |text: &String| match stamp {
        Some(stamp) => text.replace(stamp, "<now>"),
        None => text.clone(),
    };
    let steps: Vec<String> = plan.steps.iter().map(|s| still(&s.text)).collect();
    let warnings: Vec<String> = plan.warnings.iter().map(still).collect();
    digest(&(asked, &plan.title, &steps, &warnings))
}

/// The card of a rollback, or of finishing one that stopped. Blocks, and writes
/// nothing. `build_files` is the list fetched for a game whose cache lacks its
/// build.
pub(super) fn plan_rollback(
    gogid: &str,
    title: &str,
    backends: &Backends,
    call: &Call,
    keep_auto: usize,
    build_files: Option<BuildFiles>,
    stamp: impl FnOnce() -> Option<String>,
) -> Result<Planned, ErrorView> {
    let title = errors::path(title);
    let card = |verb: &str, question: String, steps, warnings| Plan {
        verb: verb.to_string(),
        title: question,
        subject: title.clone(),
        steps,
        warnings,
        reversible: true,
        ..Plan::default()
    };
    let planned = |op, plan: Plan, asked: (u32, bool)| {
        let stamp = match &op {
            Op::Rollback(r) => r.plan.saves_aside.file_name().and_then(|n| n.to_str()),
            _ => None,
        };
        let inputs = rollback_inputs(asked, &plan, stamp);
        Planned {
            op,
            plan,
            facts: PlanFacts::changes(),
            inputs,
        }
    };
    if rollback::pending(gogid) {
        let steps = vec![step(
            StepKind::Replace,
            "Finishes or undoes the rollback that stopped part way",
        )];
        let plan = card(
            "Finish",
            format!("Finish the interrupted rollback of {title}?"),
            steps,
            vec![
                "Nothing else is rolled back now: ask again once it has finished.".to_string(),
                CANT_STOP.to_string(),
            ],
        );
        return Ok(planned(Op::Settle, plan, (0, false)));
    }
    let n = match call.arg("n") {
        Some(Value::Num(n)) => u32::try_from(*n as u64).ok(),
        _ => None,
    }
    .ok_or_else(|| refused("there is no such snapshot"))?;
    let options = RollbackOptions {
        drop_saves: call.bool("drop_saves") == Some(true),
        keep_auto,
        build_files,
        stamp: stamp(),
        ..RollbackOptions::default()
    };
    let plan =
        match rollback::plan(gogid, backends, n, &options).map_err(|e| failed(CANT_PLAN, &e))? {
            rollback::Planned::Plan(plan) => *plan,
            rollback::Planned::Unknown(why) => {
                return Err(refused(&job_line(&errors::clean(&why))));
            }
        };
    let mut steps = vec![
        step(
            StepKind::Snapshot,
            "The game as it is now, so this can be undone",
        ),
        step(
            StepKind::Replace,
            format!("The game, its prefix and saves, with snapshot {n}"),
        ),
    ];
    steps.extend(
        plan.lines(false)
            .iter()
            .map(|l| step(StepKind::Info, errors::clean(l.trim_end()))),
    );
    let mut warnings = vec![CANT_STOP.to_string()];
    if options.drop_saves {
        warnings.insert(
            0,
            "Newer saves are not copied aside: they stay in the snapshot taken first only."
                .to_string(),
        );
    }
    let card = card(
        "Roll back",
        format!("Roll {title} back to snapshot {n}?"),
        steps,
        warnings,
    );
    let asked = (n, options.drop_saves);
    let op = Op::Rollback(Box::new(Rollback { n, plan, options }));
    Ok(planned(op, card, asked))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAME: Asked = (Some(1), Some(false));

    fn set(pins: &Pins, stamp: &str) {
        pins.0.lock().unwrap().get_mut(&10).unwrap().stamp = stamp.to_string();
    }

    #[test]
    fn a_card_keeps_its_time_for_the_same_ask_only_and_for_a_while() {
        use std::time::{Duration, Instant};
        let pins = Pins::default();
        let t0 = Instant::now();
        let (first, _) = pins.pin_at(10, SAME, t0);
        // Same game, same ask: the same time, however often it is planned.
        let later = t0 + Duration::from_secs(5);
        assert_eq!(pins.pin_at(10, SAME, later).0, first);
        // Another game has its own: it is pinned apart.
        set(&pins, "A");
        let other = pins.pin_at(11, SAME, later).0;
        assert_ne!(other, "A");
        assert_eq!(pins.pin_at(10, SAME, later).0, "A");
        // Another snapshot or saves choice is another card: a fresh time.
        assert_ne!(pins.pin_at(10, (Some(2), Some(false)), later).0, "A");
        set(&pins, "A");
        assert_ne!(pins.pin_at(10, (Some(2), Some(true)), later).0, "A");
        // It expires, PIN_FOR after the last plan.
        set(&pins, "A");
        let at = later;
        let almost = at + PIN_FOR - Duration::from_secs(1);
        assert_eq!(pins.pin_at(10, (Some(2), Some(true)), almost).0, "A");
        assert_ne!(
            pins.pin_at(10, (Some(2), Some(true)), almost + PIN_FOR).0,
            "A"
        );
    }

    #[test]
    fn an_answered_card_forgets_its_time() {
        let pins = std::sync::Arc::new(Pins::default());
        let t0 = std::time::Instant::now();
        let (_, token) = pins.pin_at(10, SAME, t0);
        set(&pins, "A");
        PinGuard {
            pins: std::sync::Arc::clone(&pins),
            id: 10,
            token,
        }
        .clear();
        assert_ne!(pins.pin_at(10, SAME, t0).0, "A");
    }

    #[test]
    fn a_cancelled_card_forgets_its_time_soon() {
        use std::time::Duration;
        let pins = Pins::default();
        let t0 = std::time::Instant::now();
        let (_, token) = pins.pin_at(10, SAME, t0);
        set(&pins, "A");
        pins.release_at(10, token, t0);
        let in_grace = t0 + GRACE - Duration::from_secs(1);
        assert_eq!(pins.pin_at(10, SAME, in_grace).0, "A");
        let (_, token) = pins.pin_at(10, SAME, in_grace);
        pins.release_at(10, token, in_grace);
        assert_ne!(pins.pin_at(10, SAME, in_grace + GRACE).0, "A");
    }

    #[test]
    fn a_card_planned_again_and_again_keeps_its_time() {
        use std::time::Duration;
        let pins = Pins::default();
        let t0 = std::time::Instant::now();
        let (_, first) = pins.pin_at(10, SAME, t0);
        set(&pins, "A");
        // Typed, the plan is dropped, planned again a second later ...
        pins.release_at(10, first, t0);
        let t1 = t0 + Duration::from_secs(1);
        let (stamp, second) = pins.pin_at(10, SAME, t1);
        assert_eq!(stamp, "A");
        // ... typed again 6 s after the first drop, planned again at 7 s.
        pins.release_at(10, second, t0 + Duration::from_secs(6));
        let t2 = t0 + Duration::from_secs(7);
        assert_eq!(pins.pin_at(10, SAME, t2).0, "A");
    }

    #[test]
    fn a_replaced_plan_dropping_late_leaves_the_new_plans_pin() {
        let pins = Pins::default();
        let t0 = std::time::Instant::now();
        let (_, old) = pins.pin_at(10, SAME, t0);
        let (_, new) = pins.pin_at(10, SAME, t0);
        pins.release_at(10, old, t0);
        assert_eq!(pins.0.lock().unwrap()[&10].expires, t0 + PIN_FOR);
        pins.release_at(10, new, t0);
        assert_eq!(pins.0.lock().unwrap()[&10].expires, t0 + GRACE);
    }

    #[test]
    fn another_snapshot_or_saves_choice_is_another_rollback() {
        let plan = Plan::default();
        let of = |asked| rollback_inputs(asked, &plan, None);
        assert_ne!(of((1, false)), of((2, false)));
        assert_ne!(of((1, false)), of((1, true)));
        assert_eq!(of((1, true)), of((1, true)));
    }

    #[test]
    fn a_later_plan_of_the_same_rollback_is_the_same() {
        let of = |stamp: &str, files: u32| {
            let line = format!("copied to ~/gogo/saves-aside/10/{stamp} ({files} files)");
            let plan = Plan {
                steps: vec![step(StepKind::Info, line)],
                ..Plan::default()
            };
            rollback_inputs((1, false), &plan, Some(stamp))
        };
        assert_eq!(of("20261201T093735Z", 2), of("20261201T093736Z", 2));
        assert_ne!(of("20261201T093735Z", 2), of("20261201T093735Z", 3));
    }

    #[test]
    fn a_jobs_words_name_no_folder_outside_home() {
        for path in ["/mnt/disk/games/10", "/mnt/disk/My Games/Proton", "/games"] {
            let error = MacAppError::Apps(format!("{path} is unreachable"));
            let view = failed("Not done", &error);
            for part in ["mnt", "Games", "games", "Proton"] {
                assert!(!view.message.contains(part), "{path}: {view:?}");
            }
            assert!(view.message.contains("folder outside"), "{view:?}");
        }
        let view = failed("Not done", &MacAppError::Apps("it is running".into()));
        assert!(view.message.contains("it is running"), "{view:?}");
    }
}

#[cfg(test)]
mod job_line_tests {
    use super::{job_line, job_path};

    #[test]
    fn a_jobs_line_names_no_folder_outside_home() {
        let outside = std::path::Path::new("/mnt/made up/My Games/10");
        assert_eq!(job_path(outside), "custom path");
        let line = job_line(&format!("removed the copy at {}", outside.display()));
        assert!(!line.contains("made") && !line.contains("Games"), "{line}");
        assert_eq!(
            job_line("an earlier move was finished"),
            "an earlier move was finished"
        );
    }
}
