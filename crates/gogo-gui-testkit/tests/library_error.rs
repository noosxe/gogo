//! The library page after its read failed, on every built-in skin (issue #925): it says
//! so and offers Try again in place of the empty-library text, and that row stays inside
//! the page and readable, dark and light, narrow and wide. A failed read of the installed
//! games (issue #958) is said by the same row.

mod common;

use common::{lay, page_in, sticking_out, unreadable};
use gogo_gui_model::fixture::FixtureState;
use gogo_gui_testkit::FixtureScope;
use gogo_skin::ir::Kind;
use gogo_skin::{Bound, Mode};
use gogo_ui_ir::NodeId;

const SAID: &str = "The library could not be read. Try again.";
const UNREAD_INSTALLED: &str = "The installed games could not be read";

/// The library route over the fixture's error state: no games, the read failed.
fn scope() -> FixtureScope {
    let data = FixtureState::Error.fixture(None);
    let mut scope = FixtureScope::new();
    scope.set_route("library", None);
    for name in ["library", "library.stats"] {
        let value = data
            .var(name)
            .unwrap_or_else(|| panic!("the error fixture has no `{name}`"));
        scope.set_var(name, value.clone());
    }
    scope
}

/// Every text drawn and every accessible name.
fn words(bound: &Bound) -> Vec<String> {
    let tree = &bound.tree;
    let mut out = Vec::new();
    for node in tree.iter().filter_map(|id| tree.get(id)) {
        if let Kind::Text { text, .. } = &node.kind {
            out.push(text.to_string());
        }
        if let Some(name) = &node.a11y.name {
            out.push(name.to_string());
        }
    }
    out
}

/// The row that says `said`: the parent of its text.
fn row(bound: &Bound, said: &str) -> NodeId {
    let tree = &bound.tree;
    let text = tree
        .iter()
        .find(|&id| {
            tree.get(id)
                .is_some_and(|n| matches!(&n.kind, Kind::Text { text, .. } if *text == said))
        })
        .expect("the error's text");
    tree.parent(text).expect("its row")
}

#[test]
fn a_failed_read_says_so_with_try_again_in_place_of_the_empty_text() {
    says_with_try_again(&scope(), SAID);
}

#[test]
fn a_failed_read_of_the_installed_games_says_so_with_try_again() {
    let mut scope = scope();
    scope.set_field(
        "library.stats",
        "error",
        gogo_skin::Value::str(UNREAD_INSTALLED),
    );
    says_with_try_again(&scope, &format!("{UNREAD_INSTALLED}. Try again."));
}

/// On every skin, dark and light, `said` and Try again show in place of the empty text,
/// inside the page and readable at 640 and 1280.
fn says_with_try_again(scope: &FixtureScope, said_row: &str) {
    for skin in [
        gogo_skins::DEFAULT,
        gogo_skins::INSTRUMENT,
        gogo_skins::SLAB,
    ] {
        for mode in [Mode::Dark, Mode::Light] {
            let at = format!("{} {mode:?}", skin.name);
            let bound = page_in(skin, mode, scope, &[]);
            let said = words(&bound);
            assert!(said.iter().any(|w| w == said_row), "{at}: {said:?}");
            assert!(said.iter().any(|w| w == "Try again"), "{at}: {said:?}");
            assert!(
                !said.iter().any(|w| w.starts_with("No games yet")),
                "{at}: {said:?}"
            );
            let row = row(&bound, said_row);
            for (w, h) in [(640.0, 800.0), (1280.0, 800.0)] {
                let laid = lay(&bound, w, h);
                // Only the row's own: slab's header already sticks out at 640.
                let key = bound.tree.key(row).expect("a key");
                let out: Vec<_> = sticking_out(&bound, &laid)
                    .into_iter()
                    .filter(|o| {
                        o.starts_with(&format!("{key}:")) || o.starts_with(&format!("{key}/"))
                    })
                    .collect();
                assert!(out.is_empty(), "{at} at {w}: {out:?}");
                let cut = unreadable(&bound, &laid, row);
                assert!(cut.is_empty(), "{at} at {w}: {cut:?}");
            }
        }
    }
}

#[test]
fn an_empty_library_that_was_read_keeps_its_text() {
    let mut scope = scope();
    scope.set_field("library.stats", "error", gogo_skin::Value::Null);
    for skin in [
        gogo_skins::DEFAULT,
        gogo_skins::INSTRUMENT,
        gogo_skins::SLAB,
    ] {
        let bound = page_in(skin, Mode::Dark, &scope, &[]);
        let said = words(&bound);
        assert!(
            said.iter().any(|w| w.starts_with("No games yet")),
            "{}: {said:?}",
            skin.name
        );
        assert!(
            !said.iter().any(|w| w == "Try again"),
            "{}: {said:?}",
            skin.name
        );
    }
}
