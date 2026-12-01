//! Text of the account or the data made plain, for the app's own menu and the clipboard.

use gogo_ui_shell::{CLIPBOARD_MAX, Zeroizing};

/// `text` as one line of plain text: a line break or a tab is a space, every other
/// control character and the direction embeddings, overrides and isolates are gone.
pub(crate) fn line(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\t' | '\n' | '\r' | '\u{2028}' | '\u{2029}' => Some(' '),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c => (!c.is_control()).then_some(c),
        })
        .collect()
}

/// A name for a label: [`line`], trimmed, and cut with an ellipsis after `max`
/// characters.
pub(crate) fn name(text: &str, max: usize) -> String {
    let line = line(text);
    let line = line.trim();
    match line.char_indices().nth(max) {
        Some((cut, _)) => format!("{}\u{2026}", &line[..cut]),
        None => line.to_owned(),
    }
}

/// What `clipboard.copy` writes: [`line`], cut to what the app itself takes from the
/// clipboard. `None` when nothing is left, so the clipboard keeps what it has.
pub(crate) fn clipboard(text: &str) -> Option<Zeroizing<String>> {
    let mut line = line(text);
    line.truncate(line.floor_char_boundary(CLIPBOARD_MAX));
    (!line.is_empty()).then(|| Zeroizing::new(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_no_control_or_direction_characters() {
        let text = "a\nb\tc\r\u{2028}d\u{0}\u{1b}[1m\u{202e}e\u{2066}f\u{2069}\u{9b}";
        assert_eq!(line(text), "a b c  d[1mef");
    }

    #[test]
    fn the_clipboard_gets_one_bounded_line_or_nothing() {
        let copied = |text: &str| clipboard(text).map(|t| t.as_str().to_owned());
        assert_eq!(copied("a\r\n\u{202e}b"), Some("a  b".to_owned()));
        assert_eq!(copied(""), None);
        assert_eq!(copied("\u{202e}\u{0}"), None);
        let long = copied(&"x".repeat(CLIPBOARD_MAX + 10)).expect("text");
        assert_eq!(long.len(), CLIPBOARD_MAX);
        // Never cut inside a character.
        let wide = copied(&format!("x{}", "\u{e9}".repeat(CLIPBOARD_MAX))).expect("text");
        assert_eq!(wide.len(), CLIPBOARD_MAX - 1);
    }

    #[test]
    fn a_name_is_cut_at_its_length() {
        assert_eq!(name("  player  ", 40), "player");
        assert_eq!(name("abcdef", 4), "abcd\u{2026}");
        assert_eq!(name("\u{202e}\n", 4), "");
    }
}
