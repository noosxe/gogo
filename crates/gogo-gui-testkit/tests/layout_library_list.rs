//! The library's list view on every built-in skin (issues #923, #946 and #881): each row's
//! actions sit on one line inside the row, so none lies over the header or the next row,
//! everything in a cell (a status badge included) stays inside it, and the Game column
//! keeps room for a title. With a row for every status, with long titles and with a
//! transfer running or none.

mod common;

use common::with_update_state;
use gogo_contract::Status;
use gogo_gui_model::fixture::FixtureState;
use gogo_gui_testkit::FixtureScope;
use gogo_gui_testkit::scenes::{LibraryFrame, big_screen, settle};
use gogo_skin::expr::Scope;
use gogo_skin::{Binding, Mode, SkinPackage, UiState, Value};
use gogo_ui_ir::{NodeId, Role, Tree};
use gogo_ui_layout::Viewport;

/// The narrowest a Game column may get: room for a short title.
const GAME_COLUMN: f64 = 120.0;

/// Windows where the list has every column, and small ones where it leaves Size out. Tall
/// enough that every status row is in view. Between 800 and about 950 px wide the columns
/// are still wider than the row (issue #943).
fn viewports() -> [(&'static str, Viewport); 4] {
    [
        ("640 wide", Viewport::new(640.0, 1100.0)),
        ("big screen 1280x1900", big_screen((1280.0, 1900.0), 1.75)),
        ("960 wide", Viewport::new(960.0, 1100.0)),
        ("1280 wide", Viewport::new(1280.0, 1100.0)),
    ]
}

/// The shortest title the `long` data has.
const LONG: usize = 60;

fn title(game: &Value) -> &str {
    match game {
        Value::Map(m) => match m.get("title") {
            Some(Value::Str(t)) => t,
            other => panic!("a game's title is {other:?}"),
        },
        other => panic!("a game is {other:?}"),
    }
}

/// The library of the plain fixture or the `long` one (every title 60+ characters), one
/// game per status, with a transfer running or none.
fn scope(long: bool, transfer: bool) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route("library", None);
    if long {
        let data = FixtureState::Long.fixture(Some(12));
        for name in ["library", "library.stats", "queue.summary"] {
            let value = data
                .var(name)
                .unwrap_or_else(|| panic!("the long fixture has no `{name}`"));
            scope.set_var(name, value.clone());
        }
    }
    let Some(Value::List(games)) = scope.var("library").cloned() else {
        panic!("no library")
    };
    assert!(!games.is_empty(), "an empty library");
    if long {
        assert!(
            games.iter().all(|g| title(g).chars().count() >= LONG),
            "the long titles are short"
        );
    }
    let rows = Status::ALL
        .iter()
        .enumerate()
        .map(|(i, status)| {
            let Value::Map(mut game) = games[i % games.len()].clone() else {
                panic!("a game is not a map")
            };
            game.insert(
                "id".to_owned(),
                Value::str(format!("status-{}", status.name())),
            );
            game.insert("status".to_owned(), Value::str(status.name()));
            Value::Map(game)
        })
        .collect();
    scope.set_var("library", Value::List(rows));
    if !transfer {
        scope.set_field("queue.summary", "current", Value::Null);
    }
    scope
}

/// Whether the tree has a button whose name starts with `start`.
fn has_button(tree: &Tree, start: &str) -> bool {
    tree.iter().any(|id| {
        tree.get(id).is_some_and(|n| {
            n.a11y.role == Role::Button
                && n.a11y.name.as_deref().is_some_and(|n| n.starts_with(start))
        })
    })
}

