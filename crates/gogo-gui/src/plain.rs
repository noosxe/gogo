//! Text of the account or the data made plain, for the app's own menu and the clipboard.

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_no_control_or_direction_characters() {
        let text = "a\nb\tc\r\u{2028}d\u{0}\u{1b}[1m\u{202e}e\u{2066}f\u{2069}\u{9b}";
        assert_eq!(line(text), "a b c  d[1mef");
    }

    #[test]
    fn a_name_is_cut_at_its_length() {
        assert_eq!(name("  player  ", 40), "player");
        assert_eq!(name("abcdef", 4), "abcd\u{2026}");
        assert_eq!(name("\u{202e}\n", 4), "");
    }
}
