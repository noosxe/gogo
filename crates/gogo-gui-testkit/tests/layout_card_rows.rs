//! Cards side by side in one row are top-aligned (issue #1113): a one-line card does not
//! float in the middle beside a two-line one. Every route and game tab on each built-in
//! skin, in a window, in compact and in big screen.

mod common;

use common::{game_scope, lay_in, page_in};
use gogo_gui_testkit::{FixtureScope, GAME_ID, scenes};
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::{Direction, Display};
use gogo_ui_layout::{Laid, Viewport};

const ROUTES: [&str; 10] = [
    "library", "game", "queue", "updates", "settings", "saves", "apps", "runtimes", "doctor",
    "about",
];

const TABS: [&str; 7] = [
    "overview",
    "builds",
    "dlc",
    "saves",
    "snapshots",
    "setup",
    "files",
];

fn viewports() -> [(&'static str, Viewport); 3] {
    [
        ("640x400", Viewport::new(640.0, 400.0)),
        ("1280x800", Viewport::new(1280.0, 800.0)),
        ("big screen", scenes::big_screen((1280.0, 800.0), 1.75)),
    ]
}

/// The game with its saves not checked yet and a missing DLC: one card of the row has a
/// line more than its neighbours.
fn unchecked() -> FixtureScope {
    let mut scope = game_scope();
    scope.set_in_call("game.saves", GAME_ID, "state", Value::str("unchecked"));
    scope.set_in_call("game.saves", GAME_ID, "last_sync", Value::Num(1.7e9));
    scope
}

fn painted(b: &Bound, id: gogo_ui_ir::NodeId) -> bool {
    b.tree
        .get(id)
        .is_some_and(|n| n.paint.fill.is_some() || n.paint.border.iter().any(Option::is_some))
}

/// Boxes of one row, both painted, side by side, of different heights, whose tops differ.
fn floating(b: &Bound, l: &Laid) -> Vec<String> {
    let mut out = Vec::new();
    for row in b.tree.iter() {
        let Some(n) = b.tree.get(row) else { continue };
        if n.layout.display != Display::Flex || n.layout.direction != Direction::Row {
            continue;
        }
        let kids: Vec<_> = b
            .tree
            .children(row)
            .iter()
            .copied()
            .filter(|&k| painted(b, k))
            // A row of buttons is a toolbar, not cards.
            .filter(|&k| {
                b.tree
                    .get(k)
                    .is_some_and(|n| n.a11y.role != gogo_ui_ir::Role::Button)
            })
            .filter_map(|k| Some((k, l.rect(k)?)))
            .filter(|(_, r)| r.width() > 8.0 && r.height() > 8.0)
            .collect();
        for (i, (a, ra)) in kids.iter().enumerate() {
            for (c, rc) in &kids[i + 1..] {
                let beside = ra.y0 < rc.y1 && rc.y0 < ra.y1;
                // A card taller than a button is not a control row's item.
                let cards = ra.height() > 40.0 && rc.height() > 40.0;
                if beside
                    && cards
                    && (ra.height() - rc.height()).abs() > 0.5
                    && (ra.y0 - rc.y0).abs() > 0.5
                {
                    out.push(format!(
                        "{} and {}: tops {:.0} and {:.0}, heights {:.0} and {:.0}",
                        b.tree.key(*a).unwrap_or("?"),
                        b.tree.key(*c).unwrap_or("?"),
                        ra.y0,
                        rc.y0,
                        ra.height(),
                        rc.height()
                    ));
                }
            }
        }
    }
    out
}

#[test]
fn cards_in_a_row_share_their_top_edge() {
    let mut bad = Vec::new();
    for skin in gogo_skins::builtin() {
        for mode in [Mode::Dark, Mode::Light] {
            for (size, vp) in viewports() {
                for route in ROUTES {
                    let mut scope = unchecked();
                    scope.set_route(route, (route == "game").then_some(GAME_ID));
                    scope.set_area(vp);
                    let tabs: &[&str] = if route == "game" {
                        &TABS
                    } else {
                        &["overview"]
                    };
                    for tab in tabs {
                        let b = page_in(*skin, mode, &scope, &[("tab", tab)]);
                        let l = lay_in(&b, vp);
                        bad.extend(
                            floating(&b, &l).into_iter().map(|m| {
                                format!("{} {mode:?} {size} {route} {tab}: {m}", skin.name)
                            }),
                        );
                    }
                }
            }
        }
    }
    bad.sort();
    bad.dedup();
    assert!(
        bad.is_empty(),
        "{} found:\n{}",
        bad.len(),
        bad[..bad.len().min(12)].join("\n")
    );
}
