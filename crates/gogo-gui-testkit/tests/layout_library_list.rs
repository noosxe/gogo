//! The library's list view on every built-in skin (issue #923): each row's actions sit on
//! one line inside the row, so none lies over the header or the next row, and the Game
//! column keeps room for a title, with long titles and with a transfer running or none.

use gogo_gui_model::fixture::FixtureState;
use gogo_gui_testkit::FixtureScope;
use gogo_gui_testkit::scenes::{LibraryFrame, settle};
use gogo_skin::{Binding, Mode, SkinPackage, UiState, Value};
use gogo_ui_ir::{NodeId, Role, Tree};
use gogo_ui_layout::Viewport;

/// The narrowest a Game column may get: room for a short title.
const GAME_COLUMN: f64 = 120.0;

/// The window sizes whose pane holds every skin's fixed columns. Narrower, at 640 px and
/// in big screen, the columns are wider than the row on every skin and a column width
/// can't fix that: issue #943.
fn viewports() -> [(&'static str, Viewport); 2] {
    [
        ("960x600", Viewport::new(960.0, 600.0)),
        ("1280x800", Viewport::new(1280.0, 800.0)),
    ]
}

/// The library in `state`'s data (the plain fixture or the `long` one, every title 60+
/// characters), with a transfer running or none.
fn scope(long: bool, transfer: bool) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route("library", None);
    if long {
        let data = FixtureState::Long.fixture(Some(12));
        for name in ["library", "library.stats", "queue.summary"] {
            if let Some(value) = data.var(name) {
                scope.set_var(name, value.clone());
            }
        }
    }
    if !transfer {
        scope.set_field("queue.summary", "current", Value::Null);
    }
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
    let binding = Binding {
        scope,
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
        for cell in below(tree, row, Role::Cell) {
            let c = laid.rect(cell).expect("placed");
            for kid in
                below(tree, cell, Role::Generic)
                    .into_iter()
                    .chain(below(tree, cell, Role::Button))
            {
                let k = laid.rect(kid).expect("placed");
                if k.width() > 0.0 && (k.x0 < c.x0 - 0.5 || k.x1 > c.x1 + 0.5) {
                    out.push(format!("{}: sticks out of its cell", key(kid)));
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
    if rows == 0 {
        out.push("no row with actions".to_owned());
    }
    out
}

fn check(skins: &[gogo_skins::BuiltinSkin]) {
    let mut failed = Vec::new();
    for &skin in skins {
        for mode in [Mode::Dark, Mode::Light] {
            for long in [false, true] {
                for transfer in [true, false] {
                    let scope = scope(long, transfer);
                    for (size, v) in viewports() {
                        let bad = problems(&list_view(skin, mode, &scope, v));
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
