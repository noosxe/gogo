//! Text set one glyph per character in the bundled mono face, without the shaper.
//!
//! For text that must not be kept: the shaper keeps buffers, and a [`TextLayout`] keeps
//! the string. Here only a fixed alphabet is ever shaped, once and one character at a
//! time; setting a text looks its characters up in that table and keeps nothing but the
//! glyph runs it returns. A character the table lacks, a control or a character that
//! would not show as itself reads as `\u{…}`.
//!
//! [`TextLayout`]: crate::TextLayout

use std::collections::HashMap;
use std::ops::RangeInclusive;

use gogo_ui_ir::TextStyle;

use crate::{FontData, FontSet, Glyph, GlyphRun};

/// The face.
const FAMILY: &str = "JetBrains Mono";

/// The size the alphabet is shaped at; positions scale from it.
const SHAPED_AT: f32 = 100.0;

/// What is shown as itself. Left out on purpose: controls, combining marks, the no-break
/// space and the soft hyphen, and every direction and joining control.
const ALPHABET: [RangeInclusive<u32>; 11] = [
    0x20..=0x7e,
    0xa1..=0xac,
    0xae..=0x2ff,
    0x370..=0x482,
    0x48a..=0x52f,
    0x2010..=0x2015,
    0x2018..=0x201e,
    0x2020..=0x2022,
    0x2039..=0x203a,
    0x20ac..=0x20ac,
    0x2122..=0x2122,
];

/// The glyphs of a text set in lines.
#[derive(Debug, Clone, PartialEq)]
pub struct MonoText {
    /// How many lines it takes, the note of what was left out included.
    pub lines: u16,
    /// One run a line, positioned from the text's top-left corner.
    pub runs: Vec<GlyphRun>,
}

/// The glyph ids map back to the text, so they are wiped when it is dropped.
impl Drop for MonoText {
    fn drop(&mut self) {
        self.runs.iter_mut().for_each(GlyphRun::wipe);
    }
}

/// The mono face's glyph for each character of the alphabet.
pub struct MonoAlphabet {
    font: FontData,
    coords: Vec<i16>,
    glyphs: HashMap<char, u32>,
    /// The advance of every glyph, in em.
    advance: f32,
}

impl std::fmt::Debug for MonoAlphabet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MonoAlphabet")
    }
}

impl MonoAlphabet {
    /// Shapes the alphabet. `None` if the face is missing.
    pub fn new(fonts: &mut FontSet) -> Option<MonoAlphabet> {
        let style = TextStyle {
            family: FAMILY.into(),
            size: SHAPED_AT,
            ..TextStyle::default()
        };
        let mut one = |c: char| {
            let mut layout = fonts.layout(c.encode_utf8(&mut [0; 4]), &style);
            layout.break_lines(None);
            let width = layout.runs().first().and_then(|run| {
                let glyph = run.glyphs.first()?;
                (run.glyphs.len() == 1).then(|| (run.font.clone(), run.coords.clone(), glyph.id))
            });
            width.map(|found| (found, layout.size().0))
        };
        // The face, and how far it moves on, from a letter every font has.
        let ((font, coords, _), _) = one('M')?;
        let advance = {
            let mut layout = fonts.layout("MMMMMMMMMM", &style);
            layout.break_lines(None);
            layout.size().0 / (10.0 * SHAPED_AT)
        };
        let mut glyphs = HashMap::new();
        for c in ALPHABET
            .iter()
            .cloned()
            .flatten()
            .filter_map(char::from_u32)
        {
            let mut layout = fonts.layout(c.encode_utf8(&mut [0; 4]), &style);
            layout.break_lines(None);
            let runs = layout.runs();
            let [run] = runs.as_slice() else { continue };
            let [glyph] = run.glyphs.as_slice() else {
                continue;
            };
            // Another face's glyph would be a wrong one in this one's run.
            if glyph.id != 0 && run.font.data.id() == font.data.id() {
                glyphs.insert(c, glyph.id);
            }
        }
        (advance > 0.0 && !glyphs.is_empty()).then_some(MonoAlphabet {
            font,
            coords,
            glyphs,
            advance,
        })
    }

