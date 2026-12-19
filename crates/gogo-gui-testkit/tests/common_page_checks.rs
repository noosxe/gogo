//! `sticking_out` and `unreadable` of `common`, tried on the inline plan page: they must
//! find nothing in a window that fits it and something in one far too narrow for it. A
//! checker gone blind would let every layout test that uses them pass.
//!
//! No window makes the plan card itself unreadable (its text wraps, it is never cut), so
//! `unreadable` is tried on the whole page, from the root, which has cut text at 100 px.

mod common;

use common::{lay_in, sticking_out, unreadable};
use gogo_gui_testkit::scenes::plan_page;
use gogo_skin::Mode;
use gogo_ui_layout::Viewport;

/// A pane width far below what the page needs.
const NARROW: f32 = 100.0;

#[test]
fn in_a_window_that_fits_the_page_nothing_sticks_out_or_is_unreadable() {
    let v = Viewport::new(640.0, 400.0);
    let (bound, card) = plan_page(gogo_skins::DEFAULT, Mode::Dark, v).expect("the plan page");
    let laid = lay_in(&bound, v);
    assert_eq!(sticking_out(&bound, &laid), Vec::<String>::new());
    assert_eq!(unreadable(&bound, &laid, card), Vec::<String>::new());
    assert_eq!(
        unreadable(&bound, &laid, bound.tree.root()),
        Vec::<String>::new()
    );
}

#[test]
fn in_a_window_far_too_narrow_something_sticks_out_and_something_is_unreadable() {
    let v = Viewport::new(NARROW, 400.0);
    let (bound, _) = plan_page(gogo_skins::DEFAULT, Mode::Dark, v).expect("the plan page");
    let laid = lay_in(&bound, v);
    assert!(
        !sticking_out(&bound, &laid).is_empty(),
        "nothing sticks out at {NARROW} px"
    );
    assert!(
        !unreadable(&bound, &laid, bound.tree.root()).is_empty(),
        "nothing is unreadable at {NARROW} px"
    );
}
