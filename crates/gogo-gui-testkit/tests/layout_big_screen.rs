//! The Default skin's game page, library and settings in big screen (issue #882): each
//! page reflows into the narrower zoomed pane instead of clipping. Nothing sticks out of
//! the pane's content box, no text is cut, siblings don't overlap, and the library grid
//! has fewer, larger cards. Checked in both modes, with long titles, and in a normal
//! window for comparison.

mod common;

use gogo_gui_testkit::scenes::{LibraryFrame, big_screen, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::expr::Scope;
use gogo_skin::{Mode, Value};
use gogo_ui_ir::{NodeId, Role, Tree};
use gogo_ui_layout::Viewport;

/// Big screen at the review's window, at the smallest window that still zooms (1.35),
/// and the normal window.
fn viewports() -> [(&'static str, Viewport); 3] {
    [
        ("big screen 1280x800", big_screen((1280.0, 800.0), 1.75)),
        ("big screen 960x600", big_screen((960.0, 600.0), 1.35)),
        ("1280x800", Viewport::new(1280.0, 800.0)),
    ]
}

const LONG_TITLE: &str = "The Elder Scrolls IV: Oblivion Game of the Year Edition Deluxe";

/// The fixture on `route`, with the game's title (on the game page and in the first
/// library card) `long` or as it is.
fn scope_on(route: &str, long: bool) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    if long {
        scope.set_in_call("game", GAME_ID, "title", Value::str(LONG_TITLE));
        let Some(Value::List(mut games)) = scope.var("library").cloned() else {
            panic!("no library")
        };
        let Some(Value::Map(first)) = games.first_mut() else {
            panic!("an empty library")
        };
        first.insert("title".to_owned(), Value::str(LONG_TITLE));
        scope.set_var("library", Value::List(games));
    }
    scope
}

fn frame(route: &str, mode: Mode, long: bool, viewport: Viewport) -> LibraryFrame {
    settled_page(
        gogo_skins::default(),
        mode,
        &scope_on(route, long),
        viewport,
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

fn outlet(tree: &Tree) -> NodeId {
    tree.iter()
        .find(|&id| tree.key(id).is_some_and(|k| k.ends_with("/outlet.0")))
        .expect("the outlet")
}

fn under(tree: &Tree, id: NodeId, top: NodeId) -> bool {
    std::iter::successors(Some(id), |&i| tree.parent(i)).any(|i| i == top)
}

fn in_table(tree: &Tree, id: NodeId) -> bool {
    std::iter::successors(tree.parent(id), |&i| tree.parent(i))
        .any(|i| tree.get(i).is_some_and(|n| n.a11y.role == Role::Table))
}

/// What is wrong with the page under the outlet: nodes past its content box (the pane
/// less the scrollbar gutter and the padding), text that is cut or wider than its box,
/// a child past its parent, siblings that overlap, and a library card taller than its
/// cell. A long title cut at a card's two lines is meant.
fn problems(f: &LibraryFrame) -> Vec<String> {
    let (tree, laid) = (&f.tree, &f.laid);
    let key = |id: NodeId| tree.key(id).unwrap_or("?").to_owned();
    let top = outlet(tree);
    let pane = laid.content(top).expect("placed");
    let mut out = Vec::new();
    for id in tree.iter().filter(|&id| id != top && under(tree, id, top)) {
        let r = laid.rect(id).expect("placed");
        if r.width() <= 0.0 {
            continue;
        }
        if r.x1 > pane.x1 + 0.5 || r.x0 < pane.x0 - 0.5 {
            out.push(format!(
                "{}: {:.0}..{:.0} is past the pane",
                key(id),
                r.x0,
                r.x1
            ));
        }
        if let Some(t) = laid.text(id) {
            let card_title = matches!(&tree.get(id).expect("a node").kind,
                gogo_ui_ir::Kind::Text { text, .. } if text == LONG_TITLE)
                && tree.key(id).is_some_and(|k| k.contains("/i#"));
            if (t.is_truncated() && !card_title) || t.width() > r.width() as f32 + 1.0 {
                out.push(format!("{}: text is cut", key(id)));
            }
        }
        // A table cell's text may run into the cell's padding (the Builds table, #905),
        // which is not this page's reflow.
        if let Some(p) = tree.parent(id).filter(|_| !in_table(tree, id))
            && let Some(pc) = laid.rect(p)
            && (r.x1 > pc.x1 + 0.5 || r.x0 < pc.x0 - 0.5)
        {
            out.push(format!("{} sticks out of {}", key(id), key(p)));
        }
        if tree.get(id).is_some_and(|n| n.a11y.role == Role::ListItem) {
            for kid in tree.iter().filter(|&k| k != id && under(tree, k, id)) {
                let kr = laid.rect(kid).expect("placed");
                if kr.height() > 0.0 && kr.y1 > r.y1 + 0.5 {
                    out.push(format!("{} is cut at the card's foot", key(kid)));
                }
            }
        }
        let kids = tree.children(id);
        for (i, &a) in kids.iter().enumerate() {
            for &b in &kids[i + 1..] {
                let (ra, rb) = (laid.rect(a).expect("placed"), laid.rect(b).expect("placed"));
                let (dx, dy) = (
                    ra.x1.min(rb.x1) - ra.x0.max(rb.x0),
                    ra.y1.min(rb.y1) - ra.y0.max(rb.y0),
                );
                if dx > 0.5 && dy > 0.5 {
                    out.push(format!("{} overlaps {}", key(a), key(b)));
                }
            }
        }
    }
    out
}

fn check(route: &str) {
    let mut failed = Vec::new();
    for mode in [Mode::Light, Mode::Dark] {
        for long in [false, true] {
            for (size, viewport) in viewports() {
                let bad = problems(&frame(route, mode, long, viewport));
                if !bad.is_empty() {
                    let first = bad[..bad.len().min(4)].join("; ");
                    failed.push(format!(
                        "{route} {mode:?} {size}{}: {} problems, first: {first}",
                        if long { " long title" } else { "" },
                        bad.len()
                    ));
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn the_game_page_reflows_in_big_screen() {
    check("game");
}

#[test]
fn the_library_reflows_in_big_screen() {
    check("library");
}

#[test]
fn settings_reflow_in_big_screen() {
    check("settings");
}

/// The library grid's columns and the width of its first card.
fn grid(f: &LibraryFrame) -> (u32, f64) {
    let list = f.tree.by_name("grid").expect("the grid");
    let fit = f.tree.get(list).and_then(|n| n.fit).expect("fitted");
    let card = f
        .tree
        .iter()
        .find(|&id| {
            f.tree
                .get(id)
                .is_some_and(|n| n.a11y.role == Role::ListItem)
        })
        .expect("a card");
    (fit.columns, f.laid.rect(card).expect("placed").width())
}

#[test]
fn big_screen_has_fewer_larger_cards_and_a_wide_window_keeps_four() {
    let at = |viewport| grid(&frame("library", Mode::Light, false, viewport));
    let (columns, width) = at(big_screen((1280.0, 800.0), 1.75));
    assert_eq!(columns, 2);
    // Larger on the screen than a card of the normal window at 1280x800.
    let (normal_columns, normal_width) = at(Viewport::new(1280.0, 800.0));
    assert_eq!(normal_columns, 4);
    assert!(
        width * 1.75 > normal_width,
        "{width} × 1.75 vs {normal_width}"
    );
    assert_eq!(at(big_screen((960.0, 600.0), 1.35)).0, 1);
}

#[test]
fn each_setting_reads_as_one_named_group() {
    let f = frame(
        "settings",
        Mode::Light,
        false,
        big_screen((1280.0, 800.0), 1.75),
    );
    let all = f.tree.by_name("all").expect("the settings card");
    let groups: Vec<String> = f
        .tree
        .iter()
        .filter(|&id| id != all && under(&f.tree, id, all))
        .filter_map(|id| {
            let a = &f.tree.get(id)?.a11y;
            (a.role == Role::Group).then(|| a.name.clone().unwrap_or_default())
        })
        .collect();
    let Some(Value::List(settings)) = FixtureScope::new().var("settings").cloned() else {
        panic!("no settings")
    };
    assert_eq!(groups.len(), settings.len(), "{groups:?}");
    for (name, s) in groups.iter().zip(&settings) {
        let Value::Map(s) = s else {
            panic!("a setting")
        };
        for field in ["key", "value", "source", "description"] {
            let v = match s.get(field) {
                Some(Value::Str(t)) => t.to_string(),
                Some(Value::Num(n)) => n.to_string(),
                Some(Value::Bool(b)) => b.to_string(),
                _ => continue,
            };
            assert!(name.contains(&v), "{name:?} lacks its {field} {v:?}");
        }
    }
}
