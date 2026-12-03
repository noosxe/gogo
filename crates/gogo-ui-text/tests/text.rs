//! Shaping, breaking, hit-testing and glyph runs on the bundled fonts only (design 24
//! decision 10): the same numbers on every machine.

use std::sync::Arc;

use gogo_ui_ir::{TextAlign, TextStyle};
use gogo_ui_text::{FontSet, TextLayout};

fn style(size: f32) -> TextStyle {
    TextStyle {
        family: Arc::from("Noto Sans"),
        size,
        ..TextStyle::default()
    }
}

fn layout(text: &str, st: &TextStyle) -> TextLayout {
    FontSet::bundled().layout(text, st)
}

#[test]
fn a_run_measures_wider_with_more_text_and_a_bigger_size() {
    let (w1, h1) = layout("Play", &style(14.0)).size();
    let (w2, _) = layout("Play game", &style(14.0)).size();
    let (w3, h3) = layout("Play", &style(28.0)).size();
    assert!(w1 > 10.0 && h1 > 10.0, "{w1} {h1}");
    assert!(w2 > w1);
    assert!(w3 > w1 * 1.8 && h3 > h1 * 1.8);
}

#[test]
fn measuring_is_deterministic_and_does_not_depend_on_the_machine() {
    // Bundled Noto Sans 2.015, 14 px: pinned so a font swap shows up.
    let (w, h) = layout("Hello, world", &style(14.0)).size();
    assert!((w - 78.83).abs() < 0.1, "width {w}");
    assert!((h - 19.0).abs() < 2.0, "height {h}");
    let again = layout("Hello, world", &style(14.0)).size();
    assert_eq!((w, h), again);
}

#[test]
fn text_without_wrap_stays_one_line() {
    let mut t = layout("one two three four five six seven", &style(14.0));
    t.break_lines(Some(40.0));
    assert_eq!(t.line_count(), 1);
}

#[test]
fn wrapped_text_breaks_at_words_within_the_width() {
    let st = TextStyle {
        wrap: true,
        ..style(14.0)
    };
    let mut t = layout("one two three four five six seven eight", &st);
    t.break_lines(Some(90.0));
    assert!(t.line_count() >= 3, "{}", t.line_count());
    assert!(t.width() <= 90.0 + 0.01, "{}", t.width());
    for l in t.lines() {
        let s = &t.text()[l.text.clone()];
        assert!(!s.trim_start().starts_with(char::is_whitespace));
    }
    let h3 = t.height();
    t.break_lines(Some(1000.0));
    assert_eq!(t.line_count(), 1);
    assert!(t.height() < h3);
}

#[test]
fn a_width_of_zero_gives_one_word_per_line() {
    let st = TextStyle {
        wrap: true,
        ..style(14.0)
    };
    let mut t = layout("aa bb cc", &st);
    t.break_lines(Some(0.0));
    assert_eq!(t.line_count(), 3);
}

#[test]
fn max_lines_keeps_that_many_lines() {
    let st = TextStyle {
        wrap: true,
        max_lines: 2,
        ..style(14.0)
    };
    let text = "one two three four five six seven eight nine ten eleven twelve";
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout(text, &st);
    t.break_lines(Some(90.0));
    assert_eq!(t.line_count(), 2);
    assert!(t.is_truncated());
    assert_eq!(t.lines().len(), 2);
    let two = t.height();
    let mut free = fonts.layout(
        text,
        &TextStyle {
            max_lines: 0,
            ..st.clone()
        },
    );
    free.break_lines(Some(90.0));
    assert!(free.height() > two);
    // Only the glyphs of the kept lines are drawn.
    let drawn: usize = t.runs().iter().map(|r| r.glyphs.len()).sum();
    let all: usize = free.runs().iter().map(|r| r.glyphs.len()).sum();
    assert!(drawn < all);
}

#[test]
fn ellipsize_ends_the_last_kept_line_in_an_ellipsis_within_the_width() {
    let st = TextStyle {
        wrap: true,
        max_lines: 2,
        ..style(14.0)
    };
    let text = "one two three four five six seven eight nine ten eleven twelve";
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout(text, &st);
    t.ellipsize(&mut fonts, Some(90.0));
    assert!(t.is_truncated());
    assert!(t.text().ends_with('…'), "{:?}", t.text());
    assert!(t.text().len() < text.len() + 3);
    assert_eq!(t.line_count(), 2);
    assert!(t.width() <= 90.0 + 0.01);
    // A wider box needs no ellipsis, and the original text comes back.
    t.ellipsize(&mut fonts, Some(2000.0));
    assert!(!t.is_truncated());
    assert_eq!(t.text(), text);
}

