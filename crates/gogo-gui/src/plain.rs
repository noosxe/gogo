//! Text of the account, the data or this machine made plain before it is shown: the one
//! cleaner for what a skin draws, the app's own menu and notes, and the clipboard.

use gogo_ui_shell::{CLIPBOARD_MAX, Zeroizing};
use icu_properties::props::{
    BidiClass, DefaultIgnorableCodePoint, Emoji, GeneralCategory, Ideographic,
};
use icu_properties::{
    CodePointMapData, CodePointMapDataBorrowed, CodePointSetData, CodePointSetDataBorrowed,
};
use unicode_normalization::char::{decompose_canonical, is_combining_mark};

/// The most combining marks one letter keeps, counted as the letter is decomposed, so a
/// precomposed letter's own marks count too. Real text needs two or three; a long stack
/// draws outside its box.
const MARKS_MAX: usize = 4;

// The property tables are built into the binary: these borrow them at compile time, so a
// check costs a lookup and no set is made per character or per progress report.
const DEFAULT_IGNORABLE: CodePointSetDataBorrowed<'static> =
    CodePointSetData::new::<DefaultIgnorableCodePoint>();
const IDEOGRAPHIC: CodePointSetDataBorrowed<'static> = CodePointSetData::new::<Ideographic>();
const EMOJI: CodePointSetDataBorrowed<'static> = CodePointSetData::new::<Emoji>();
const CATEGORY: CodePointMapDataBorrowed<'static, GeneralCategory> =
    CodePointMapData::<GeneralCategory>::new();
const BIDI: CodePointMapDataBorrowed<'static, BidiClass> = CodePointMapData::<BidiClass>::new();

/// Zero-width non-joiner and joiner.
const JOINERS: [char; 2] = ['\u{200c}', '\u{200d}'];

/// Whether `c` draws nothing of its own: a format character (general category Cf: the
/// direction marks and controls, soft hyphen, tags, …) or one Unicode says to ignore by
/// default (zero-width and filler characters, variation selectors, …).
fn hidden(c: char) -> bool {
    // Format characters that do draw: the Syriac abbreviation mark. The signs that
    // stand before a number are [`prepended`] and kept only there.
    if c == '\u{70f}' {
        return false;
    }
    // Not Cf, not ignorable, and still blank: the braille blank, the object replacement
    // character and the musical null notehead. They would hide a gap in an address.
    if matches!(c, '\u{2800}' | '\u{fffc}' | '\u{1d159}') {
        return true;
    }
    DEFAULT_IGNORABLE.contains(c) || CATEGORY.get(c) == GeneralCategory::Format
}

/// A format sign written before a number: the Arabic number signs and end of ayah, the
/// Arabic disputed end of ayah and the Kaithi number signs. It draws, but only joined to
/// the digits after it; anywhere else a font may draw it as nothing.
pub(crate) fn prepended(c: char) -> bool {
    matches!(
        c,
        '\u{600}'..='\u{605}' | '\u{6dd}' | '\u{8e2}' | '\u{110bd}' | '\u{110cd}'
    )
}

/// A free variation selector of Mongolian script (U+180B–180D, U+180F). It picks a glyph
/// form of a Mongolian letter and draws nothing on its own.
fn mongolian_selector(c: char) -> bool {
    matches!(c, '\u{180b}'..='\u{180d}' | '\u{180f}')
}

fn mongolian_letter(c: char) -> bool {
    matches!(c, '\u{1820}'..='\u{1878}' | '\u{1880}'..='\u{18aa}')
}

/// An Egyptian hieroglyph format control (U+13430–1343F): it shapes a group of signs.
fn egyptian_control(c: char) -> bool {
    matches!(c, '\u{13430}'..='\u{1343f}')
}

fn hieroglyph(c: char) -> bool {
    // Also the combining signs among them (U+13440, U+13447–13455).
    matches!(
        c,
        '\u{13000}'..='\u{1342f}' | '\u{13440}' | '\u{13447}'..='\u{13455}' | '\u{13460}'..='\u{143ff}'
    )
}

/// Whether the variation selector `c` picks a form of `base`: any one of a CJK
/// ideograph, or the text or emoji form of an emoji. A digit, `#` or `*` takes one only
/// as the start of a keycap, which `next` says.
fn selects(base: char, c: char, next: Option<char>) -> bool {
    if mongolian_selector(c) {
        return mongolian_letter(base);
    }
    if IDEOGRAPHIC.contains(base) {
        return true;
    }
    matches!(c, '\u{fe0e}' | '\u{fe0f}')
        && EMOJI.contains(base)
        && (!base.is_ascii() || next == Some('\u{20e3}'))
}

