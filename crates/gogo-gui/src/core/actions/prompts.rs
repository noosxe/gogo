//! The actions that take text: `runner.edit_args`, `runner.edit_wrapper`,
//! `env.edit` (design 26 §4.5), and `env.unset`, which only confirms.
//!
//! A secret-named variable's value is only ever pasted into the app's secret screen.
//! In the args and wrapper field a secret word stands as a placeholder, which is put
//! back on save. No message here quotes what was typed or what is stored.

use std::hash::{DefaultHasher, Hash, Hasher};

use gogo::linuxapp::envargs::{self, EnvState, Policy};
use gogo::macapp::compat::{self, CompatEntry, Os};
use gogo_gui_model::{
    Call, ErrorView, Plan, PlanStep, PromptAnswer, PromptSpec, Secret, StepKind, Wording,
};

use super::super::{errors, reads, text};
use gogo_contract::actions::from_stored_key;

use super::refused;
use super::runner::{Computed, Edit};

pub(super) const ACTIONS: &[&str] = &[
    "runner.edit_args",
    "runner.edit_wrapper",
    "env.edit",
    "env.unset",
    "env.remove",
];

/// The most a text field takes: a longer line would be cut, and saving would lose
/// the rest.
const FIELD_MAX: usize = 4096;

/// What a hidden word is shown as; plain characters, so the line needs no quotes.
fn placeholder(n: usize) -> String {
    format!("@hidden-{n}@")
}

/// The game's own settings, as stored.
fn overrides(gogid: &str) -> Result<CompatEntry, ErrorView> {
    compat::load_user_for(gogid, Os::Linux)
        .map(|user| user.entry)
        .map_err(|e| {
            tracing::warn!("{}", errors::logged(&e));
            ErrorView::failed(
                "The game could not be read",
                "A settings file for this game could not be read.",
            )
        })
}

/// What `word` shows as when part of it is secret.
fn hidden(word: &str, follows_secret: bool, n: usize) -> Option<String> {
    let scrubbed = |w: &str| gogo::redact::scrub_text(w) != w;
    if word.contains(char::is_whitespace) {
        let parts: Vec<String> = word.split_whitespace().map(str::to_string).collect();
        let secret = text::words(&parts).iter().any(|w| w.contains(text::HIDDEN));
        return (secret || scrubbed(word)).then(|| placeholder(n));
    }
    match word.split_once('=') {
        Some((name, value)) if text::is_secret_name(name) || scrubbed(value) => {
            Some(format!("{name}={}", placeholder(n)))
        }
        _ if (follows_secret && !word.starts_with('-')) || scrubbed(word) => Some(placeholder(n)),
        _ => None,
    }
}

/// `words` as the field shows them, and each shown stand-in with the word it hides.
fn mask(words: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let mut shown = Vec::new();
    let mut kept: Vec<(String, String)> = Vec::new();
    let mut follows_secret = false;
    for word in words {
        let follows = std::mem::take(&mut follows_secret);
        match hidden(word, follows, kept.len() + 1) {
            Some(stand_in) => {
                kept.push((stand_in.clone(), word.clone()));
                shown.push(stand_in);
            }
            None => {
                follows_secret =
                    word.starts_with('-') && !word.contains('=') && text::is_secret_name(word);
                shown.push(word.clone());
            }
        }
    }
    (shown, kept)
}

/// `typed` with each stand-in put back. One that was changed is refused, and so is a
/// value that would no longer be hidden where it now stands: moved away from the
/// option that says it is secret, it would be shown in clear from then on.
fn unmask(typed: Vec<String>, kept: &[(String, String)]) -> Result<Vec<String>, &'static str> {
    let restored: Vec<bool> = typed
        .iter()
        .map(|word| kept.iter().any(|(stand_in, _)| stand_in == word))
        .collect();
    let words = put_back(typed, kept)?;
    let (shown, _) = mask(&words);
    let bare = restored
        .iter()
        .zip(shown.iter().zip(&words))
        .any(|(&restored, (shown, word))| restored && shown == word);
    if bare {
        return Err("A hidden value lost its option: keep them together, or type the value anew.");
    }
    Ok(words)
}

fn put_back(typed: Vec<String>, kept: &[(String, String)]) -> Result<Vec<String>, &'static str> {
    typed
        .into_iter()
        .map(|word| {
            if let Some((_, original)) = kept.iter().find(|(stand_in, _)| *stand_in == word) {
                Ok(original.clone())
            } else if word.contains(STAND_IN) {
                Err("A hidden word was changed: keep it whole, or type the value anew.")
            } else {
                Ok(word)
            }
        })
        .collect()
}

