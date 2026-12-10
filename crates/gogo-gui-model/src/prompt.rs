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