fn selector(c: char) -> bool {
    mongolian_selector(c) || matches!(c, '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')
}

/// `text` without the [`hidden`] characters, and with at most [`MARKS_MAX`] combining
/// marks on a letter. A variation selector stays only right after a character it
/// [`selects`] a form of, and a joiner only between two visible non-ASCII characters,
/// where it spells something (an emoji sequence, Persian, Indic scripts). Control
/// characters are the caller's to deal with.
pub(crate) fn visible(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let keep = if selector(c) {
            let next = chars.peek().copied();
            kept.chars()
                .next_back()
                .is_some_and(|base| selects(base, c, next))
        } else if prepended(c) {
            chars
                .peek()
                .is_some_and(|&n| CATEGORY.get(n) == GeneralCategory::DecimalNumber)
        } else if egyptian_control(c) {
            // Between signs only: next to anything else it would draw nothing. The look
            // ahead is short, so a long run of controls costs no more than a short one.
            kept.chars()
                .next_back()
                .is_some_and(|b| hieroglyph(b) || egyptian_control(b))
                && chars
                    .clone()
                    .take(4)
                    .find(|&n| !egyptian_control(n))
                    .is_some_and(hieroglyph)
        } else {
            JOINERS.contains(&c) || !hidden(c)
        };
        if keep {
            kept.push(c);
        }
    }
    let joins =
        |c: char| !c.is_ascii() && !c.is_whitespace() && !c.is_control() && !JOINERS.contains(&c);
    let mut chars = kept.chars().peekable();
    let mut out = String::with_capacity(kept.len());
    let mut marks = 0;
    while let Some(c) = chars.next() {
        if JOINERS.contains(&c) {
            // It breaks no stack of marks, so the count goes on.
            if out.chars().next_back().is_some_and(joins)
                && chars.peek().copied().is_some_and(joins)
            {
                out.push(c);
            }
            continue;
        }
        let (mut after, mut base) = (marks, false);
        decompose_canonical(c, |part| {
            if is_combining_mark(part) {
                after += 1;
            } else {
                (after, base) = (0, true);
            }
        });
        // Only marks go: a letter stays, whatever it is made of.
        if base || after <= MARKS_MAX {
            marks = after;
            out.push(c);
        }
    }
    out
}

/// `text` as plain text: a new line stays, a tab or another break is a space, every
/// other control character is gone, and the rest is [`visible`].
pub(crate) fn block(text: &str) -> String {
    let flat: String = text
        .chars()
        .filter_map(|c| match c {
            '\n' => Some('\n'),
            '\t' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => Some(' '),
            c => (!c.is_control()).then_some(c),
        })
        .collect();
    visible(&flat)
}

/// [`block`] as one line.
pub(crate) fn line(text: &str) -> String {
    block(text).replace('\n', " ")
}

fn right_to_left(c: char) -> bool {
    matches!(
        BIDI.get(c),
        BidiClass::RightToLeft | BidiClass::ArabicLetter | BidiClass::ArabicNumber
    )
}