#[test]
fn ellipsize_leaves_text_that_fits_alone() {
    let st = TextStyle {
        wrap: true,
        max_lines: 2,
        ..style(14.0)
    };
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout("short", &st);
    t.ellipsize(&mut fonts, Some(200.0));
    assert!(!t.is_truncated());
    assert_eq!(t.text(), "short");
}

#[test]
fn alignment_moves_the_line_inside_the_width() {
    let mut left = layout("Hi", &style(14.0));
    left.break_lines(Some(200.0));
    let mut centre = layout(
        "Hi",
        &TextStyle {
            align: TextAlign::Center,
            ..style(14.0)
        },
    );
    centre.break_lines(Some(200.0));
    let mut right = layout(
        "Hi",
        &TextStyle {
            align: TextAlign::End,
            ..style(14.0)
        },
    );
    right.break_lines(Some(200.0));
    let x = |t: &TextLayout| t.lines()[0].left;
    assert!(x(&left) < 1.0);
    assert!(x(&centre) > 80.0 && x(&centre) < 120.0, "{}", x(&centre));
    assert!(x(&right) > 160.0, "{}", x(&right));
}

#[test]
fn hit_testing_maps_points_to_byte_offsets() {
    let mut t = layout("abc def", &style(20.0));
    t.break_lines(None);
    let (w, h) = t.size();
    assert_eq!(t.hit(-5.0, h / 2.0), 0);
    assert_eq!(t.hit(w + 50.0, h / 2.0), 7);
    let mid = t.hit(w / 2.0, h / 2.0);
    assert!((2..=5).contains(&mid), "{mid}");
    // Offsets always sit on a char boundary, even with multi-byte text.
    let t = layout("héllo wörld", &style(20.0));
    for i in 0..40 {
        let o = t.hit(i as f32 * 5.0, 5.0);
        assert!(t.text().is_char_boundary(o), "{o}");
    }
}

#[test]
fn hit_testing_picks_the_line_by_y() {
    let st = TextStyle {
        wrap: true,
        ..style(14.0)
    };
    let mut t = layout("aaaa bbbb cccc", &st);
    t.break_lines(Some(40.0));
    assert!(t.line_count() >= 2);
    let lines = t.lines();
    let last = lines.last().unwrap();
    let o = t.hit(1.0, (last.top + last.bottom) / 2.0);
    assert_eq!(o, last.text.start);
}

#[test]
fn glyph_runs_carry_the_font_size_and_variation_coords() {
    let t = layout(
        "Hello",
        &TextStyle {
            weight: 700.0,
            ..style(16.0)
        },
    );
    let runs = t.runs();
    assert_eq!(runs.len(), 1);
    let r = &runs[0];
    assert_eq!(r.size, 16.0);
    assert_eq!(r.glyphs.len(), 5);
    assert!(!r.coords.is_empty(), "a variable font has coords");
    assert!(r.glyphs.windows(2).all(|g| g[0].x < g[1].x));
    // The baseline is the same for every glyph of a line.
    assert!(r.glyphs.iter().all(|g| g.y == r.glyphs[0].y));
    assert!(r.glyphs[0].y > 8.0 && r.glyphs[0].y < 24.0);
}

#[test]
fn weight_and_width_change_the_shapes() {
    let w = |weight: f32, width: f32| {
        layout(
            "Library",
            &TextStyle {
                weight,
                width,
                ..style(16.0)
            },
        )
        .width()
    };
    assert!(w(800.0, 100.0) > w(400.0, 100.0), "bold is wider");
    assert!(w(400.0, 75.0) < w(400.0, 100.0), "condensed is narrower");
}

#[test]
fn tracking_and_line_height_apply() {
    let base = layout("Library", &style(16.0));
    let tracked = layout(
        "Library",
        &TextStyle {
            tracking: 0.1,
            ..style(16.0)
        },
    );
    assert!(tracked.width() > base.width() + 7.0 * 1.0);
    let tall = layout(
        "Library",
        &TextStyle {
            line_height: Some(2.0),
            ..style(16.0)
        },
    );
    assert!((tall.height() - 32.0).abs() < 0.5, "{}", tall.height());
}