    /// The glyphs of `c`: its own, or those of `\u{…}`.
    fn spell(&self, c: char, out: &mut Vec<u32>) {
        if let Some(&glyph) = self.glyphs.get(&c) {
            out.push(glyph);
            return;
        }
        let hex = u32::from(c);
        let digits = (0..6)
            .rev()
            .map(|i| (hex >> (4 * i)) & 0xf)
            .skip_while(|&d| d == 0)
            .filter_map(|d| char::from_digit(d, 16));
        let word = ['\\', 'u', '{']
            .into_iter()
            .chain(digits)
            .chain((hex == 0).then_some('0'))
            .chain(['}']);
        out.extend(word.filter_map(|c| self.glyphs.get(&c).copied()));
    }

    /// `text` in lines `width` wide at `size` px, each `line_height` px high, in at
    /// most `max_lines` lines (at least 2). A text too long for them ends in how many
    /// characters were left out, which takes lines of the same count. A line breaks
    /// anywhere.
    pub fn set(
        &self,
        text: &str,
        size: f32,
        line_height: f32,
        width: f32,
        max_lines: u16,
    ) -> MonoText {
        self.set_after("", text, size, line_height, width, max_lines)
    }

    /// [`set`](Self::set) with `lead` in front, in the same lines: what says whose text
    /// it is. All of `lead` is always shown, and the lines it fills are on top of
    /// `max_lines`.
    pub fn set_after(
        &self,
        lead: &str,
        text: &str,
        size: f32,
        line_height: f32,
        width: f32,
        max_lines: u16,
    ) -> MonoText {
        let advance = self.advance * size;
        // Truncation is meant: a part of a column holds no glyph.
        let columns = ((width / advance).floor() as usize).max(1);
        let cap = usize::from(max_lines.max(2));
        let mut head = Vec::new();
        lead.chars().for_each(|c| self.spell(c, &mut head));
        let max = cap.saturating_add(head.len() / columns);
        // Room for one line past the cap is enough to know the text does not fit.
        let most = columns.saturating_mul(max);
        // Sized once, so no copy of the text's ids is left behind by growing.
        let room = most.saturating_add(head.len()).saturating_add(16);
        let mut cells = Vec::with_capacity(room);
        cells.append(&mut head);
        let head = cells.len();
        // Where each character that is in `cells` ends.
        let mut ends = Vec::new();
        let mut total = 0;
        for c in text.chars() {
            total += 1;
            if cells.len() <= most {
                self.spell(c, &mut cells);
                ends.push(cells.len());
            }
        }
        let spelt = |word: &str| {
            let mut out = Vec::new();
            word.chars().for_each(|c| self.spell(c, &mut out));
            out
        };
        if text.is_empty() {
            cells.extend(spelt("(empty)"));
        }
        let mut note = Vec::new();
        let mut shown = cells.len();
        if shown > most {
            // The note's lines are part of the cap: take from the text until both fit,
            // and keep a line of the text however narrow the column is.
            let mut kept = 1;
            loop {
                let room = columns.saturating_mul(max - kept);
                let fits = ends.partition_point(|&end| end <= room);
                shown = fits.checked_sub(1).map_or(head, |last| ends[last]);
                note = spelt(&format!("{} more characters not shown", total - fits));
                let needed = note.len().div_ceil(columns).min(cap - 1);
                if needed <= kept {
                    break;
                }
                kept = needed;
            }
            note.truncate(columns.saturating_mul(kept));
        }
        let mut lines: Vec<&[u32]> = cells[..shown].chunks(columns).collect();
        lines.extend(note.chunks(columns));
        let runs: Vec<GlyphRun> = lines
            .iter()
            .enumerate()
            .map(|(row, line)| {
                let baseline = (row as f32).mul_add(line_height, line_height.midpoint(size * 0.7));
                GlyphRun {
                    font: self.font.clone(),
                    size,
                    coords: self.coords.clone(),
                    glyphs: line
                        .iter()
                        .enumerate()
                        .map(|(column, &id)| Glyph {
                            id,
                            x: column as f32 * advance,
                            y: baseline,
                        })
                        .collect(),
                }
            })
            .collect();
        let count = u16::try_from(runs.len()).unwrap_or(u16::MAX);
        // Wiped before it is freed: the ids say what the text was.
        cells.fill(0);
        std::hint::black_box(&mut cells);
        MonoText { lines: count, runs }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alphabet() -> MonoAlphabet {
        MonoAlphabet::new(&mut FontSet::bundled()).expect("the mono face")
    }

    /// The characters drawn, a line each, read back through the table.
    fn read(alphabet: &MonoAlphabet, set: &MonoText) -> Vec<String> {
        set.runs
            .iter()
            .map(|run| {
                run.glyphs
                    .iter()
                    .map(|g| {
                        alphabet
                            .glyphs
                            .iter()
                            .filter(|(_, id)| **id == g.id)
                            .map(|(c, _)| *c)
                            .min()
                            .expect("a glyph of the table")
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_text_is_set_a_glyph_a_character_and_wraps_anywhere() {
        let a = alphabet();
        // Ten columns.
        let width = a.advance * 10.0 * 10.0 + 0.5;
        let set = a.set("abcdefghij klm", 10.0, 14.0, width, 8);
        assert_eq!(read(&a, &set), ["abcdefghij", " klm"]);
        assert_eq!(set.lines, 2);
        assert!(set.runs[1].glyphs[0].y - set.runs[0].glyphs[0].y == 14.0);
    }

    #[test]
    fn what_would_not_show_as_itself_is_spelt_out() {
        let a = alphabet();
        let width = 10_000.0;
        let set = a.set("a\u{202e}b\n\u{200d}\u{a0}\u{0}", 10.0, 14.0, width, 8);
        assert_eq!(read(&a, &set), [r"a\u{202e}b\u{a}\u{200d}\u{a0}\u{0}"]);
        assert_eq!(read(&a, &a.set("", 10.0, 14.0, width, 8)), ["(empty)"]);
    }

    #[test]
    fn a_long_text_says_how_much_it_leaves_out() {
        let a = alphabet();
        let width = a.advance * 10.0 * 40.0 + 0.5;
        let set = a.set(&"x".repeat(100), 10.0, 14.0, width, 2);
        // The note is one of the two lines.
        assert_eq!(
            read(&a, &set),
            ["x".repeat(40), "60 more characters not shown".to_owned()]
        );
        assert_eq!(set.lines, 2);
    }

    #[test]
    fn what_leads_a_text_is_shown_whole_and_is_not_counted_against_its_cap() {
        let a = alphabet();
        let width = a.advance * 10.0 * 10.0 + 0.5;
        let lead = "A_LONG_NAME_OF_25_LETTERS = ";
        let set = a.set_after(lead, &"x".repeat(12), 10.0, 14.0, width, 2);
        assert_eq!(read(&a, &set).concat(), format!("{lead}{}", "x".repeat(12)));
        // The lead fills two lines, on top of the text's eight.
        let set = a.set_after(lead, &"x".repeat(500), 10.0, 14.0, width, 8);
        let drawn = read(&a, &set);
        assert_eq!(drawn.len(), 10, "{drawn:?}");
        let all = drawn.concat();
        assert!(all.starts_with(lead), "{all}");
        assert!(all.ends_with("more characters not shown"), "{all}");
        let (kept, note) = all[lead.len()..].split_at(all[lead.len()..].rfind('x').expect("x") + 1);
        assert_eq!(
            note,
            format!("{} more characters not shown", 500 - kept.len())
        );
        assert_eq!(
            read(&a, &a.set_after("N = ", "", 10.0, 14.0, width, 2)),
            ["N = (empty", ")"]
        );
    }

    #[test]
    fn the_note_counts_toward_the_cap_however_narrow_the_column() {
        let a = alphabet();
        for columns in [1, 3, 7, 10, 27, 28, 80] {
            let width = a.advance * 10.0 * columns as f32 + 0.5;
            let long = format!("{}\u{202e}{}", "x".repeat(500), "y".repeat(500));
            let set = a.set(&long, 10.0, 14.0, width, 8);
            assert!(set.lines <= 8, "{columns}: {}", set.lines);
            assert_eq!(usize::from(set.lines), set.runs.len(), "{columns}");
        }
        // Eight lines that fit exactly say nothing was left out.
        let width = a.advance * 10.0 * 10.0 + 0.5;
        let set = a.set(&"x".repeat(80), 10.0, 14.0, width, 8);
        assert_eq!(read(&a, &set), vec!["x".repeat(10); 8]);
    }
}
