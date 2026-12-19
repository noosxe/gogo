//! Table columns on the built-in skins (issue #1105): a long value, such as a build name
//! or a file name, never runs into the next cell. A `w=fit` column is as wide as its widest
//! cell as far as the table allows, the cells of a column line up in every row, and what
//! still does not fit ends in an ellipsis with the whole text kept on the node.

mod common;

use std::collections::BTreeMap;

use common::{game_scope, lay_in, page_in};
use gogo_gui_testkit::{FixtureScope, GAME_ID, scenes};
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::{Kind, NodeId, Role};
use gogo_ui_layout::{Laid, Viewport};

const LONG_BUILD: &str = "2.5_RedModFix_with_a_name_much_wider_than_any_table";
const LONG_FILE: &str =
    "setup_a_very_long_game_name_with_a_long_installer_name_2.5_RedModFix_en_(64bit).sh";

fn row(version: &str, newest: bool) -> Value {
    Value::Map(BTreeMap::from([
        ("version".into(), Value::str(version)),
        ("build_id".into(), Value::str(format!("b{version}"))),
        ("date".into(), Value::Num(1.7e9)),
        ("size".into(), Value::Num(1.8e10)),
        ("generation".into(), Value::Num(2.0)),
        ("legacy".into(), Value::Bool(false)),
        ("newest".into(), Value::Bool(newest)),
        ("this_machine".into(), Value::Bool(false)),
    ]))
}

fn file(name: &str) -> Value {
    Value::Map(BTreeMap::from([
        ("kind".into(), Value::str("installer")),
        ("os".into(), Value::str("linux")),
        ("lang".into(), Value::str("en")),
        ("name".into(), Value::str(name)),
        ("size".into(), Value::Num(1.8e10)),
        ("downloaded".into(), Value::Bool(true)),
        ("verified".into(), Value::Bool(true)),
    ]))
}

fn scope(builds: &[&str], file_name: &str) -> FixtureScope {
    let mut scope = game_scope();
    let rows = builds.iter().map(|v| row(v, false)).collect();
    scope.set_call("game.builds", GAME_ID, Value::List(rows));
    scope.set_call("game.files", GAME_ID, Value::List(vec![file(file_name)]));
    scope
}

