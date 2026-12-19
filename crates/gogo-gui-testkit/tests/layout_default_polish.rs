//! The Default skin's layout (issue #895): one scale of headings, the same in a small
//! window; the library's counts and view choice on one row; the removes of an installed
//! app's row, marked and at the row's far end.

mod common;

use common::apps::{TITLE, app};
use gogo_gui_testkit::scenes::{LibraryFrame, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::{Mode, TokenValue, Value};
use gogo_ui_ir::{Color, Kind, NodeId};
use gogo_ui_layout::Viewport;

/// A window as the app asks for it, and the smallest, where the skin is compact.
const SIZES: [(f32, f32); 2] = [(1280.0, 800.0), (640.0, 400.0)];

fn on(route: &str) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    scope
}

fn frame(scope: &FixtureScope, (w, h): (f32, f32)) -> LibraryFrame {
    let viewport = Viewport::new(w, h);
    settled_page(gogo_skins::DEFAULT, Mode::Light, scope, viewport)
        .unwrap_or_else(|e| panic!("{e}"))
}

/// Whether the node is the one named `name`, or under it.
fn within(f: &LibraryFrame, id: NodeId, name: &str) -> bool {
    let top = f.tree.by_name(name).unwrap_or_else(|| panic!("no {name}"));
    std::iter::successors(Some(id), |&i| f.tree.parent(i)).any(|i| i == top)
}

/// The sizes the route's own texts that read `word` are drawn at: the shell's navigation
/// says some of the same words.
fn sizes(f: &LibraryFrame, word: &str) -> Vec<f32> {
    f.tree
        .iter()
        .filter(|&id| within(f, id, "main"))
        .filter_map(|id| match &f.tree.get(id)?.kind {
            Kind::Text { text, style } if text == word => Some(style.size),
            _ => None,
        })
        .collect()
}

#[test]
fn every_heading_is_on_one_scale_in_a_small_window_too() {
    let signed_out = {
        let mut scope = on("sign-in");
        scope.set_field("account", "signed_in", Value::Bool(false));
        scope
    };
    // The route, a heading on it, and its size: page 28, section 18, item 14, label 12.
    let headings = [
        (on("library"), "Library", 28.0),
        (on("queue"), "Queue", 28.0),
        (on("updates"), "Updates", 28.0),
        (on("saves"), "Cloud saves", 28.0),
        (on("apps"), "Installed apps", 28.0),
        (on("runtimes"), "Runtimes", 28.0),
        (on("doctor"), "Doctor", 28.0),
        (on("settings"), "Settings", 28.0),
        (on("about"), "About gogo", 28.0),
        (on("game"), "Example Quest", 28.0),
        (on("runtimes"), "Renderers", 18.0),
        (on("sign-in"), "Signed in", 18.0),
        (signed_out, "Sign in to GOG", 18.0),
        (on("apps"), "Example Quest", 14.0),
        (on("runtimes"), "proton-9", 14.0),
        (on("settings"), "DOWNLOADS", 12.0),
    ];
    for size in SIZES {
        for (scope, word, expected) in &headings {
            let found = sizes(&frame(scope, size), word);
            assert_eq!(
                found.first(),
                Some(expected),
                "{word} at {size:?}: {found:?}"
            );
        }
    }
}

/// Where the route's content ends, inside its padding and the scrollbar's gutter.
fn content_end(f: &LibraryFrame) -> f64 {
    let outlet = f
        .tree
        .iter()
        .find(|&id| f.tree.key(id).is_some_and(|k| k.ends_with("/outlet.0")))
        .expect("the outlet");
    f.laid.content(outlet).expect("placed").x1
}

#[test]
fn the_librarys_counts_and_view_choice_share_a_row() {
    for size in SIZES {
        let f = frame(&on("library"), size);
        let rect = |name: &str| {
            let id = f.tree.by_name(name).unwrap_or_else(|| panic!("no {name}"));
            f.laid.rect(id).expect("placed")
        };
        let (counts, grid, list) = (rect("stats"), rect("view-grid"), rect("view-list"));
        for choice in [grid, list] {
            let middle = (choice.y0 + choice.y1) / 2.0;
            assert!(
                counts.y0 < middle && middle < counts.y1.max(choice.y1),
                "{size:?}: counts {counts:?}, choice {choice:?}"
            );
        }
        assert!(counts.x1 <= grid.x0 && grid.x1 <= list.x0, "{size:?}");
        let right = content_end(&f);
        assert!(
            (list.x1 - right).abs() < 0.5,
            "{size:?}: {} {right}",
            list.x1
        );
    }
}

#[test]
fn the_removes_stay_marked_and_at_the_rows_far_end_at_every_size() {
    let pkg = built_in(gogo_skins::DEFAULT);
    let Some(TokenValue::Colour(error)) = pkg.tokens[&Mode::Light].get("error").map(|t| &t.value)
    else {
        panic!("no error colour")
    };
    let error = Color([error.r, error.g, error.b, error.a]);
    for size in SIZES {
        let f = frame(&app("ready", &[]), size);
        let named = |name: String| {
            f.tree
                .iter()
                .find(|&id| {
                    f.tree
                        .get(id)
                        .is_some_and(|n| n.a11y.name.as_deref() == Some(name.as_str()))
                })
                .unwrap_or_else(|| panic!("no {name}"))
        };
        let rect = |id: NodeId| f.laid.rect(id).expect("placed");
        let removes = [
            named(format!("Remove game {TITLE}")),
            named(format!("Remove game, keep settings: {TITLE}")),
        ];
        for id in removes {
            let border = f.tree.get(id).expect("a node").paint.border[0];
            assert_eq!(border.map(|s| s.color), Some(error), "{size:?}");
        }
        // Every action is inside the page, and the removes end where the row does.
        let more = rect(named(format!("More actions for {TITLE}")));
        let last = rect(removes[1]);
        let end = content_end(&f);
        assert!(
            more.x1 <= end && last.x1 <= end,
            "{size:?}: {} {} {end}",
            more.x1,
            last.x1
        );
        // The button's row of removes, the row of actions, and the card around it.
        let card = std::iter::successors(Some(removes[1]), |&i| f.tree.parent(i))
            .nth(3)
            .expect("the card");
        let row_end = f.laid.content(card).expect("placed").x1;
        assert!(
            (row_end - last.x1).abs() < 0.5,
            "{size:?}: the last button ends at {}, its row at {row_end}",
            last.x1
        );
        let first = rect(removes[0]);
        assert!(
            first.y0 >= more.y1 || first.x0 >= more.x1 + 12.0,
            "{size:?}: {first:?} beside {more:?}"
        );
    }
}
