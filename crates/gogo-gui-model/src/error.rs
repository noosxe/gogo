//! The one shape every failure takes (design 25 §6, design 26 §7 S9).
//!
//! [`ErrorView`] is a record for the app to display, not a Rust error type: nothing in
//! this crate matches on it or propagates it as a cause, so it doesn't implement
//! `std::error::Error`. Where a function returns `Result<_, ErrorView>`, the `Err` is
//! what the user is shown.

use std::collections::BTreeMap;

use gogo_contract::Value;

/// A failure as the app's `error` widget shows it. The backend builds it from the core's
/// errors, which are already redacted; the model adds its own for the calls it refuses.
///
/// None of the model's own messages quote an argument's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorView {
    /// The class word the CLI uses for its exit classes (`Network`, `Disk`, …).
    pub class: String,
    /// One line saying what failed.
    pub title: String,
    /// The detail, already redacted.
    pub message: String,
    /// What the user can do about it; empty if there is nothing to suggest.
    pub hint: String,
    /// The exit code the CLI would end with (design 07 §2). A `Box<str>`, not a
    /// `String`: it never changes, and the 8 bytes saved leave room for `retry` within
    /// clippy's limit for an error type, which every `Result<_, ErrorView>` carries.
    pub exit_class: Box<str>,
    /// What may make it work, offered as the error's Try again; none for most errors.
    /// The app's own: a skin doesn't read it. Boxed: most errors have none.
    pub retry: Option<Box<Retry>>,
}

/// An action that may get past a failure: what the error's Try again runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retry {
    /// The action's name in the contract (design 26 §4).
    pub action: String,
    /// Its arguments by name, as text.
    pub args: Vec<(String, String)>,
}

impl Retry {
    /// `action` with no arguments.
    pub fn new(action: impl Into<String>) -> Self {
        Retry {
            action: action.into(),
            args: Vec::new(),
        }
    }
}

impl ErrorView {
    /// An error with every field given.
    pub fn new(
        class: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
        exit_class: impl Into<String>,
    ) -> Self {
        ErrorView {
            class: class.into(),
            title: title.into(),
            message: message.into(),
            hint: hint.into(),
            exit_class: exit_class.into().into_boxed_str(),
            retry: None,
        }
    }

    /// The same error, with `retry` as its Try again.
    #[must_use]
    pub fn with_retry(mut self, retry: Retry) -> Self {
        self.retry = Some(Box::new(retry));
        self
    }

    /// A call the app refuses as it was made.
    pub fn usage(title: impl Into<String>, message: impl Into<String>) -> Self {
        ErrorView::new("Usage", title, message, "", "2")
    }

    /// A failure with no more specific class.
    pub fn failed(title: impl Into<String>, message: impl Into<String>) -> Self {
        ErrorView::new("Error", title, message, "", "1")
    }

    /// The title, message and hint, each replaced by what `map` makes of it.
    pub(crate) fn map_text(&mut self, map: fn(&str) -> String) {
        for text in [&mut self.title, &mut self.message, &mut self.hint] {
            *text = map(text);
        }
    }

    /// The record a skin reads (the contract's `ErrorView` shape).
    pub fn to_value(&self) -> Value {
        let text = |s: &str| Value::str(s);
        Value::Map(BTreeMap::from([
            ("class".to_owned(), text(&self.class)),
            ("title".to_owned(), text(&self.title)),
            ("message".to_owned(), text(&self.message)),
            ("hint".to_owned(), text(&self.hint)),
            ("exit_class".to_owned(), text(&self.exit_class)),
        ]))
    }
}