fn viewports() -> [(&'static str, Viewport); 3] {
    [
        ("640x400", Viewport::new(640.0, 400.0)),
        ("1280x800", Viewport::new(1280.0, 800.0)),
        ("big screen", scenes::big_screen((1280.0, 800.0), 1.75)),
    ]
}

const TABS: [&str; 5] = ["overview", "builds", "dlc", "saves", "files"];

fn role(b: &Bound, id: NodeId, r: Role) -> bool {
    b.tree.get(id).is_some_and(|n| n.a11y.role == r)
}

fn rows_of(b: &Bound, table: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();
    for &c in b.tree.children(table) {
        if role(b, c, Role::Row) {
            rows.push(c);
        } else {
            rows.extend(
                b.tree
                    .children(c)
                    .iter()
                    .copied()
                    .filter(|&g| role(b, g, Role::Row)),
            );
        }
    }
    rows
}

fn cells_of(b: &Bound, row: NodeId) -> Vec<NodeId> {
    b.tree
        .children(row)
        .iter()
        .copied()
        .filter(|&c| role(b, c, Role::Cell))
        .collect()
}

/// What is wrong with the tables of the page: text drawn past its cell, cells of a row over
/// each other, a column that does not line up from row to row.
fn broken(b: &Bound, l: &Laid) -> Vec<String> {
    let mut out = Vec::new();
    for table in b.tree.iter().filter(|&t| role(b, t, Role::Table)) {
        let tkey = b.tree.key(table).unwrap_or("?");
        let rows = rows_of(b, table);
        let mut columns: BTreeMap<usize, Vec<(f64, f64)>> = BTreeMap::new();
        for &r in &rows {
            let cells = cells_of(b, r);
            for (j, &c) in cells.iter().enumerate() {
                let Some(p) = l.get(c) else { continue };
                columns
                    .entry(j)
                    .or_default()
                    .push((p.rect.x0, p.rect.width()));
                if let Some(&next) = cells.get(j + 1)
                    && let Some(n) = l.get(next)
                    && p.rect.x1 > n.rect.x0 + 0.5
                {
                    out.push(format!("{tkey} row cell {j} overlaps cell {}", j + 1));
                }
                for &k in b.tree.children(c) {
                    if let Some(t) = l.text(k)
                        && common::text_wider(t.width(), p.content.width())
                    {
                        out.push(format!(
                            "{tkey} cell {j}: text {:.0} wide in {:.0}",
                            t.width(),
                            p.content.width()
                        ));
                    }
                }
            }
        }
        for (j, cols) in columns {
            if cols
                .windows(2)
                .any(|w| (w[0].0 - w[1].0).abs() > 0.5 || (w[0].1 - w[1].1).abs() > 0.5)
            {
                out.push(format!("{tkey} column {j} does not line up: {cols:?}"));
            }
        }
    }
    out
}

#[test]
fn no_cell_of_a_table_runs_into_the_next_one() {
    let long = scope(&["2.51", "2.5_RedModFix", LONG_BUILD], LONG_FILE);
    let mut bad = Vec::new();
    for skin in gogo_skins::builtin() {
        for mode in [Mode::Dark, Mode::Light] {
            for (size, vp) in viewports() {
                for tab in TABS {
                    let mut s = long.clone();
                    s.set_area(vp);
                    let b = page_in(*skin, mode, &s, &[("tab", tab)]);
                    let l = lay_in(&b, vp);
                    bad.extend(
                        broken(&b, &l)
                            .into_iter()
                            .map(|m| format!("{} {mode:?} {size} {tab}: {m}", skin.name)),
                    );
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "{} problems, first: {:#?}",
        bad.len(),
        &bad[..bad.len().min(8)]
    );
}

/// The build cells of the Builds table: their widths, texts and whether each is cut.
fn build_cells(b: &Bound, l: &Laid) -> Vec<(f64, String, bool)> {
    let table = b
        .tree
        .iter()
        .find(|&t| {
            role(b, t, Role::Table)
                && b.tree
                    .get(t)
                    .is_some_and(|n| n.a11y.name.as_deref() == Some("Builds"))
        })
        .expect("a Builds table");
    rows_of(b, table)
        .into_iter()
        .skip(1)
        .filter_map(|r| {
            let c = *cells_of(b, r).first()?;
            let k = *b.tree.children(c).first()?;
            let Kind::Text { text, .. } = &b.tree.get(k)?.kind else {
                return None;
            };
            Some((
                l.get(c)?.rect.width(),
                text.clone(),
                l.text(k)?.is_truncated(),
            ))
        })
        .collect()
}

#[test]
fn the_build_column_grows_with_its_longest_name_and_cuts_one_that_cannot_fit() {
    for skin in gogo_skins::builtin() {
        for tab in ["overview", "builds"] {
            let vp = Viewport::new(1280.0, 800.0);
            let page = |names: &[&str]| {
                let mut s = scope(names, "a.sh");
                s.set_area(vp);
                let b = page_in(*skin, Mode::Dark, &s, &[("tab", tab)]);
                let l = lay_in(&b, vp);
                build_cells(&b, &l)
            };
            let short = page(&["2.51", "2.5"]);
            let mid = page(&["2.51", "2.5_RedModFix"]);
            let narrow = Viewport::new(640.0, 400.0);
            let wide = {
                let mut s = scope(&["2.51", LONG_BUILD], "a.sh");
                s.set_area(narrow);
                let b = page_in(*skin, Mode::Dark, &s, &[("tab", tab)]);
                build_cells(&b, &lay_in(&b, narrow))
            };
            let at = format!("{} {tab}", skin.name);
            // The column is as wide as its widest name, the same in every row.
            assert!(short.iter().all(|c| c.0 == short[0].0), "{at}: {short:?}");
            assert!(mid.iter().all(|c| c.0 == mid[0].0), "{at}: {mid:?}");
            assert!(
                mid[0].0 > short[0].0 + 20.0,
                "{at}: {} vs {}",
                mid[0].0,
                short[0].0
            );
            assert!(
                mid.iter().all(|c| !c.2),
                "{at}: nothing is cut yet: {mid:?}"
            );
            // A name wider than the table is cut, and the node keeps all of it.
            assert!(
                wide.iter().any(|c| c.2 && c.1 == LONG_BUILD),
                "{at}: {wide:?}"
            );
        }
    }
}

const LONG_TITLE: &str =
    "An Expansion With A Title Far Wider Than Any Column Of Any Table On The Page";
const LONG_PATH: &str =
    "~/.config/example_game/profiles/default/saves/a_very_long_folder_name/slot_01_autosave.sav";

fn replace_text(row: &mut Value, field: &str, text: &str) {
    if let Value::Map(m) = row {
        m.insert(field.to_owned(), Value::str(text));
    }
}

/// Long values in every table of the app: DLC titles, save files, the files of a job.
fn long_everywhere() -> FixtureScope {
    let mut scope = scope(&["2.51", LONG_BUILD], LONG_FILE);
    scope.edit_call("game.dlc", GAME_ID, |v| {
        if let Value::List(rows) = v {
            for r in rows {
                replace_text(r, "title", LONG_TITLE);
            }
        }
    });
    scope.edit_call("game.saves", GAME_ID, |v| {
        let file = |action: &str| {
            Value::Map(BTreeMap::from([
                ("display_path".into(), Value::str(LONG_PATH)),
                ("action".into(), Value::str(action)),
                ("conflict".into(), Value::Bool(action == "pull")),
            ]))
        };
        if let Value::Map(m) = v {
            m.insert(
                "files".into(),
                Value::List(vec![file("push"), file("pull")]),
            );
        }
    });
    scope.edit_var("queue", |v| {
        let file = |name: &str| {
            Value::Map(BTreeMap::from([
                ("name".into(), Value::str(name)),
                ("bytes".into(), Value::Num(1.2e9)),
                ("total".into(), Value::Num(2.0e9)),
                ("chunks_done".into(), Value::Num(12.0)),
                ("chunks_total".into(), Value::Num(20.0)),
            ]))
        };
        if let Value::List(jobs) = v {
            for j in jobs {
                if let Value::Map(m) = j {
                    m.insert(
                        "files".into(),
                        Value::List(vec![file(LONG_FILE), file("a.bin")]),
                    );
                }
            }
        }
    });
    scope
}

#[test]
fn dlc_save_file_and_queue_tables_cut_long_values_too() {
    let base = long_everywhere();
    let mut bad = Vec::new();
    let mut seen = 0;
    for skin in gogo_skins::builtin() {
        for (size, vp) in viewports() {
            for (route, tab) in [("game", "dlc"), ("game", "saves"), ("queue", "overview")] {
                let mut s = base.clone();
                s.set_route(route, (route == "game").then_some(GAME_ID));
                s.set_area(vp);
                let b = page_in(*skin, Mode::Dark, &s, &[("tab", tab)]);
                let l = lay_in(&b, vp);
                seen += b.tree.iter().filter(|&t| role(&b, t, Role::Table)).count();
                bad.extend(
                    broken(&b, &l)
                        .into_iter()
                        .map(|m| format!("{} {size} {route} {tab}: {m}", skin.name)),
                );
            }
        }
    }
    assert!(seen >= 3 * 3 * 3, "the tables were on the pages: {seen}");
    assert!(
        bad.is_empty(),
        "{} problems, first: {:#?}",
        bad.len(),
        &bad[..bad.len().min(8)]
    );
}

#[test]
fn badges_and_buttons_beside_a_long_build_name_stay_inside_the_table() {
    let mut s = game_scope();
    let mut rows = vec![row("2.51", true), row(LONG_BUILD, false), row("2.5", false)];
    if let Value::Map(m) = &mut rows[1] {
        m.insert("this_machine".into(), Value::Bool(true));
    }
    s.set_call("game.builds", GAME_ID, Value::List(rows));
    for skin in gogo_skins::builtin() {
        for (size, vp) in viewports() {
            for tab in ["overview", "builds"] {
                let mut s = s.clone();
                s.set_area(vp);
                let b = page_in(*skin, Mode::Dark, &s, &[("tab", tab)]);
                let l = lay_in(&b, vp);
                let table = b
                    .tree
                    .iter()
                    .find(|&t| {
                        role(&b, t, Role::Table)
                            && b.tree
                                .get(t)
                                .is_some_and(|n| n.a11y.name.as_deref() == Some("Builds"))
                    })
                    .expect("a Builds table");
                let edge = l.rect(table).expect("table").x1;
                let mut seen_badges = 0;
                for id in b.tree.iter() {
                    let inside =
                        std::iter::successors(Some(id), |&i| b.tree.parent(i)).any(|i| i == table);
                    if !inside {
                        continue;
                    }
                    let r = l.rect(id).expect("placed");
                    if r.width() > 0.0 {
                        assert!(
                            r.x1 <= edge + 0.5,
                            "{} {size} {tab}: {} ends at {:.0}, past the table's {edge:.0}",
                            skin.name,
                            b.tree.key(id).unwrap_or("?"),
                            r.x1
                        );
                    }
                    if let Kind::Text { text, .. } = &b.tree.get(id).expect("node").kind
                        && (text.eq_ignore_ascii_case("Newest")
                            || text.eq_ignore_ascii_case("This machine"))
                    {
                        seen_badges += 1;
                    }
                }
                assert!(
                    seen_badges >= 2,
                    "{} {size} {tab}: both badges are drawn",
                    skin.name
                );
            }
        }
    }
}
