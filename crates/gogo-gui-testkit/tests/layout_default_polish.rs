//! The Default skin's layout (issue #895): one scale of headings, the same in a small
//! window.

use gogo_gui_testkit::scenes::{LibraryFrame, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::{Mode, Value};
use gogo_ui_ir::{Kind, NodeId};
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