/// The start of every stand-in.
const STAND_IN: &str = "@hidden-";

/// What the stored words were when the field was filled.
pub(super) fn digest_of(words: &[String]) -> u64 {
    digest(&words)
}

/// The stored words of the args or the wrapper.
fn stored(gogid: &str, action: &str) -> Result<Vec<String>, ErrorView> {
    let own = overrides(gogid)?;
    Ok(if action == "runner.edit_wrapper" {
        own.wrapper
    } else {
        own.extra_args
    }
    .unwrap_or_default())
}

/// What a variable's field starts with: its own value, unless it is secret or holds
/// something the scrubber knows.
fn env_default(own: &CompatEntry, name: &str) -> String {
    own.env
        .get(name)
        .filter(|v| {
            !envargs::is_secret(name) && v.len() <= FIELD_MAX && gogo::redact::scrub_text(v) == **v
        })
        .cloned()
        .unwrap_or_default()
}

const NEW_VARIABLE: Wording = Wording {
    title: "New variable",
    yes: "Next",
};
const VALUE: Wording = Wording {
    title: "Variable value",
    yes: "Save",
};
const SECRET_VALUE: Wording = Wording {
    title: "Secret value",
    yes: "Save",
};

/// The wording of `runner.edit_args` and `runner.edit_wrapper`.
fn words_wording(action: &str) -> Wording {
    let title = if action == "runner.edit_args" {
        "Game arguments"
    } else {
        "Wrapper program"
    };
    Wording { title, yes: "Save" }
}

fn text_prompt(
    wording: Wording,
    label: impl Into<String>,
    default: impl Into<String>,
) -> PromptSpec {
    PromptSpec::Text {
        wording,
        label: label.into(),
        default: default.into(),
    }
}

/// The question about the value of `name`. `why` says what was wrong with the last
/// answer.
fn value_prompt(own: &CompatEntry, name: &str, why: Option<&str>) -> PromptSpec {
    let why = why.map(|w| format!("{w} ")).unwrap_or_default();
    if envargs::is_secret(name) {
        let keep = if own.env.contains_key(name) {
            " The current one is not shown."
        } else {
            ""
        };
        return PromptSpec::Secret {
            wording: SECRET_VALUE,
            label: format!("{why}Paste the new value of {name}.{keep}"),
        };
    }
    let default = env_default(own, name);
    let keep = if default.is_empty() && own.env.contains_key(name) {
        " The current one is not shown; leave it empty to keep it."
    } else {
        ""
    };
    text_prompt(VALUE, format!("{why}Value of {name}.{keep}"), default)
}

/// A name the user may set, or why not. The reason names the variable at most.
fn check_name(name: &str) -> Result<(), String> {
    envargs::check_key(name).map_err(|why| format!("That is not a variable name: {why}."))?;
    match envargs::policy(name) {
        Policy::Refuse(why) => Err(why),
        _ => Ok(()),
    }
}

/// `Backend::prompt_for`: the first question, and for the args and the wrapper a
/// digest of the words it was filled from. Reads the override file only.
pub(super) fn prompt(gogid: &str, call: &Call) -> Result<(PromptSpec, Option<u64>), ErrorView> {
    match call.name() {
        "runner.edit_args" | "runner.edit_wrapper" => {
            let words = stored(gogid, call.name())?;
            // A stored word that looks like a stand-in would be taken for one, and
            // could be given another word's secret.
            if words.iter().any(|w| w.contains(STAND_IN)) {
                return Err(ErrorView::usage(
                    "Can't be edited here",
                    "A stored word looks like a hidden value. Use `gogo linux-app args` or \
                     `wrapper`.",
                ));
            }
            let line = envargs::shell_words(&mask(&words).0);
            if line.len() > FIELD_MAX {
                return Err(ErrorView::usage(
                    "Too long to edit here",
                    "Use `gogo linux-app args` or `wrapper`.",
                ));
            }
            let label = if call.name() == "runner.edit_args" {
                "Extra arguments for the game. Quote a word with spaces; leave empty to clear."
            } else {
                "A program to launch the game through, with its options. Leave empty to clear."
            };
            let spec = text_prompt(words_wording(call.name()), label, line);
            Ok((spec, Some(digest_of(&words))))
        }
        _ => match call.text("name") {
            Some(name) => {
                check_name(name).map_err(|why| ErrorView::usage("Can't be changed", why))?;
                Ok((value_prompt(&overrides(gogid)?, name, None), None))
            }
            None => Ok((
                text_prompt(NEW_VARIABLE, "Name of the new variable", ""),
                None,
            )),
        },
    }
}

