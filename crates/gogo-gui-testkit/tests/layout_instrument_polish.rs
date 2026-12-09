//! The Instrument skin's layout (issues #896, #1034): a highlighted table row's content
//! lines up with the other rows and with the header above them, and a switch says whether
//! it is on.

use gogo_gui_testkit::scenes::{LibraryFrame, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::Mode;
use gogo_ui_ir::{Kind, NodeId, Role};
use gogo_ui_layout::Viewport;

fn page(route: &str, mode: Mode) -> LibraryFrame {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    settled_page(
        gogo_skins::INSTRUMENT,
        mode,
        &scope,
        Viewport::new(1280.0, 800.0),
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

/// A row of a table: whether it is the header, whether it is highlighted, and the left
/// edge of the first thing in its first cell.
struct Line {
    head: bool,
    on: bool,
    edge: f64,
}

/// The rows of every table, a table's own rows together.
fn tables(f: &LibraryFrame) -> Vec<Vec<Line>> {
    let mut tables: Vec<(String, Vec<Line>)> = Vec::new();
    for row in f
        .tree
        .iter()
        .filter(|&id| f.tree.get(id).is_some_and(|n| n.a11y.role == Role::Row))
    {
        let Some(key) = f.tree.key(row) else { continue };
        let Some((table, last)) = key.rsplit_once('/') else {
            continue;
        };
        let Some(&cell) = f.tree.children(row).first() else {
            continue;
        };
        let Some(&kid) = f.tree.children(cell).first() else {
            continue;
        };
        let Some(r) = f.laid.rect(kid) else { continue };
        let line = Line {
            head: last == "head",
            on: f.tree.get(row).and_then(|n| n.a11y.selected) == Some(true),
            edge: r.x0,
        };
        match tables.iter_mut().find(|(t, _)| t == table) {
            Some((_, lines)) => lines.push(line),
            None => tables.push((table.to_owned(), vec![line])),
        }
    }
    tables.into_iter().map(|(_, l)| l).collect()
}

/// Issue #1034: the accent edge of the highlighted row (this machine's build) took 3 px of
/// the row, so its values sat to the right of the others, and a header sat left of every
/// row under it.
#[test]
fn a_highlighted_row_and_a_header_line_up_with_the_other_rows() {
    for mode in [Mode::Light, Mode::Dark] {
        let tables = tables(&page("game", mode));
        assert!(
            tables.iter().flatten().any(|l| l.on),
            "{mode:?}: no row is highlighted, so this checks nothing"
        );
        assert!(
            tables.iter().flatten().any(|l| l.head),
            "{mode:?}: no table has a header"
        );
        for lines in &tables {
            for l in lines {
                assert!(
                    (l.edge - lines[0].edge).abs() < 0.01,
                    "{mode:?}: edges {:?}",
                    lines.iter().map(|l| l.edge).collect::<Vec<_>>()
                );
            }
        }
    }
}

/// The word `On` or `Off` among the node's siblings, if any.
fn word_beside(f: &LibraryFrame, id: NodeId) -> Option<String> {
    let field = f.tree.parent(id)?;
    f.tree
        .children(field)
        .iter()
        .find_map(|&kid| match &f.tree.get(kid)?.kind {
            Kind::Text { text, .. }
                if text.eq_ignore_ascii_case("on") || text.eq_ignore_ascii_case("off") =>
            {
                Some(text.to_ascii_lowercase())
            }
            _ => None,
        })
}

#[test]
fn a_switch_says_on_or_off_beside_it() {
    for mode in [Mode::Light, Mode::Dark] {
        let f = page("settings", mode);
        let switches: Vec<NodeId> = f
            .tree
            .iter()
            .filter(|&id| f.tree.get(id).is_some_and(|n| n.a11y.role == Role::Switch))
            .collect();
        assert_eq!(switches.len(), 2, "{mode:?}: the two switches");
        for id in switches {
            let on = f
                .tree
                .get(id)
                .and_then(|n| n.a11y.checked)
                .expect("a state");
            let word = word_beside(&f, id).unwrap_or_else(|| panic!("{mode:?}: no word"));
            assert_eq!(word, if on { "on" } else { "off" }, "{mode:?}");
        }
    }
}
