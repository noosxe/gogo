//! The Instrument skin's layout (issues #896, #1034): a highlighted table row's content
//! lines up with the other rows and with the header above them, and a switch says whether
//! it is on.

use gogo_gui_testkit::scenes::{LibraryFrame, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::expr::Scope as _;
use gogo_skin::{ArgValue, Binding, Bound, Mode, PopupContent, SkinPackage, UiState, Value};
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
    // Beside it, or in it: the app's switch is the whole line, its word too.
    f.tree
        .children(field)
        .iter()
        .chain(f.tree.children(id))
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
        // The two of Appearance and comfort, and the app's reporting switch.
        assert_eq!(switches.len(), 3, "{mode:?}: the three switches");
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

const TITLE: &str = "Example Quest";

fn instrument_skin() -> SkinPackage {
    built_in(gogo_skins::INSTRUMENT)
}

/// A copy of the record `value` with `field` set.
fn with(value: &Value, field: &str, to: Value) -> Value {
    let Value::Map(m) = value else {
        panic!("not a record")
    };
    let mut m = m.clone();
    m.insert(field.to_owned(), to);
    Value::Map(m)
}

fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    match value {
        Value::Map(m) => &m[name],
        other => panic!("not a record: {other:?}"),
    }
}

fn items(scope: &FixtureScope, name: &str) -> Vec<Value> {
    match scope.var(name) {
        Some(Value::List(l)) => l.clone(),
        other => panic!("{name} is {other:?}"),
    }
}

/// The `apps` route with one installed game, in `status`, and the queue's jobs for it:
/// each a kind and a state.
fn app(status: &str, jobs: &[(&str, &str)]) -> FixtureScope {
    let mut scope = route_scope("apps");
    let entry = items(&scope, "apps")[0].clone();
    let game = with(field(&entry, "game"), "status", Value::str(status));
    let job = items(&scope, "queue")[0].clone();
    let jobs = jobs
        .iter()
        .map(|&(kind, state)| {
            let job = with(&job, "game", game.clone());
            let job = with(&job, "kind", Value::str(kind));
            with(&job, "state", Value::str(state))
        })
        .collect();
    scope.set_var("apps", Value::List(vec![with(&entry, "game", game)]));
    scope.set_var("queue", Value::List(jobs));
    scope
}

fn bind(scope: &FixtureScope) -> Bound {
    let pkg = instrument_skin();
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope,
        ui: &ui,
        mode: Mode::Dark,
        default: None,
    };
    pkg.bind("apps", &binding).unwrap_or_else(|e| panic!("{e}"))
}

/// The accessible names of the buttons in view, in order.
fn buttons(bound: &Bound) -> Vec<String> {
    bound
        .tree
        .iter()
        .filter_map(|id| bound.tree.get(id))
        .filter(|n| matches!(n.a11y.role, Role::Button | Role::MenuButton))
        .filter_map(|n| n.a11y.name.clone())
        // The two for orphaned games are the page's, not a row's.
        .filter(|n| !n.contains("orphaned"))
        .collect()
}

/// What the row's menu offers: each entry's name, action and arguments.
fn menu(bound: &Bound) -> Vec<(String, &'static str, Vec<String>)> {
    let PopupContent::Menu(entries) = &bound.popups.first().expect("the menu").content else {
        panic!("not a menu")
    };
    entries
        .iter()
        .map(|e| {
            let call = bound
                .actions
                .get(e.action.expect("an action"))
                .expect("a call");
            let args = call
                .args
                .iter()
                .map(|a| match &a.value {
                    ArgValue::Value(v) => v.display(),
                    other => panic!("{other:?}"),
                })
                .collect();
            (e.name.clone(), call.spec.name, args)
        })
        .collect()
}

fn entry(name: &str, action: &'static str, args: &[&str]) -> (String, &'static str, Vec<String>) {
    (
        format!("{name} {TITLE}"),
        action,
        args.iter().map(|&a| a.to_owned()).collect(),
    )
}