fn digest(parts: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

/// A write that needs no card, unless there is something to warn about.
fn write_or_card(edit: Edit, title: &str, what: &str, warnings: Vec<String>) -> Computed {
    if warnings.is_empty() {
        return Computed::Write(edit);
    }
    let inputs = digest(&(&warnings, what));
    Computed::Card {
        edit,
        plan: Box::new(Plan {
            verb: "Save".to_string(),
            title: format!("Save {what} for {title}?"),
            subject: title.to_string(),
            steps: vec![step(StepKind::Replace, format!("Your setting of {what}"))],
            warnings,
            reversible: true,
            ..Plan::default()
        }),
        inputs,
    }
}

fn step(kind: StepKind, text: impl Into<String>) -> PlanStep {
    PlanStep {
        kind,
        text: text.into(),
        bytes: None,
    }
}

fn words_edit(
    gogid: &str,
    title: &str,
    action: &str,
    line: &str,
    filled_from: Option<u64>,
) -> Result<Result<Computed, &'static str>, ErrorView> {
    let wrapper = action == "runner.edit_wrapper";
    let stored = stored(gogid, action)?;
    // The stand-ins name words of the line as it was shown.
    if filled_from != Some(digest_of(&stored)) {
        return Err(ErrorView::usage(
            "Changed meanwhile",
            "The setting changed while it was being edited: edit it again.",
        ));
    }
    let (_, kept) = mask(&stored);
    let split = envargs::split_words(line).map_err(|why| match why {
        "a quote is not closed" => "A quote is not closed.",
        _ => "The line ends in a backslash.",
    });
    let words = match split.and_then(|words| unmask(words, &kept)) {
        Ok(words) => words,
        Err(why) => return Ok(Err(why)),
    };
    if words.iter().any(|w| envargs::check_value("", w).is_err()) {
        return Ok(Err("A word has a line break or a NUL byte."));
    }
    // What is there already is left as it is.
    if words == stored {
        return Ok(Ok(Computed::Write(Edit::Nothing)));
    }
    let words = (!words.is_empty()).then_some(words);
    if !wrapper {
        return Ok(Ok(Computed::Write(Edit::Args(words))));
    }
    let warnings = match words.as_deref().map(envargs::check_wrapper) {
        // Core's reason quotes the words.
        Some(Err(_)) => {
            return Ok(Err(
                "A wrapper starts with a program, a bare name or a full path, and has no \
                 %command%.",
            ));
        }
        Some(Ok(warnings)) => warnings,
        None => Vec::new(),
    };
    Ok(Ok(write_or_card(
        Edit::Wrapper(words),
        title,
        "the wrapper",
        warnings,
    )))
}

fn typed(answer: &PromptAnswer) -> Option<Secret> {
    match answer {
        PromptAnswer::Text(text) => Some(Secret::new(text.clone())),
        PromptAnswer::Secret(secret) => Some(secret.clone()),
        _ => None,
    }
}

/// Whether `name` is a row of `game.env`.
fn is_row(gogid: &str, name: &str) -> Result<bool, ErrorView> {
    envargs::env_report(gogid, false)
        .map(|report| report.lines.iter().any(|l| l.key == name))
        .map_err(|e| {
            tracing::warn!("{}", errors::logged(&e));
            ErrorView::failed("The game could not be read", "Its environment is unknown.")
        })
}

fn unknown_variable() -> ErrorView {
    refused("the game has no such variable")
}