#[test]
fn the_mono_family_is_monospaced_and_unknown_families_get_the_default() {
    let mono = |s: &str| {
        layout(
            s,
            &TextStyle {
                family: Arc::from("JetBrains Mono"),
                ..style(14.0)
            },
        )
        .width()
    };
    assert!((mono("iiii") - mono("MMMM")).abs() < 0.01);
    let unknown = layout(
        "Hello",
        &TextStyle {
            family: Arc::from("Nope"),
            ..style(14.0)
        },
    )
    .width();
    let noto = layout("Hello", &style(14.0)).width();
    assert_eq!(unknown, noto);
    let empty = layout(
        "Hello",
        &TextStyle {
            family: Arc::from(""),
            ..style(14.0)
        },
    )
    .width();
    assert_eq!(empty, noto);
}

#[test]
fn a_glyph_the_run_family_lacks_falls_back_to_another_bundled_family() {
    // Arrows and `·` come from whichever bundled family has them: no missing-glyph id (0).
    let t = layout(
        "a → b · c",
        &TextStyle {
            family: Arc::from("JetBrains Mono"),
            ..style(14.0)
        },
    );
    for r in t.runs() {
        assert!(r.glyphs.iter().all(|g| g.id != 0), "{r:?}");
    }
}

#[test]
fn empty_text_has_no_runs_and_no_width() {
    let t = layout("", &style(14.0));
    assert!(t.runs().is_empty());
    assert_eq!(t.width(), 0.0);
    assert!(
        t.height() > 0.0,
        "an empty line still has the font's height"
    );
    assert_eq!(t.hit(5.0, 5.0), 0);
}

#[test]
fn explicit_newlines_break_even_without_wrap() {
    let t = layout("a\nb", &style(14.0));
    assert_eq!(t.line_count(), 2);
}

#[test]
fn the_font_set_is_reusable_across_layouts() {
    let mut fonts = FontSet::bundled();
    let a = fonts.layout("Play", &style(14.0)).width();
    let _ = fonts.layout("Something else entirely", &style(30.0));
    let b = fonts.layout("Play", &style(14.0)).width();
    assert_eq!(a, b);
}

#[test]
fn truncated_text_with_trailing_spaces_measures_only_the_kept_lines() {
    let st = TextStyle {
        wrap: true,
        max_lines: 2,
        ..style(14.0)
    };
    let text = "alpha beta gamma delta   epsilon zeta   eta theta   iota kappa   ";
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout(text, &st);
    t.break_lines(Some(90.0));
    assert!(t.is_truncated());
    assert_eq!(t.line_count(), 2);
    let lines = t.lines();
    // The size is that of the two kept lines, not of the whole text.
    let widest = lines.iter().map(|l| l.width).fold(0.0, f32::max);
    assert!((t.width() - widest).abs() < 0.01, "{} {widest}", t.width());
    assert!((t.height() - lines[1].bottom).abs() < 0.01);
    assert!(t.width() <= 90.0 + 0.01);
    let mut free = fonts.layout(text, &TextStyle { max_lines: 0, ..st });
    free.break_lines(Some(90.0));
    assert!(t.height() < free.height());
}

fn one_line(size: f32) -> TextStyle {
    TextStyle {
        max_lines: 1,
        ..style(size)
    }
}

#[test]
fn one_line_text_wider_than_its_box_is_cut_with_an_ellipsis() {
    let text = "The Elder Scrolls IV: Oblivion Game of the Year Edition Deluxe";
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout(text, &one_line(14.0));
    t.ellipsize(&mut fonts, Some(120.0));
    assert!(t.is_truncated());
    assert!(t.text().ends_with('…'), "{:?}", t.text());
    assert!(text.starts_with(t.text().trim_end_matches('…')));
    assert_eq!(t.line_count(), 1);
    assert!(t.width() <= 120.0 + 0.01, "{}", t.width());
    // The longest cut that fits: the next word's first letter would not.
    let kept = t.text().trim_end_matches('…').len();
    let rest = &text[kept..];
    let skip = rest.len() - rest.trim_start().len();
    let next = rest.trim_start().chars().next().map_or(0, char::len_utf8);
    let mut longer = fonts.layout(
        &format!("{}…", &text[..kept + skip + next]),
        &one_line(14.0),
    );
    longer.break_lines(None);
    assert!(longer.width() > 120.0, "{}", longer.width());
    // A wider box gives the whole text back.
    t.ellipsize(&mut fonts, Some(2000.0));
    assert!(!t.is_truncated());
    assert_eq!(t.text(), text);
}

