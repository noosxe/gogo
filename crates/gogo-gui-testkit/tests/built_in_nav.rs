//! The navigation of every built-in skin: choosing a page marks its entry without moving
//! any entry's label (issue #891).

mod common;

use common::{lay_in, page_at};
use gogo_gui_testkit::FixtureScope;
use gogo_skin::{Bound, Mode};
use gogo_ui_ir::Kind;
use gogo_ui_layout::{Laid, Viewport};

const ENTRIES: [&str; 3] = ["nav-library", "nav-queue", "nav-updates"];

/// Where the first text of the entry with this id starts and ends.
fn label(bound: &Bound, laid: &Laid, id: &str) -> (f64, f64) {
    let entry = bound.tree.by_name(id).unwrap_or_else(|| panic!("no {id}"));
    let mut nodes = vec![entry];
    while let Some(node) = nodes.pop() {
        if let Some(Kind::Text { .. }) = bound.tree.get(node).map(|n| &n.kind) {
            let rect = laid.rect(node).expect("a placed label");
            return (rect.x0, rect.x1);
        }
        nodes.extend(bound.tree.children(node).iter().rev());
    }
    panic!("{id} has no text")
}

#[test]
fn the_active_entry_does_not_move_a_label() {
    for skin in gogo_skins::builtin() {
        for viewport in [Viewport::new(1280.0, 800.0), Viewport::new(640.0, 400.0)] {
            let at = |route: &str| {
                let scope = FixtureScope::new().on(route, None);
                let bound = page_at(*skin, Mode::Dark, &scope, viewport);
                let laid = lay_in(&bound, viewport);
                ENTRIES.map(|id| label(&bound, &laid, id))
            };
            // `about` has no entry, so none of these is marked there.
            let unmarked = at("about");
            for route in ["library", "queue", "updates"] {
                assert_eq!(at(route), unmarked, "{}: {route}, {viewport:?}", skin.name);
            }
        }
    }
}