#[test]
fn an_idle_apps_row_shows_five_actions_and_keeps_the_rest_in_its_menu() {
    let bound = bind(&app("ready", &[]));
    assert_eq!(
        buttons(&bound),
        [
            format!("Play {TITLE}"),
            format!("Details of {TITLE}"),
            format!("More actions for {TITLE}"),
            format!("Remove game {TITLE}"),
            format!("Remove game, keep settings: {TITLE}"),
        ]
    );
    // What each entry calls is what its button called.
    assert_eq!(
        menu(&bound),
        [
            entry("Open folder of", "game.open_folder", &[GAME_ID, "game"]),
            entry("Verify", "game.verify", &[GAME_ID]),
            entry("Run setup for", "game.setup", &[GAME_ID]),
            entry("Move", "game.move", &[GAME_ID, "chosen"]),
            entry(
                "Move to default folder:",
                "game.move",
                &[GAME_ID, "default"]
            ),
        ]
    );
}

#[test]
fn a_download_or_set_up_under_way_leaves_only_the_folder_in_the_menu() {
    let names = |scope: &FixtureScope| -> Vec<String> {
        menu(&bind(scope))
            .into_iter()
            .map(|(name, ..)| name)
            .collect()
    };
    let folder = [format!("Open folder of {TITLE}")];
    // The app says so in the queue, and leaves the installed game's status as it was.
    let kinds = [
        "download",
        "update",
        "setup",
        "dlc_add",
        "dlc_remove",
        "move",
        "verify",
        "rollback",
    ];
    for kind in kinds {
        for state in ["queued", "running", "paused"] {
            let scope = app("ready", &[(kind, state)]);
            assert_eq!(names(&scope), folder, "{kind} {state}");
        }
    }
    for status in ["downloading", "setting_up", "queued", "paused"] {
        assert_eq!(names(&app(status, &[])), folder, "{status}");
    }
    // A job that is over, or one that leaves the files alone, hides nothing.
    for job in [
        ("download", "done"),
        ("download", "failed"),
        ("setup", "cancelled"),
        ("verify", "done"),
        ("saves", "running"),
        ("snapshot", "running"),
        ("remove", "queued"),
    ] {
        assert_eq!(names(&app("ready", &[job])).len(), 5, "{job:?}");
    }
    // A job about no game, a runtime's install, is nobody's.
    let mut scope = app("ready", &[("download", "running")]);
    let job = items(&scope, "queue")[0].clone();
    scope.set_var("queue", Value::List(vec![with(&job, "game", Value::Null)]));
    assert_eq!(names(&scope).len(), 5);
    // Nor does another game's.
    let mut scope = app("ready", &[("download", "running")]);
    let job = items(&scope, "queue")[0].clone();
    let other = with(field(&job, "game"), "id", Value::str("another"));
    scope.set_var("queue", Value::List(vec![with(&job, "game", other)]));
    assert_eq!(names(&scope).len(), 5);
}

#[test]
fn the_buttons_of_a_row_of_cards_end_on_one_line_at_the_bottom() {
    for size in [(1280.0, 800.0), (640.0, 400.0)] {
        let f = sized(&route_scope("library"), size);
        // Each card's cell, and how far above the cell's bottom its last button ends.
        let cards: Vec<(f64, f64)> = f
            .tree
            .iter()
            .filter(|&id| f.tree.get(id).is_some_and(|n| n.item.is_some()))
            .filter_map(|cell| {
                let c = f.laid.rect(cell)?;
                let lowest = f
                    .tree
                    .iter()
                    .filter(|&id| {
                        f.tree.get(id).is_some_and(|n| n.a11y.role == Role::Button)
                            && std::iter::successors(f.tree.parent(id), |&i| f.tree.parent(i))
                                .any(|i| i == cell)
                    })
                    .filter_map(|id| f.laid.rect(id))
                    .map(|r| r.y1)
                    .reduce(f64::max)?;
                (c.height() > 0.0).then_some((c.y0, c.y1 - lowest))
            })
            .collect();
        assert!(cards.len() >= 3, "{size:?}: {} cards", cards.len());
        for &(row, below) in &cards {
            // The same distance under every card's keys, whatever the card says above them.
            assert!(
                (below - cards[0].1).abs() < 0.5,
                "{size:?}: the row at {row} has {below} px under a button: {cards:?}"
            );
        }
    }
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
