//! `snapshot.create`, `delete` and `set_auto` (design 20 §8, 26 §4.7), as the CLI
//! runs them: gogo-core plans, refuses and locks. A plan writes nothing.

use std::hash::{DefaultHasher, Hash, Hasher};

use gogo::linuxapp::rollback;
use gogo::linuxapp::snapshots::{self, Backends, Convert, ConvertProgress};
use gogo::macapp::MacAppError;
use gogo_contract::{PlanFacts, Value};
use gogo_gui_model::{Call, ErrorView, Plan, PlanStep, PromptAnswer, PromptSpec, StepKind};

use super::super::{errors, text};
use super::refused;

pub(super) const ACTIONS: &[&str] = &["snapshot.create", "snapshot.delete", "snapshot.set_auto"];

/// What a confirmed snapshot action does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Op {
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
        label: "A label for the snapshot (optional)".to_string(),
        default: String::new(),
    }
}

/// Core's words as a job or its error may show them, which a skin reads: as the
/// sources have it, home is `~` and a folder outside it is not named.
pub(super) fn said(text: &str) -> String {
    text::prose(text, errors::home().as_deref())
}

/// A refusal or failure of core's. One about a settings file would quote it, and is
/// said in the app's words.
pub(super) fn failed(title: &str, error: &MacAppError) -> ErrorView {
    tracing::warn!("{title}: {}", errors::logged(error));
    let message = match error {
        MacAppError::Compat { .. } => "A settings file for this game could not be used.".into(),
        other => said(&other.to_string()),
    };
    ErrorView::new("Error", title, message, "", "7")
}

const CANT_PLAN: &str = "Can't be done now";

fn digest(parts: &impl Hash) -> u64 {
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
            "Converts the game's folder to a btrfs subvolume first",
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
                format!(
                    "Takes a snapshot labelled \"{}\"",
                    errors::clean(&planned.label)
                ),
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
    let inputs = digest(&(&said, format!("{op:?}")));
    Ok(Planned {
        op,
        plan,
        facts,
        inputs,
    })
}

impl Op {
    /// Whether it removes data: such a job is never taken up again.
    pub(super) fn destructive(&self) -> bool {
        matches!(self, Op::Delete(_))
    }

    /// What its failure is titled.
    pub(super) fn failure(&self) -> &'static str {
        match self {
            Op::Create { .. } => "The snapshot was not taken",
            Op::Delete(_) => "The snapshot was not deleted",
            Op::Auto { .. } => "Autosnapshot was not changed",
        }
    }

    /// Do it, as the CLI does: an interrupted change is settled first, and core
    /// takes its locks and checks its refusals again. Blocks.
    pub(super) fn run(
        &self,
        gogid: &str,
        backends: &Backends,
        keep_auto: usize,
        progress: &dyn Fn(f64),
    ) -> Result<(), MacAppError> {
        for line in rollback::settle_pending(gogid, backends)? {
            tracing::info!("{}", errors::clean(&line));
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jobs_words_name_no_folder_outside_home() {
        let error = MacAppError::Apps("/mnt/disk/games/10 is unreachable".to_string());
        let view = failed("Not done", &error);
        assert!(!view.message.contains("/mnt"), "{view:?}");
        assert!(view.message.contains("custom path"), "{view:?}");
    }
}
