//! The save notes (issue #1062): the Cloud saves page and the game page's Cloud saves tab
//! show the same `game.saves` notes in every built-in skin, and both wrap a long one.

mod common;

use common::{has_text, lay, page_at, page_in, sticking_out};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::Kind;
use gogo_ui_layout::Viewport;

const OLD_COPY: &str = "GOG's save locations couldn't be fetched: an older copy was used";
const ROLLED_BACK: &str =
    "The game was rolled back since the last sync: every difference needs a decision";
const PENDING: &str = "A push from an earlier run is still pending";

/// `scope` with the fixture game's `game.saves.notes` set to `notes`.
fn with_notes(mut scope: FixtureScope, notes: &[&str]) -> FixtureScope {
    let list = notes.iter().map(|n| Value::str(*n)).collect();
    scope.set_in_call("game.saves", GAME_ID, "notes", Value::List(list));
    scope
}

/// The game page's Cloud saves tab, bound for a window of `viewport`.
fn tab(skin: gogo_skins::BuiltinSkin, mode: Mode, notes: &[&str], viewport: Viewport) -> Bound {
    let mut scope = FixtureScope::new().on("game", Some(GAME_ID));
    scope.set_area(viewport);
    page_in(skin, mode, &with_notes(scope, notes), &[("tab", "saves")])
}

#[test]
fn the_tab_and_the_page_show_the_same_notes() {
    let wide = Viewport::new(1280.0, 800.0);
    let notes = [OLD_COPY, ROLLED_BACK, PENDING];
    for skin in gogo_skins::builtin() {
        for mode in [Mode::Light, Mode::Dark] {
            let saves = with_notes(FixtureScope::new().on("saves", None), &notes);
            let page = page_at(*skin, mode, &saves, wide);
            let tab = tab(*skin, mode, &notes, wide);
            for (place, b) in [("saves page", &page), ("game tab", &tab)] {
                for note in notes {
                    assert!(has_text(b, note), "{} {mode:?} {place}: {note}", skin.name);
                }
            }
        }
    }
}

#[test]
fn a_long_note_wraps_in_both_places_in_a_small_window() {
    let small = Viewport::new(640.0, 400.0);
    for skin in gogo_skins::builtin() {
        for mode in [Mode::Light, Mode::Dark] {
            let saves = with_notes(FixtureScope::new().on("saves", None), &[ROLLED_BACK]);
            let page = page_at(*skin, mode, &saves, small);
            let tab = tab(*skin, mode, &[ROLLED_BACK], small);
            for (place, b) in [("saves page", &page), ("game tab", &tab)] {
                let what = format!("{} {mode:?} {place}", skin.name);
                let laid = lay(b, 640.0, 400.0);
                // The page draws the fixture's other games' saves too.
                let id = b
                    .tree
                    .iter()
                    .find(|&id| {
                        matches!(b.tree.get(id).map(|n| &n.kind),
                            Some(Kind::Text { text, .. }) if &**text == ROLLED_BACK)
                    })
                    .unwrap_or_else(|| panic!("{what}: the note"));
                let text = laid.text(id).unwrap_or_else(|| panic!("{what}: laid out"));
                assert!(!text.is_truncated(), "{what}: the note is whole");
                let placed = laid.get(id).expect("placed").content;
                assert!(
                    f64::from(text.size().0) <= placed.width() + 0.5,
                    "{what}: the note fits its box"
                );
                assert_eq!(sticking_out(b, &laid), Vec::<String>::new(), "{what}");
            }
        }
    }
}
