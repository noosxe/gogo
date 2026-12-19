//! The buttons of a row of cards end on one line at the card's foot, on each built-in
//! skin, in a window as the app asks for it and in the smallest one (issues #895, #896,
//! #897). Each skin keeps its own rule for what "the foot" is.

mod common;

use common::{card_bottoms, library_frame};

/// A window as the app asks for it, and the smallest, where the skin is compact.
const SIZES: [(f32, f32); 2] = [(1280.0, 800.0), (640.0, 400.0)];

/// How far under its last button a card ends.
enum Foot {
    /// Within this band, whatever the card says above it: its own padding and border.
    Band(f64, f64),
    /// The same under every card's keys.
    Equal,
    /// Within a pixel of each other, and no key outside its card.
    SpreadAndContained,
}

/// What is wrong with the row of cards of `skin` in a window of `size`.
fn problems(skin: gogo_skins::BuiltinSkin, foot: &Foot, size: (f32, f32)) -> Vec<String> {
    let name = skin.name;
    let cards = card_bottoms(&library_frame(skin, "library", size));
    let mut out = Vec::new();
    if cards.len() < 3 {
        out.push(format!("{name} {size:?}: {} cards", cards.len()));
    }
    let gaps: Vec<f64> = cards.iter().map(|c| c.gap).collect();
    match foot {
        Foot::Band(least, most) => {
            for c in &cards {
                if !(*least..=*most).contains(&c.gap) {
                    out.push(format!(
                        "{name} {size:?}: the row at {} has {} px under a button",
                        c.top, c.gap
                    ));
                }
            }
        }
        Foot::Equal => {
            for c in &cards {
                if (c.gap - cards[0].gap).abs() >= 0.5 {
                    out.push(format!(
                        "{name} {size:?}: the row at {} has {} px under a button: {gaps:?}",
                        c.top, c.gap
                    ));
                }
            }
        }
        Foot::SpreadAndContained => {
            if cards.iter().any(|c| c.key_past_right) {
                out.push(format!("{name} {size:?}: a key runs past its card"));
            }
            let least = gaps.iter().copied().fold(f64::MAX, f64::min);
            let most = gaps.iter().copied().fold(f64::MIN, f64::max);
            if least < 0.0 {
                out.push(format!("{name} {size:?}: a key outside its card"));
            }
            if most - least >= 1.0 {
                out.push(format!("{name} {size:?}: {gaps:?}"));
            }
        }
    }
    out
}

#[test]
fn the_buttons_of_a_row_of_cards_end_on_one_line_at_the_bottom() {
    let mut failed = Vec::new();
    for (skin, foot) in [
        (gogo_skins::DEFAULT, Foot::Band(12.0, 14.0)),
        (gogo_skins::INSTRUMENT, Foot::Equal),
        (gogo_skins::SLAB, Foot::SpreadAndContained),
    ] {
        for size in SIZES {
            failed.extend(problems(skin, &foot, size));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `card_bottoms` finds a key past its card's right edge and the gap under the keys, and
/// reports nothing for a page with no cards: a blind one would pass every skin.
#[test]
fn card_bottoms_sees_the_gap_under_the_keys_and_a_key_past_its_card() {
    let page = library_frame(gogo_skins::SLAB, "library", (1280.0, 800.0));
    let cards = card_bottoms(&page);
    assert!(cards.len() >= 3, "{} cards", cards.len());
    assert!(cards.iter().all(|c| c.gap > 0.0 && !c.key_past_right));
    // The same page as a lone strip with no room for the keys: they overflow their cards.
    let narrow = card_bottoms(&library_frame(gogo_skins::SLAB, "library", (60.0, 400.0)));
    assert!(
        narrow.iter().any(|c| c.key_past_right),
        "no key past its card in a 60 px window: {} cards",
        narrow.len()
    );
    // A page with no card in it has no bottoms.
    assert!(card_bottoms(&library_frame(gogo_skins::SLAB, "about", (1280.0, 800.0))).is_empty());
}