/// The library with a row of status `update_available` that has an update hint, first,
/// so it is in view in a short window: the one row a download that stopped is offered on.
fn hinted_first(mut scope: FixtureScope) -> FixtureScope {
    let Some(Value::List(mut rows)) = scope.var("library").cloned() else {
        panic!("no library")
    };
    let hint = match FixtureScope::new().var("library") {
        Some(Value::List(games)) => match &games[0] {
            Value::Map(g) => g["update"].clone(),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let at = rows
        .iter()
        .position(|r| matches!(r, Value::Map(m) if m.get("status") == Some(&Value::str("update_available"))))
        .expect("a row that has an update");
    let mut row = rows.remove(at);
    if let Value::Map(m) = &mut row {
        m.insert("update".to_owned(), hint);
    }
    rows.insert(0, row);
    scope.set_var("library", Value::List(rows));
    scope
}

fn list_view(
    skin: gogo_skins::BuiltinSkin,
    mode: Mode,
    scope: &FixtureScope,
    v: Viewport,
) -> LibraryFrame {
    let package =
        SkinPackage::from_files(skin.name, skin.to_files()).unwrap_or_else(|r| panic!("{r}"));
    let mut ui = UiState::defaults(&package.manifest);
    ui.set(&package.manifest, "view", Value::str("list"))
        .unwrap_or_else(|e| panic!("{e}"));
    // As the window binds it: the skin is told the size it is laid out in.
    let mut scope = scope.clone();
    scope.set_area(v);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: package.manifest.drawn_mode(Some(mode)),
        default: None,
    };
    settle(&package, &binding, v, 0.0).unwrap_or_else(|e| panic!("{e}"))
}

fn below(tree: &Tree, id: NodeId, role: Role) -> Vec<NodeId> {
    tree.iter()
        .filter(|&k| {
            k != id
                && std::iter::successors(tree.parent(k), |&i| tree.parent(i)).any(|i| i == id)
                && tree.get(k).is_some_and(|n| n.a11y.role == role)
        })
        .collect()
}

/// What is wrong with the rows of the list's table.
fn problems(f: &LibraryFrame) -> Vec<String> {
    let (tree, laid) = (&f.tree, &f.laid);
    let key = |id: NodeId| tree.key(id).unwrap_or("?").to_owned();
    let Some(table) = tree
        .iter()
        .find(|&id| tree.get(id).is_some_and(|n| n.a11y.role == Role::Table))
    else {
        return vec!["no table".to_owned()];
    };
    let mut out = Vec::new();
    let mut rows = 0;
    for row in below(tree, table, Role::Row) {
        let buttons = below(tree, row, Role::Button);
        let r = laid.rect(row).expect("placed");
        if buttons.is_empty() || r.height() <= 0.0 {
            continue;
        }
        rows += 1;
        let top = laid.rect(buttons[0]).expect("placed").y0;
        for &b in &buttons {
            let br = laid.rect(b).expect("placed");
            if (br.y0 - top).abs() > 0.5 {
                out.push(format!("{}: on a second line", key(b)));
            }
            if br.y0 < r.y0 - 0.5 || br.y1 > r.y1 + 0.5 || br.x0 < r.x0 - 0.5 || br.x1 > r.x1 + 0.5
            {
                out.push(format!(
                    "{}: {:.0},{:.0}..{:.0},{:.0} is past its row {:.0},{:.0}..{:.0},{:.0}",
                    key(b),
                    br.x0,
                    br.y0,
                    br.x1,
                    br.y1,
                    r.x0,
                    r.y0,
                    r.x1,
                    r.y1
                ));
            }
        }
        // Everything in a cell, whatever its role, inside the cell's content box.
        for cell in below(tree, row, Role::Cell) {
            let c = laid.content(cell).expect("placed");
            for kid in tree.iter().filter(|&k| {
                k != cell
                    && std::iter::successors(tree.parent(k), |&i| tree.parent(i)).any(|i| i == cell)
            }) {
                let k = laid.rect(kid).expect("placed");
                if k.width() > 0.0 && (k.x0 < c.x0 - 0.5 || k.x1 > c.x1 + 0.5) {
                    out.push(format!(
                        "{}: {:.0}..{:.0} is past its cell's {:.0}..{:.0}",
                        key(kid),
                        k.x0,
                        k.x1,
                        c.x0,
                        c.x1
                    ));
                }
                if let Some(t) = laid.text(kid)
                    && t.width() > k.width() as f32 + 1.0
                {
                    out.push(format!("{}: text wider than its box", key(kid)));
                }
            }
        }
        if let Some(&game) = below(tree, row, Role::Cell).first() {
            let w = laid.rect(game).expect("placed").width();
            if w < GAME_COLUMN {
                out.push(format!("{}: the Game column is {w:.0} wide", key(game)));
            }
        }
    }
    if rows < Status::ALL.len() {
        out.push(format!("{rows} rows with actions, not one per status"));
    }
    out
}

fn check(skins: &[gogo_skins::BuiltinSkin]) {
    check_in(skins, "none");
}

/// [`check`] with every row's update stopped as `state` says: the longer keys have to
/// fit the row's one line too.
fn check_in(skins: &[gogo_skins::BuiltinSkin], state: &str) {
    let mut failed = Vec::new();
    let mut viewports = viewports().to_vec();
    if state != "none" {
        // Compact by its height alone.
        viewports.push(("1000x450", Viewport::new(1000.0, 450.0)));
    }
    for &skin in skins {
        for mode in [Mode::Dark, Mode::Light] {
            for long in [false, true] {
                for transfer in [true, false] {
                    let scope = with_update_state(&hinted_first(scope(long, transfer)), state);
                    for &(size, v) in &viewports {
                        let mut bad = problems(&list_view(skin, mode, &scope, v));
                        // Only a game with something to continue or finish has actions.
                        if state != "none" {
                            bad.retain(|b| !b.contains("rows with actions"));
                        }
                        // The stopped key is laid out, so the checks above ran over it.
                        if state != "none" {
                            let word = if state == "half_laid" {
                                "Finish"
                            } else {
                                "Continue"
                            };
                            let f = list_view(skin, mode, &scope, v);
                            if !has_button(&f.tree, &format!("{word} update of ")) {
                                bad.push(format!("no `{word} update of …` key"));
                            }
                        }
                        if !bad.is_empty() {
                            failed.push(format!(
                                "{} {mode:?} {size} long={long} transfer={transfer}: {}",
                                skin.name,
                                bad[..bad.len().min(3)].join("; ")
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn the_default_list_keeps_each_rows_actions_on_one_line_inside_the_row() {
    check(&[gogo_skins::default()]);
}

#[test]
fn the_instrument_and_slab_lists_keep_each_rows_actions_on_one_line_inside_the_row() {
    check(&[gogo_skins::INSTRUMENT, gogo_skins::SLAB]);
}

#[test]
fn a_stopped_updates_keys_stay_on_one_line_inside_the_row_in_every_skin() {
    for state in ["download_stopped", "half_laid"] {
        check_in(
            &[
                gogo_skins::default(),
                gogo_skins::INSTRUMENT,
                gogo_skins::SLAB,
            ],
            state,
        );
    }
}

#[test]
fn only_a_small_window_leaves_the_size_column_out() {
    for skin in [
        gogo_skins::default(),
        gogo_skins::INSTRUMENT,
        gogo_skins::SLAB,
    ] {
        // Short but wide enough: small by its height alone. Not among `viewports`, where
        // every status row has to be in view.
        let short = ("1000x450", Viewport::new(1000.0, 450.0));
        for (size, v) in viewports().into_iter().chain([short]) {
            let f = list_view(skin, Mode::Light, &scope(false, true), v);
            let table = f
                .tree
                .iter()
                .find(|&id| f.tree.get(id).is_some_and(|n| n.a11y.role == Role::Table))
                .expect("a table");
            let head = below(&f.tree, table, Role::Row)[0];
            let columns = below(&f.tree, head, Role::Cell).len();
            let small = v.width < 800.0 || v.height < 500.0;
            let want = if small { 3 } else { 4 };
            assert_eq!(columns, want, "{} {size}", skin.name);
        }
    }
}
