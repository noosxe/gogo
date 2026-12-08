//! The words for identifiers (design 26 §2): what `fmt.label(x)` returns.
//!
//! A contract field such as a job's `kind` or a check's `result` holds an identifier, not
//! a phrase for people. The app keeps the phrases here, in one place, so every skin
//! shows the same ones.

/// The identifiers whose label is not the identifier with its underscores read as
/// spaces and a capital first letter.
const WORDS: &[(&str, &str)] = &[
    ("ok", "OK"),
    ("warn", "Warning"),
    ("fail", "Failed"),
    ("dlc_add", "Add DLC"),
    ("dlc_remove", "Remove DLC"),
    ("setup", "Set up"),
    ("saves", "Cloud saves"),
    ("asks_first", "Asks first"),
    ("delete_local", "Delete local copy"),
    ("delete_cloud", "Delete cloud copy"),
    ("nothing", "Nothing to do"),
    ("lang_pack", "Language pack"),
    // A saves row's action, where the identifier is the engine's own term.
    ("record", "No change"),
    ("forget", "Deleted on both sides"),
    ("corrupt", "Damaged in cloud"),
    ("unreadable", "Can't read"),
    // An environment variable's source, and the system.
    ("compat", "Compatibility"),
    ("mac", "macOS"),
];

/// The label of `word`. An identifier with no entry reads as itself with underscores as
/// spaces and a capital first letter, so a word added later never shows raw.
pub fn label(word: &str) -> String {
    WORDS
        .iter()
        .find(|(w, _)| *w == word)
        .map_or_else(|| humanize(word), |(_, l)| (*l).to_owned())
}

fn humanize(word: &str) -> String {
    let spaced = word.replace('_', " ");
    let mut chars = spaced.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shapes::{self, FieldType};

    /// The words whose plain reading is wrong or too bare have their own label, and
    /// every word of the labelled fields reads as words.
    #[test]
    fn every_word_of_the_labelled_fields_reads_as_words() {
        let fields: [(&shapes::Shape, &str); 6] = [
            (&shapes::JOB, "kind"),
            (&shapes::JOB, "state"),
            (&shapes::STEP, "state"),
            (&shapes::CHECK, "result"),
            (&shapes::SNAPSHOT, "kind"),
            (&shapes::FILE_ENTRY, "kind"),
        ];
        for (shape, name) in fields {
            let field = shape.field(name).expect("field");
            let FieldType::OneOf(words) = field.ty else {
                panic!("{name} is not a set of words");
            };
            for word in words {
                let text = label(word);
                assert!(!text.contains('_'), "{word}: {text}");
                assert!(
                    text.chars().next().is_some_and(char::is_uppercase),
                    "{word}"
                );
                // A word the plain reading gets wrong has an entry: the table says so.
                let plain = humanize(word);
                if text != plain {
                    assert!(WORDS.iter().any(|(w, _)| w == word), "{word}");
                }
            }
        }
        for (word, wanted) in [
            ("ok", "OK"),
            ("warn", "Warning"),
            ("fail", "Failed"),
            ("dlc_add", "Add DLC"),
            ("dlc_remove", "Remove DLC"),
            ("setup", "Set up"),
            ("saves", "Cloud saves"),
            ("asks_first", "Asks first"),
            ("delete_local", "Delete local copy"),
            ("delete_cloud", "Delete cloud copy"),
            ("nothing", "Nothing to do"),
            ("lang_pack", "Language pack"),
            ("runtime_install", "Runtime install"),
            ("cancelled", "Cancelled"),
            // Every action a saves row can have (`nothing` is above).
            ("upload", "Upload"),
            ("download", "Download"),
            ("conflict", "Conflict"),
            ("record", "No change"),
            ("forget", "Deleted on both sides"),
            ("corrupt", "Damaged in cloud"),
            ("unreadable", "Can't read"),
            ("compat", "Compatibility"),
            ("linux", "Linux"),
            ("mac", "macOS"),
            ("", ""),
        ] {
            assert_eq!(label(word), wanted, "{word}");
        }
    }
}