#[test]
fn one_line_text_that_fits_is_left_alone() {
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout("short", &one_line(14.0));
    t.ellipsize(&mut fonts, Some(200.0));
    assert!(!t.is_truncated());
    assert_eq!(t.text(), "short");
}

#[test]
fn one_line_text_without_spaces_is_cut_too() {
    let text = "Supercalifragilisticexpialidocious".repeat(3);
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout(&text, &one_line(14.0));
    t.ellipsize(&mut fonts, Some(80.0));
    assert!(t.is_truncated());
    assert!(t.text().ends_with('…'));
    assert!(t.width() <= 80.0 + 0.01, "{}", t.width());
}

#[test]
fn one_line_text_in_a_box_too_small_for_any_of_it_is_the_ellipsis() {
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout("Example Quest", &one_line(14.0));
    t.ellipsize(&mut fonts, Some(1.0));
    assert!(t.is_truncated());
    assert_eq!(t.text(), "…");
}

#[test]
fn one_line_text_without_a_line_limit_still_runs_past_its_box() {
    let text = "one two three four five six seven";
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout(text, &style(14.0));
    t.ellipsize(&mut fonts, Some(40.0));
    assert!(!t.is_truncated());
    assert_eq!(t.text(), text);
}

#[test]
fn a_very_long_one_line_text_is_cut_right() {
    let text = "Example Quest ".repeat(8_000);
    assert!(text.len() > 100_000);
    let mut fonts = FontSet::bundled();
    let mut t = fonts.layout(&text, &one_line(14.0));
    t.ellipsize(&mut fonts, Some(200.0));
    assert!(t.is_truncated());
    assert!(t.text().ends_with('…'), "{:?}", t.text());
    assert!(text.starts_with(t.text().trim_end_matches('…')));
    assert!(t.text().len() > 10, "{:?}", t.text());
    assert_eq!(t.line_count(), 1);
    assert!(t.width() <= 200.0 + 0.01, "{}", t.width());
}

/// What `text` keeps before its ellipsis in each box from 1 to 300 px wide.
fn kept_at_every_width(text: &str) -> Vec<String> {
    let mut fonts = FontSet::bundled();
    (1..300)
        .map(|w| {
            let mut t = fonts.layout(text, &one_line(14.0));
            t.ellipsize(&mut fonts, Some(w as f32));
            assert!(t.width() <= w as f32 + 0.01 || t.text() == "…", "{w}");
            t.text().trim_end_matches('…').to_owned()
        })
        .collect()
}

#[test]
fn a_cut_never_splits_a_combining_mark_from_its_letter() {
    let text = "e\u{301}".repeat(60);
    for kept in kept_at_every_width(&text) {
        assert!(!kept.ends_with('e'), "{kept:?}");
        assert_eq!(kept.chars().count() % 2, 0, "{kept:?}");
    }
}

#[test]
fn a_cut_never_splits_an_emoji_sequence_or_a_flag() {
    for seq in [
        "\u{1f469}\u{200d}\u{1f469}\u{200d}\u{1f467}",
        "\u{1f1e6}\u{1f1f2}",
    ] {
        let text = format!("Play {seq} together with friends and family tonight");
        let (start, end) = (5, 5 + seq.len());
        for kept in kept_at_every_width(&text) {
            assert!(
                kept.len() <= start || kept.len() >= end,
                "{seq:?} split: {kept:?}"
            );
            assert!(!kept.ends_with('\u{200d}'), "{kept:?}");
        }
    }
}

#[test]
fn a_one_line_text_with_newlines_shows_its_first_line_and_an_ellipsis() {
    let mut fonts = FontSet::bundled();
    for width in [40.0, 400.0, 4000.0] {
        let mut t = fonts.layout("First line\nsecond line\nthird", &one_line(14.0));
        t.ellipsize(&mut fonts, Some(width));
        assert_eq!(t.line_count(), 1, "{width}");
        assert!(t.is_truncated(), "{width}");
        assert!(t.text().ends_with('…'), "{width}: {:?}", t.text());
        assert!(!t.text().contains('\n'), "{width}: {:?}", t.text());
        assert!(t.width() <= width + 0.01, "{width}");
    }
    let mut t = fonts.layout("First line\nsecond line", &one_line(14.0));
    t.ellipsize(&mut fonts, Some(4000.0));
    assert_eq!(t.text(), "First line…");
}
