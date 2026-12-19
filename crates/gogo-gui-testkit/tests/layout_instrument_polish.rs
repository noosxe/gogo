//! The Instrument skin's layout (issues #896, #1034): a highlighted table row's content
//! lines up with the other rows and with the header above them, and each fact is said
//! once.

use gogo_gui_testkit::scenes::{LibraryFrame, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::Mode;
use gogo_ui_ir::{Kind, Role};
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

fn route_scope(route: &str) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    scope
}

fn sized(scope: &FixtureScope, (w, h): (f32, f32)) -> LibraryFrame {
    settled_page(
        gogo_skins::INSTRUMENT,
        Mode::Light,
        scope,
        Viewport::new(w, h),
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

/// The texts of the node named `name`, and under it; none if the page has no such node.
fn texts_in(f: &LibraryFrame, name: &str) -> Vec<String> {
    let Some(top) = f.tree.by_name(name) else {
        return Vec::new();
    };
    f.tree
        .iter()
        .filter(|&id| std::iter::successors(Some(id), |&i| f.tree.parent(i)).any(|i| i == top))
        .filter_map(|id| match &f.tree.get(id)?.kind {
            Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Whether the text has a count followed by a word that starts with `word`, anywhere in
/// it: `3 active`, `Queue: 3 active`, `3 active · 2 queued`.
fn counts(text: &str, word: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    tokens.windows(2).any(|w| {
        !w[0].is_empty() && w[0].bytes().all(|b| b.is_ascii_digit()) && w[1].starts_with(word)
    })
}

/// The queue is said by the readout and the Queue badge, the account by the header's chip:
/// not again beside the readout or in the footer; and a ready card has no readout to say
/// "OK".
#[test]
fn each_fact_is_said_once() {
    assert!(counts("12 active", "active") && !counts("active", "active"));
    assert!(counts("Queue: 3 active", "active"));
    assert!(counts("3 active · 2 queued", "queued") && counts("3 active · 2 queued", "active"));
    for size in [(1280.0, 800.0), (640.0, 400.0)] {
        let f = sized(&route_scope("library"), size);
        let shell: Vec<String> = ["nav", "transfer", "keys"]
            .iter()
            .flat_map(|n| texts_in(&f, n))
            .collect();
        assert!(!shell.is_empty(), "{size:?}: no shell texts");
        for t in &shell {
            assert!(
                !counts(t, "active") && !counts(t, "queued"),
                "{size:?}: {t:?} says the queue again"
            );
        }
        // The footer is not drawn in a small window.
        let footer = texts_in(&f, "keys");
        assert!(
            size.0 < 800.0 || !footer.is_empty(),
            "{size:?}: no footer texts"
        );
        assert!(
            !footer.iter().any(|t| t.starts_with("Signed")),
            "{size:?}: the footer says the account: {footer:?}"
        );
        let page = texts_in(&f, "main");
        for gone in ["OK", "- - -", "inst."] {
            assert!(
                !page.iter().any(|t| t.eq_ignore_ascii_case(gone)),
                "{size:?}: {gone:?} is still drawn"
            );
        }
    }
}