/// `env.edit`, from the answers so far: the name unless the call has one, then the
/// value. A question that follows says what was wrong with the answer before it.
fn env_edit(
    gogid: &str,
    title: &str,
    given_name: Option<&str>,
    answers: &[PromptAnswer],
) -> Result<Computed, ErrorView> {
    let own = overrides(gogid)?;
    let mut answers = answers.iter();
    let (name, new) = match given_name {
        Some(name) => {
            check_name(name).map_err(|why| ErrorView::usage("Can't be changed", why))?;
            if !is_row(gogid, name)? {
                return Err(unknown_variable());
            }
            (name.to_string(), false)
        }
        None => {
            let mut why = None;
            loop {
                let Some(answer) = answers.next() else {
                    let why = why.map(|w: String| format!("{w} ")).unwrap_or_default();
                    return Ok(Computed::Ask(text_prompt(
                        NEW_VARIABLE,
                        format!("{why}Name of the new variable"),
                        "",
                    )));
                };
                let PromptAnswer::Text(name) = answer else {
                    return Err(refused("an answer fits no question"));
                };
                match check_name(name.trim()) {
                    Ok(()) => break (name.trim().to_string(), true),
                    // It may be a pasted `NAME=value`: the reason never quotes it.
                    Err(reason) => why = Some(reason),
                }
            }
        }
    };
    let mut why = None;
    loop {
        let Some(answer) = answers.next() else {
            return Ok(Computed::Ask(value_prompt(&own, &name, why)));
        };
        let value = typed(answer).ok_or_else(|| refused("an answer fits no question"))?;
        if envargs::check_value("", value.expose()).is_err() {
            why = Some("A value has no line breaks.");
            continue;
        }
        // An empty field that started empty keeps what is there: a "new" name may
        // be one that already has a value.
        let keeps = value.expose().is_empty()
            && env_default(&own, &name).is_empty()
            && (!new || own.env.contains_key(&name));
        if keeps || own.env.get(&name).is_some_and(|v| v == value.expose()) {
            return Ok(Computed::Write(Edit::Nothing));
        }
        let warnings = match envargs::policy(&name) {
            Policy::Warn(why) => vec![why],
            _ => Vec::new(),
        };
        let what = name.clone();
        return Ok(write_or_card(
            Edit::SetEnv { name, value },
            title,
            &what,
            warnings,
        ));
    }
}

/// `env.unset`: the card names the variable and what takes its place, never a value.
fn unset(gogid: &str, title: &str, name: &str) -> Result<Computed, ErrorView> {
    envargs::check_key(name).map_err(|_| unknown_variable())?;
    unset_card(gogid, title, name, false)
}

/// `env.remove`: the same card for a row whose name is not a valid variable name, given
/// as its stored name (`stored`, as `stored_key` writes it). The name is taken byte for
/// byte; a valid name, or one the user's own layer doesn't set, is refused.
fn remove(gogid: &str, title: &str, stored: &str) -> Result<Computed, ErrorView> {
    let name = from_stored_key(stored).ok_or_else(unknown_variable)?;
    if envargs::check_key(&name).is_ok() {
        return Err(unknown_variable());
    }
    unset_card(gogid, title, &name, true)
}

/// The card that takes the user's own setting of `name` away, `stray` for a name no
/// variable can have. Shows the name spelt out, never a value.
fn unset_card(gogid: &str, title: &str, name: &str, stray: bool) -> Result<Computed, ErrorView> {
    let shown = reads::shown_name(name);
    let own = overrides(gogid)?;
    let report = envargs::env_report(gogid, false).map_err(|e| {
        tracing::warn!("{}", errors::logged(&e));
        ErrorView::failed("The game could not be read", "Its environment is unknown.")
    })?;
    let mut lines = report.lines.iter().filter(|l| l.key == name);
    let Some(stored) = own.env.get(name) else {
        return match lines.next() {
            Some(line) => Err(ErrorView::usage(
                "Not yours to unset",
                format!(
                    "{shown} comes from the {}, not from your own settings.",
                    reads::env_source(&line.source)
                ),
            )),
            None => Err(unknown_variable()),
        };
    };
    // The one that applies once the user's own is gone.
    let next = lines.find(|l| {
        reads::env_source(&l.source) != "override" && matches!(l.state, EnvState::Overridden { .. })
    });
    let then = match next {
        Some(line) => format!("Then the {} sets {shown}", reads::env_source(&line.source)),
        None => format!("Then {shown} is not set"),
    };
    let warnings = if envargs::is_secret(name) {
        vec!["Its value is secret and can't be shown again once removed.".to_string()]
    } else {
        Vec::new()
    };
    let inputs = digest(&(name, stored, &then));
    let (verb, edit) = if stray {
        ("Remove", Edit::RemoveEnv(name.to_string()))
    } else {
        ("Unset", Edit::UnsetEnv(name.to_string()))
    };
    Ok(Computed::Card {
        edit,
        plan: Box::new(Plan {
            verb: verb.to_string(),
            title: format!("{verb} {} for {title}?", brief(&shown)),
            subject: title.to_string(),
            steps: vec![
                step(StepKind::Delete, format!("Your setting of {shown}")),
                step(StepKind::Info, then),
            ],
            warnings,
            reversible: false,
            ..Plan::default()
        }),
        inputs,
    })
}

