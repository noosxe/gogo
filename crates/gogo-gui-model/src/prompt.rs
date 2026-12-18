//! Questions the app asks in its own widgets: before an action (kind `prompt`) and while
//! a job runs (design 25 §4).

use std::fmt;

use zeroize::Zeroizing;

use crate::plan::Plan;

/// What the screen of a typed question is headed, and what the button that answers it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wording {
    /// The heading: what is asked for.
    pub title: &'static str,
    /// The button: what answering does, or leads to.
    pub yes: &'static str,
}

impl Wording {
    /// The paste of the GOG sign-in code.
    pub const SIGN_IN: Wording = Wording {
        title: "Sign in to GOG",
        yes: "Sign in",
    };
}

/// A question.
#[derive(Debug, Clone, PartialEq)]
pub enum PromptSpec {
    /// One line of text.
    Text {
        /// The screen's heading and button.
        wording: Wording,
        /// The question.
        label: String,
        /// What the field starts with.
        default: String,
    },
    /// Typed into `secret-input`; the value never enters a source (S1, S2).
    Secret {
        /// The screen's heading and button.
        wording: Wording,
        /// The question.
        label: String,
    },
    /// One of a list.
    Choice {
        /// The question.
        label: String,
        /// What to pick from.
        options: Vec<String>,
    },
    /// A folder, as the path typed into a field. The app may instead answer it with
    /// what the desktop's own folder chooser picked
    /// ([`Model::folder_chosen`](crate::Model::folder_chosen)).
    Folder {
        /// The screen's heading and button.
        wording: Wording,
        /// The question.
        label: String,
    },
    /// Yes or no. The widget's default is no.
    Confirm {
        /// The question.
        label: String,
    },
    /// Something the app offers to do: cancel, or the one control called `yes`.
    Offer {
        /// The dialog's heading.
        title: &'static str,
        /// What would be done.
        label: String,
        /// What the control that does it says.
        yes: &'static str,
    },
    /// A running job's plan has changed since it was confirmed: shown on the plan card,
    /// whose confirm answers [`PromptAnswer::Yes`]. Only a job asks this, and only for
    /// a plan that removes nothing.
    Plan(Box<Plan>),
    /// One decision per cloud-save conflict; nothing applies until all are decided.
    Conflicts {
        /// The conflicting files.
        files: Vec<ConflictFile>,
    },
}

impl PromptSpec {
    /// Every text the question shows, replaced by what `map` makes of it. A text
    /// field's start value is what the answer saves, and a conflict's `id` is what the
    /// answer names it by: both stay.
    pub(crate) fn map_text(&mut self, map: fn(&str) -> String) {
        let apply = |text: &mut String| *text = map(text);
        match self {
            PromptSpec::Text { label, .. }
            | PromptSpec::Secret { label, .. }
            | PromptSpec::Folder { label, .. }
            | PromptSpec::Confirm { label }
            | PromptSpec::Offer { label, .. } => apply(label),
            PromptSpec::Choice { label, options } => {
                apply(label);
                options.iter_mut().for_each(apply);
            }
            PromptSpec::Plan(plan) => plan.map_text(map),
            PromptSpec::Conflicts { files } => {
                for file in files {
                    for text in [&mut file.name, &mut file.local, &mut file.cloud] {
                        apply(text);
                    }
                }
            }
        }
    }
}

/// A file that changed on both sides.
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictFile {
    /// What the answer names the file by. Never shown.
    pub id: String,
    /// The file, as shown.
    pub name: String,
    /// What the local copy is.
    pub local: String,
    /// What the cloud copy is.
    pub cloud: String,
    /// What can be done with it. Nothing is chosen in advance.
    pub choices: Vec<Side>,
}

/// Which copy of a conflicting file to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The copy on this machine.
    Local,
    /// The cloud's copy.
    Cloud,
    /// Both: the copy on this machine kept under another name, the cloud's in its
    /// place.
    Both,
    /// Neither yet: the file is left as it is.
    Skip,
}

/// A typed secret. It never prints, and its memory is wiped when it is dropped.
#[derive(Clone, PartialEq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Wrap a typed secret.
    pub fn new(value: impl Into<String>) -> Self {
        Secret(Zeroizing::new(value.into()))
    }

    /// The clear value, for the backend to hand to the core.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// An answer.
#[derive(Debug, Clone, PartialEq)]
pub enum PromptAnswer {
    /// What was typed.
    Text(String),
    /// A typed secret.
    Secret(Secret),
    /// An index into the options.
    Choice(usize),
    /// Yes.
    Yes,
    /// No.
    No,
    /// One choice per conflicting file, in order, each with the file's
    /// [`ConflictFile::id`], so a plan made again can't hand it to another file.
    Sides(Vec<(String, Side)>),
}

impl PromptSpec {
    /// Whether `answer` is a complete answer to this question.
    pub fn accepts(&self, answer: &PromptAnswer) -> bool {
        use PromptAnswer as A;
        match (self, answer) {
            (Self::Text { .. } | Self::Folder { .. }, A::Text(_)) => true,
            (Self::Secret { .. }, A::Secret(_)) => true,
            (Self::Choice { options, .. }, A::Choice(i)) => *i < options.len(),
            (Self::Confirm { .. }, A::Yes | A::No) => true,
            (Self::Plan(_) | Self::Offer { .. }, A::Yes) => true,
            (Self::Conflicts { files }, A::Sides(sides)) => {
                sides.len() == files.len()
                    && files
                        .iter()
                        .zip(sides)
                        .all(|(f, (id, side))| *id == f.id && f.choices.contains(side))
            }
            _ => false,
        }
    }
}

