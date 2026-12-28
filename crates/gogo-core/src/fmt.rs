//! Pure formatting helpers shared by all frontends (docs/design/01 §1) — no colors,
//! no tables, no terminal assumptions, so CLI and TUI render sizes identically.

/// "690.7 MiB" style human sizes (IEC units, one decimal) (`docs/design/03` §1 list table).
pub fn human_size(bytes: u64) -> String {
    bytesize::ByteSize::b(bytes).to_string()
}

/// `text` with the characters that would change the line or terminal it is printed on
/// (control characters, line separators, text direction marks), or that can't be seen,
/// written as `\u{…}`.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match acts(c) {
            true => out.extend(c.escape_unicode()),
            false => out.push(c),
        }
    }
    out
}

/// Before each line but the first of a text that isn't gogo's own, so that none looks like
/// one of gogo's.
pub const CONTINUED: &str = "    | ";

/// [`visible`] for a text of several lines: they stay, after [`CONTINUED`].
pub fn visible_lines(text: &str) -> String {
    let lines: Vec<String> = text.trim_end().split('\n').map(visible).collect();
    lines.join(&format!("\n{CONTINUED}"))
}

/// A character that changes the line or terminal it is printed on, or that nobody sees.
/// The joiners U+200C and U+200D are parts of words and emoji.
pub(crate) fn acts(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' | '\u{200b}' | '\u{2060}' | '\u{feff}')
}

/// Lowercase hex of an md5 digest (no `hex` dep; a `{:02x}` fold).
pub fn md5_hex(hasher: md5::Md5) -> String {
    use md5::Digest;
    use std::fmt::Write as _;
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{human_size, visible};

    /// Live-verified size from docs/04 (setup_gog_… 724,243,232 bytes).
    #[test]
    fn formats_gigabyte_range() {
        assert_eq!(human_size(724_243_232), "690.7 MiB");
    }

    #[test]
    fn what_acts_on_the_terminal_is_written_out() {
        assert_eq!(visible("Göthic 2/名前"), "Göthic 2/名前");
        assert_eq!(
            visible("a\u{1b}[2J\n\u{202e}b\u{2066}"),
            "a\\u{1b}[2J\\u{a}\\u{202e}b\\u{2066}"
        );
    }
}