/// `name` cut for a card's title, so what follows it stays in view.
fn brief(name: &str) -> String {
    const MOST: usize = 40;
    if name.chars().count() <= MOST {
        return name.to_owned();
    }
    let mut cut: String = name.chars().take(MOST).collect();
    // `name` is the shown name, where a raw `\` only ever starts a `\u{..}` escape (a
    // literal backslash is shown as `\u{5c}`). Cut before one the cut would split, at
    // any point from its `\` on, so no half of one is left.
    if let Some(open) = cut.rfind('\\')
        && !cut[open..].contains('}')
    {
        cut.truncate(open);
    }
    format!("{cut}…")
}

/// `Backend::plan`: what the answers come to. Writes nothing.
pub(super) fn plan(
    gogid: &str,
    title: &str,
    action: &str,
    name: Option<&str>,
    answers: &[PromptAnswer],
    filled_from: Option<u64>,
) -> Result<Computed, ErrorView> {
    let title = errors::path(title);
    match action {
        "env.unset" => unset(gogid, &title, name.ok_or_else(unknown_variable)?),
        "env.remove" => remove(gogid, &title, name.ok_or_else(unknown_variable)?),
        "env.edit" => env_edit(gogid, &title, name, answers),
        _ => {
            let Some(PromptAnswer::Text(line)) = answers.last() else {
                return Err(refused("an answer fits no question"));
            };
            Ok(
                match words_edit(gogid, &title, action, line, filled_from)? {
                    Ok(computed) => computed,
                    // Asked again with what was typed, and why it can't be saved.
                    Err(why) => {
                        Computed::Ask(text_prompt(words_wording(action), why, line.clone()))
                    }
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_title_cuts_a_long_name_and_never_inside_an_escape() {
        assert_eq!(brief("API_KEY"), "API_KEY");
        let at_most = "A".repeat(40);
        assert_eq!(brief(&at_most), at_most);
        assert_eq!(brief(&"A".repeat(41)), format!("{at_most}…"));
        // The cut lands after `\`, after `\u`, after `\u{` and inside the digits: each is
        // cut before its escape, never leaving `\`, `u` or a half escape.
        for kept in [39, 38, 37, 35] {
            let split = format!("{}\\u{{410}}B", "A".repeat(kept));
            assert_eq!(brief(&split), format!("{}…", "A".repeat(kept)), "{kept}");
        }
        // One that ends exactly at its `}` stays whole.
        let whole = format!("{}\\u{{4}}B", "A".repeat(35));
        assert_eq!(brief(&whole), format!("{}\\u{{4}}…", "A".repeat(35)));
        // A literal backslash is shown as `\u{5c}`: whole inside the cut, it is no split.
        let slash = format!("{}\\u{{5c}}{}", "A".repeat(30), "B".repeat(10));
        assert_eq!(
            brief(&slash),
            format!("{}\\u{{5c}}{}…", "A".repeat(30), "B".repeat(4))
        );
        // An escape never runs past 40 characters, so a cut first escape needs a name no
        // shown name is (`\u{` and no `}`): everything goes and only the dots stay.
        assert_eq!(brief(&format!("\\u{{{}", "x".repeat(50))), "…");
    }

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn secret_words_stand_as_placeholders_and_come_back() {
        let stored = words(&[
            "-windowed",
            "--password",
            "CANARY-a",
            "API_TOKEN=CANARY-b",
            "run --token CANARY-c",
            "/somewhere/mods",
        ]);
        let (shown, kept) = mask(&stored);
        let line = envargs::shell_words(&shown);
        assert!(!line.contains("CANARY"), "{line}");
        assert!(
            line.contains("/somewhere/mods"),
            "a folder is the user's to see: {line}"
        );
        let back = unmask(envargs::split_words(&line).unwrap(), &kept).unwrap();
        assert_eq!(back, stored);
        // Moved and dropped words keep their own values.
        let moved = unmask(words(&["API_TOKEN=@hidden-2@", "-x"]), &kept).unwrap();
        assert_eq!(moved, words(&["API_TOKEN=CANARY-b", "-x"]));
        assert!(unmask(words(&["OTHER=@hidden-2@"]), &kept).is_err());
        assert!(unmask(words(&["@hidden-9@"]), &kept).is_err());
        // Without its option the value would be shown from then on.
        for lost in [
            &["@hidden-1@"][..],
            &["--password", "-x", "@hidden-1@"],
            &["--mode", "@hidden-1@"],
        ] {
            assert!(unmask(words(lost), &kept).is_err(), "{lost:?}");
        }
        assert!(unmask(words(&["--password", "@hidden-1@"]), &kept).is_ok());
    }
}