type Answer = Box<dyn FnOnce(Option<PromptAnswer>) + Send>;

/// How a pipeline gets its answer. `None` means cancelled, and the pipeline stops without
/// changes (S8). Dropping an unanswered reply cancels, so a question can't be lost.
pub struct PromptReply(Option<Answer>);

impl PromptReply {
    /// `answer` is called exactly once.
    pub fn new(answer: impl FnOnce(Option<PromptAnswer>) + Send + 'static) -> Self {
        PromptReply(Some(Box::new(answer)))
    }

    pub(crate) fn answer(mut self, answer: PromptAnswer) {
        if let Some(f) = self.0.take() {
            f(Some(answer));
        }
    }
}

impl Drop for PromptReply {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(None);
        }
    }
}

impl fmt::Debug for PromptReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PromptReply")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorView;
    use crate::jobs::{FileProgress, JobKind, JobStatus, Step, StepState};
    use crate::plan::{Plan, PlanStep, StepKind};
    use gogo_contract::Value;

    fn upper(text: &str) -> String {
        text.to_uppercase()
    }

    #[test]
    fn a_confirmation_is_typed_without_what_cant_be_typed() {
        // A kept joiner, an emoji's selector and the app's isolates.
        let want = "\u{2068}\u{645}\u{6cc}\u{200c}\u{631}\u{2069} \u{2764}\u{fe0f}";
        let typed = " \u{645}\u{6cc}\u{631} \u{2764} ";
        assert!(crate::typed_matches(typed, want));
        assert!(crate::typed_matches(want, want));
        assert!(!crate::typed_matches("\u{645}\u{6cc} \u{2764}", want));
        // A CJK ideograph with its own variation selector.
        assert!(crate::typed_matches("\u{845b}", "\u{845b}\u{e0100}"));
        // Decomposed in the data, composed as typed.
        assert!(crate::typed_matches("Pok\u{e9}", "Poke\u{301}"));
        // Format signs the cleaner keeps are not typed.
        for c in [
            '\u{600}',
            '\u{605}',
            '\u{6dd}',
            '\u{70f}',
            '\u{8e2}',
            '\u{180b}',
            '\u{180c}',
            '\u{180d}',
            '\u{180f}',
            '\u{110bd}',
            '\u{110cd}',
            '\u{13430}',
            '\u{1343f}',
        ] {
            assert!(
                crate::typed_matches("\u{661}\u{662}", &format!("{c}\u{661}\u{662}")),
                "{c:?}"
            );
        }
    }

    #[test]
    fn a_jobs_step_names_and_error_are_mapped() {
        let mut status = JobStatus::queued(JobKind::Update);
        status.steps = vec![Step {
            name: "a".to_string(),
            state: StepState::Pending,
            took: None,
        }];
        status.error = Some(ErrorView::failed("b", "c"));
        status.map_text(upper);
        let error = status.error.expect("kept");
        assert_eq!(
            (status.steps[0].name.as_str(), error.message.as_str()),
            ("A", "C")
        );
    }

    #[test]
    fn a_jobs_file_names_and_game_title_are_mapped_and_its_id_is_not() {
        let mut status = JobStatus::queued(JobKind::Update);
        status.files = vec![FileProgress {
            name: "f".to_string(),
            bytes: 0,
            total: 0,
            chunks_done: 0,
            chunks_total: 0,
            state: "s".to_string(),
        }];
        status.game = Some(Value::Map(
            [
                ("title".to_string(), Value::Str("t".to_string())),
                ("id".to_string(), Value::Str("i".to_string())),
            ]
            .into(),
        ));
        status.map_text(upper);
        assert_eq!(
            (
                status.files[0].name.as_str(),
                status.files[0].state.as_str()
            ),
            ("F", "s")
        );
        let Some(Value::Map(game)) = &status.game else {
            panic!("a record");
        };
        assert_eq!(game["title"], Value::Str("T".to_string()));
        assert_eq!(game["id"], Value::Str("i".to_string()));
    }

    #[test]
    fn mapping_changes_what_is_shown_and_not_what_names_something() {
        let mut plan = Plan {
            verb: "go".to_string(),
            title: "go a\nb?".to_string(),
            subject: "a\nb".to_string(),
            steps: vec![PlanStep {
                kind: StepKind::Info,
                text: "c".to_string(),
                bytes: None,
            }],
            download: None,
            disk_delta: None,
            free: None,
            warnings: vec!["d".to_string()],
            reversible: true,
        };
        plan.map_text(upper);
        assert_eq!(
            (plan.title.as_str(), plan.subject.as_str()),
            ("GO A\nB?", "A B")
        );
        assert_eq!(
            (plan.steps[0].text.as_str(), plan.warnings[0].as_str()),
            ("C", "D")
        );

        let mut spec = PromptSpec::Text {
            wording: Wording::SIGN_IN,
            label: "name".to_string(),
            default: "kept".to_string(),
        };
        spec.map_text(upper);
        assert!(matches!(
            &spec,
            PromptSpec::Text { label, default, .. } if label == "NAME" && default == "kept"
        ));
        let mut spec = PromptSpec::Conflicts {
            files: vec![ConflictFile {
                id: "raw".to_string(),
                name: "shown".to_string(),
                local: "here".to_string(),
                cloud: "there".to_string(),
                choices: Vec::new(),
            }],
        };
        spec.map_text(upper);
        assert!(matches!(
            &spec,
            PromptSpec::Conflicts { files } if files[0].id == "raw" && files[0].name == "SHOWN"
        ));
    }
}