/// `text`, already plain, with each stretch of right-to-left text in an isolate of its
/// own (FSI…PDI), so that it can't reorder what is around it. A stretch also ends at a
/// path's separator, a quote or an arrow: the parts of `/a/b` keep their order, which one
/// isolate around the whole path would not do. Text with no right-to-left character
/// comes back as it is.
pub(crate) fn isolate(text: &str) -> String {
    let ends = |c: char| {
        matches!(c, '/' | '\\' | '\n' | '\u{201c}' | '\u{201d}' | '\u{2192}')
            || BIDI.get(c) == BidiClass::LeftToRight
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(right_to_left) {
        let tail = &rest[start..];
        let stop = tail.find(ends).unwrap_or(tail.len());
        let mut end = tail[..stop]
            .char_indices()
            .rfind(|&(_, c)| right_to_left(c) || is_combining_mark(c))
            .map_or(stop, |(at, c)| at + c.len_utf8());
        // A sign before a number shapes with its digits: an ASCII digit right after it
        // (the digits of other scripts are right-to-left already) goes in the stretch.
        if tail[..end].chars().next_back().is_some_and(prepended) {
            end += tail[end..stop]
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(stop - end);
        }
        out.push_str(&rest[..start]);
        out.push('\u{2068}');
        out.push_str(&tail[..end]);
        out.push('\u{2069}');
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// A sentence of the app's with names or paths in it, fit to draw: [`block`], then
/// [`isolate`].
pub(crate) fn sentence(text: &str) -> String {
    isolate(&block(text))
}

/// What a skin's text needs from this module: [`isolate`] for the values joined into its
/// drawn text, and the combining marks `trim` keeps with their letter.
pub(crate) const SKIN_HOOKS: gogo_skin::expr::TextHooks = gogo_skin::expr::TextHooks {
    isolate,
    is_mark: is_combining_mark,
    is_prefix: prepended,
};

/// A name for a label: [`line`], trimmed, and cut with an ellipsis after `max`
/// characters.
pub(crate) fn name(text: &str, max: usize) -> String {
    let line = line(text);
    let line = line.trim();
    match line.char_indices().nth(max) {
        // A sign written before a number is not left at the cut without its digit.
        Some((cut, _)) => format!(
            "{}\u{2026}",
            line[..cut].trim_end_matches(prepended).trim_end()
        ),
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
    fn direction_marks_and_zero_width_characters_are_gone() {
        for c in [
            '\u{200e}', '\u{200f}', '\u{061c}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
            '\u{200b}', '\u{2060}', '\u{2064}', '\u{206a}', '\u{feff}',
        ] {
            assert_eq!(line(&format!("{c}a{c}{c}b{c}")), "ab", "{c:?}");
        }
    }

    #[test]
    fn a_joiner_stays_only_where_it_spells_something() {
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        let flag = "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}";
        // Persian: "mi-ravam" is written with a non-joiner inside the word.
        let persian = "\u{645}\u{6cc}\u{200c}\u{631}\u{648}\u{645}";
        let devanagari = "\u{915}\u{94d}\u{200d}\u{937}";
        for text in [family, flag, persian, devanagari] {
            assert_eq!(line(text), text);
        }
        for (text, plain) in [
            ("Wit\u{200d}cher\u{200c}", "Witcher"),
            ("\u{200d}\u{1f468}\u{200d}", "\u{1f468}"),
            ("a\u{200d}\u{e9} \u{e9}\u{200c}b", "a\u{e9} \u{e9}b"),
            ("\u{e9} \u{200d}\u{e9}", "\u{e9} \u{e9}"),
            (
                "\u{e9}\u{200d}\u{200d}\u{200d}\u{e9}",
                "\u{e9}\u{200d}\u{e9}",
            ),
            // What is dropped between them leaves them neighbours.
            ("\u{e9}\u{200d}\u{200b}x", "\u{e9}x"),
        ] {
            assert_eq!(line(text), plain, "{text:?}");
        }
    }

    #[test]
    fn a_letter_keeps_a_few_marks() {
        let mark = "\u{301}";
        let stack = |base: &str, n: usize| format!("{base}{}", mark.repeat(n));
        assert_eq!(line(&stack("e", 40)), stack("e", MARKS_MAX));
        // The next letter has its own.
        let two = stack("e", 40) + &stack("o", 40);
        assert_eq!(line(&two), stack("e", MARKS_MAX) + &stack("o", MARKS_MAX));
        // Nor does a joiner or a dropped character start a new stack.
        let broken = stack("e", 3) + "\u{200d}" + &mark.repeat(3) + "\u{200b}" + &mark.repeat(3);
        assert_eq!(line(&broken).chars().filter(|&c| c == '\u{301}').count(), 4);
        // Vietnamese and Thai as they are written, decomposed.
        for text in ["Vie\u{302}\u{323}t", "\u{e17}\u{e35}\u{e48}", "Pokémon"] {
            assert_eq!(line(text), text);
        }
    }

    #[test]
    fn everything_that_draws_nothing_is_gone() {
        for c in [
            '\u{ad}',
            '\u{34f}',
            '\u{115f}',
            '\u{1160}',
            '\u{17b4}',
            '\u{17b5}',
            '\u{180e}',
            '\u{3164}',
            '\u{ffa0}',
            '\u{fff9}',
            '\u{fffb}',
            '\u{1bca0}',
            '\u{1d173}',
            '\u{1d17a}',
            '\u{e0001}',
            '\u{e0020}',
            '\u{e0041}',
            '\u{e007f}',
        ] {
            assert_eq!(line(&format!("a{c}b")), "ab", "{c:?}");
        }
        // Tags spell no hidden words into the clipboard.
        assert_eq!(line("ok\u{e0072}\u{e006d}"), "ok");
        assert_eq!(line("a\u{85}b\u{2028}c"), "a b c");
    }

    #[test]
    fn format_characters_that_draw_stay() {
        for c in ['\u{600}', '\u{605}', '\u{6dd}', '\u{70f}'] {
            let text = format!("{c}\u{661}\u{662}");
            assert_eq!(line(&text), text, "{c:?}");
        }
    }

    #[test]
    fn signs_written_before_a_number_stay_only_before_one() {
        for c in ['\u{600}', '\u{6dd}', '\u{8e2}', '\u{110bd}', '\u{110cd}'] {
            let text = format!("{c}\u{661}");
            assert_eq!(line(&text), text, "{c:?}");
            // Before anything else a font may draw it as nothing: it goes.
            for (bad, plain) in [
                (format!("https:{c}//x"), "https://x"),
                (format!("a{c}b"), "ab"),
                (format!("a{c}"), "a"),
                (format!("{c} 1"), " 1"),
            ] {
                assert_eq!(line(&bad), plain, "{c:?}");
            }
        }
    }

    #[test]
    fn blank_characters_that_are_not_format_characters_are_gone() {
        for c in ['\u{2800}', '\u{fffc}', '\u{1d159}'] {
            assert_eq!(line(&format!("a{c}b")), "ab", "{c:?}");
        }
        // A gap in an address is no gap.
        assert_eq!(line("https:\u{2800}//x"), "https://x");
        // Braille that spells something keeps every pattern but the blank one.
        assert_eq!(
            line("\u{2801}\u{2803}\u{2800}\u{2809}\u{28ff}"),
            "\u{2801}\u{2803}\u{2809}\u{28ff}"
        );
    }

    #[test]
    fn a_mongolian_selector_stays_only_on_a_mongolian_letter() {
        // Two letters of the word "Mongol" with a form picked.
        let word = "\u{1830}\u{180b}\u{1823}\u{180c}\u{1828}\u{180d}\u{1821}\u{180f}";
        assert_eq!(line(word), word);
        for (text, plain) in [
            ("a\u{180b}b", "ab"),
            ("\u{180b}\u{1820}", "\u{1820}"),
            ("\u{1820}\u{180b}\u{180b}", "\u{1820}\u{180b}"),
            ("\u{4e00}\u{180c}", "\u{4e00}"),
            ("\u{2764}\u{180f}", "\u{2764}"),
            ("\u{1800}\u{180d}", "\u{1800}"),
            ("x \u{180d}", "x "),
        ] {
            assert_eq!(line(text), plain, "{text:?}");
        }
    }

    #[test]
    fn an_egyptian_control_stays_only_between_hieroglyphs() {
        let (a, b, join) = ('\u{13000}', '\u{13001}', '\u{13430}');
        let kept = format!("{a}{join}{b}");
        assert_eq!(line(&kept), kept);
        let chain = format!("{a}{join}\u{1343f}{b}");
        assert_eq!(line(&chain), chain);
        // A combining sign of the script counts like a sign.
        let marked = format!("{a}\u{13440}{join}{b}");
        assert_eq!(line(&marked), marked);
        for (text, plain) in [
            (format!("x{join}{b}"), format!("x{b}")),
            (format!("{a}{join}x"), format!("{a}x")),
            (format!("{join}{a}"), a.to_string()),
            (format!("{a}{join}"), a.to_string()),
            (format!("{a}{join}{join}x"), format!("{a}x")),
        ] {
            assert_eq!(line(&text), plain, "{text:?}");
        }
    }

    #[test]
    fn a_long_run_of_controls_costs_a_bounded_look_ahead() {
        let run = "\u{13430}".repeat(200_000);
        // Only the last few, those that reach the next sign, stay.
        let kept = line(&format!("\u{13000}{run}\u{13001}"));
        assert_eq!(kept.chars().count(), 2 + 4);
        assert_eq!(line(&format!("\u{13000}{run}x")), "\u{13000}x");
    }

    #[test]
    fn a_variation_selector_stays_only_on_what_takes_one() {
        for kept in [
            "\u{2764}\u{fe0f}",
            "\u{2764}\u{fe0e}",
            "1\u{fe0f}\u{20e3}",
            "\u{845b}\u{e0100}",
            "\u{8fbb}\u{fe00}",
        ] {
            assert_eq!(line(kept), kept, "{kept:?}");
        }
        for (text, plain) in [
            ("a\u{fe0f}b", "ab"),
            ("htt1\u{fe0f}", "htt1"),
            ("\u{fe0f}x", "x"),
            ("\u{2764}\u{fe0f}\u{fe0f}", "\u{2764}\u{fe0f}"),
            ("\u{2764}\u{e0100}", "\u{2764}"),
        ] {
            assert_eq!(line(text), plain, "{text:?}");
        }
    }

    #[test]
    fn precomposed_marks_count_toward_the_cap() {
        // Two marks in one character, decomposed: U+0344 and U+0F73.
        for twice in ["\u{344}", "\u{f73}"] {
            let text = format!("e{}", twice.repeat(40));
            assert_eq!(line(&text), format!("e{}", twice.repeat(MARKS_MAX / 2)));
        }
        // A precomposed letter's own mark counts, and the letter is never dropped.
        let text = format!("\u{e9}{}", "\u{301}".repeat(9));
        assert_eq!(line(&text), format!("\u{e9}{}", "\u{301}".repeat(3)));
        // Nothing that draws nothing starts a new stack.
        for c in ['\u{ad}', '\u{34f}', '\u{fe0f}', '\u{e0041}'] {
            let text = format!("e{}", format!("\u{301}\u{301}{c}").repeat(9));
            assert_eq!(line(&text), format!("e{}", "\u{301}".repeat(4)), "{c:?}");
        }
    }

    #[test]
    fn right_to_left_stretches_are_isolated_each_on_its_own() {
        let inside = |s: &str| format!("\u{2068}{s}\u{2069}");
        let (a, b) = ("\u{5d0}\u{5d1}", "\u{5d3}\u{5d4}");
        assert_eq!(
            isolate(&format!("to /g/{a}/{b}?")),
            format!("to /g/{}/{}?", inside(a), inside(b))
        );
        // A title of several words is one stretch; the app's own words are outside it.
        let title = format!("{a}: {b} 2");
        assert_eq!(
            isolate(&format!("Remove {title} now?")),
            format!("Remove {} 2 now?", inside(&format!("{a}: {b}")))
        );
        assert_eq!(
            isolate(&format!("\u{201c}{a}\u{201d} \u{2192} {b}.sav")),
            format!("\u{201c}{}\u{201d} \u{2192} {}.sav", inside(a), inside(b))
        );
        assert_eq!(isolate("Remove /g/abc?"), "Remove /g/abc?");
        // What the data brings of its own is gone before the app adds its isolates.
        assert_eq!(sentence(&format!("\u{202e}\u{2067}{a}\u{2069}")), inside(a));
    }

    #[test]
    fn a_sign_is_isolated_with_its_digits() {
        let inside = |s: &str| format!("\u{2068}{s}\u{2069}");
        let sign = "\u{600}";
        // An ASCII digit that directly follows the sign shapes with it: one stretch.
        let ascii = format!("\u{5d0}{sign}12");
        assert_eq!(
            isolate(&format!("n {ascii} x")),
            format!("n {} x", inside(&ascii))
        );
        // An Arabic-Indic digit is right-to-left already: the same.
        let indic = format!("\u{5d0}{sign}\u{661}\u{662}");
        assert_eq!(
            isolate(&format!("n {indic} x")),
            format!("n {} x", inside(&indic))
        );
        // Only the digits right after it: the rest of the number run is as before.
        assert_eq!(
            isolate(&format!("\u{5d0}{sign}1 2")),
            format!("{} 2", inside(&format!("\u{5d0}{sign}1")))
        );
        // A sign at the very end of the text takes nothing.
        assert_eq!(
            isolate(&format!("\u{5d0}{sign}")),
            inside(&format!("\u{5d0}{sign}"))
        );
    }

    #[test]
    fn a_cut_leaves_no_sign_without_its_digit() {
        let sign = "\u{600}";
        assert_eq!(name(&format!("ab{sign}12"), 3), "ab\u{2026}");
        assert_eq!(name(&format!("ab {sign}12"), 4), "ab\u{2026}");
        assert_eq!(
            name(&format!("ab{sign}12"), 4),
            format!("ab{sign}1\u{2026}")
        );
        assert_eq!(name(&format!("ab{sign}12"), 6), format!("ab{sign}12"));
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
