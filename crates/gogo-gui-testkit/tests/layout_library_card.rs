//! The library's grid on every built-in skin with the `long` fixture (issue #916): a
//! card's long update note keeps to one line, cut with `…`, and everything the card draws,
//! its buttons included, stays inside the card's cell.

mod common;

use common::with_update_state;
use gogo_gui_model::fixture::FixtureState;
use gogo_gui_testkit::FixtureScope;
use gogo_gui_testkit::scenes::{LibraryFrame, big_screen, settle};
use gogo_skin::expr::Scope;
use gogo_skin::{Binding, Mode, SkinPackage, UiState, Value};
use gogo_ui_ir::{Kind, NodeId, Role, Tree};
use gogo_ui_layout::Viewport;

/// The library of the `long` fixture, where every title and update version runs long,
/// and the version of the first update in it.
fn scope() -> (FixtureScope, String) {
    let mut scope = FixtureScope::new();
    scope.set_route("library", None);
    let data = FixtureState::Long.fixture(Some(12));
    for name in ["library", "library.stats", "queue.summary"] {
        let value = data
            .var(name)
            .unwrap_or_else(|| panic!("the long fixture has no `{name}`"));
        scope.set_var(name, value.clone());
    }
    let Some(Value::List(games)) = scope.var("library") else {
        panic!("no library")
    };
    let to = games
        .iter()
        .find_map(|g| match g {
            Value::Map(g) => match g.get("update") {
                Some(Value::Map(u)) => match u.get("to") {
                    Some(Value::Str(to)) => Some(to.to_string()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .expect("a game with an update");
    (scope, to)
}

fn grid(
    skin: gogo_skins::BuiltinSkin,
    mode: Mode,
    scope: &FixtureScope,
    v: Viewport,
) -> LibraryFrame {
    let package =
        SkinPackage::from_files(skin.name, skin.to_files()).unwrap_or_else(|r| panic!("{r}"));
    let mut ui = UiState::defaults(&package.manifest);
    ui.set(&package.manifest, "view", Value::str("grid"))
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

fn under(tree: &Tree, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    tree.iter().filter(move |&k| {
        k != id && std::iter::successors(tree.parent(k), |&i| tree.parent(i)).any(|i| i == id)
    })
}

/// The node draws something: a leaf, or a box with a fill or a border. A bare box (such
/// as the room a card leaves for its shadow) draws nothing of its own.
fn draws(tree: &Tree, id: NodeId) -> bool {
    tree.children(id).is_empty()
        || tree
            .get(id)
            .is_some_and(|n| n.paint.fill.is_some() || n.paint.border.iter().any(Option::is_some))
}

fn text(tree: &Tree, id: NodeId) -> Option<&str> {
    match &tree.get(id)?.kind {
        Kind::Text { text, .. } => Some(text),
        _ => None,
    }
}

/// What is wrong with the grid's cards: something drawn past its cell, text wider than
/// its box, an update note (the text naming version `to`) on more than one line.
fn problems(f: &LibraryFrame, to: &str) -> Vec<String> {
    let (tree, laid) = (&f.tree, &f.laid);
    let key = |id: NodeId| tree.key(id).unwrap_or("?").to_owned();
    let mut out = Vec::new();
    let (mut notes, mut cards) = (0, 0);
    for cell in tree
        .iter()
        .filter(|&id| tree.get(id).is_some_and(|n| n.item.is_some()))
    {
        let Some(c) = laid.rect(cell) else { continue };
        if c.height() <= 0.0 {
            continue;
        }
        cards += 1;
        for kid in under(tree, cell) {
            let Some(k) = laid.rect(kid) else { continue };
            if k.width() <= 0.0 || !draws(tree, kid) {
                continue;
            }
            if k.x0 < c.x0 - 0.5 || k.x1 > c.x1 + 0.5 || k.y0 < c.y0 - 0.5 || k.y1 > c.y1 + 0.5 {
                out.push(format!(
                    "{}: {:.0},{:.0}..{:.0},{:.0} is past its cell {:.0},{:.0}..{:.0},{:.0}",
                    key(kid),
                    k.x0,
                    k.y0,
                    k.x1,
                    k.y1,
                    c.x0,
                    c.y0,
                    c.x1,
                    c.y1
                ));
            }
            let Some(t) = laid.text(kid) else { continue };
            if t.width() > k.width() as f32 + 1.0 {
                out.push(format!("{}: text wider than its box", key(kid)));
            }
            // A skin may capitalise it.
            if text(tree, kid).is_some_and(|s| s.to_lowercase().contains(&to.to_lowercase())) {
                notes += 1;
                if t.line_count() > 1 {
                    let n = t.line_count();
                    out.push(format!("{}: the update note is on {n} lines", key(kid)));
                }
            }
        }
    }
    if notes == 0 {
        out.push("no card with an update note".to_owned());
    }
    if cards < 2 {
        out.push(format!("only {cards} cards in view"));
    }
    out
}

/// Plain windows this many px wide, 900 high.
fn windows(widths: &[f32]) -> Vec<(String, Viewport)> {
    widths
        .iter()
        .map(|&w| (format!("{w} wide"), Viewport::new(w, 900.0)))
        .collect()
}

/// Big screen at a 1280x800 window, as `layout_big_screen.rs` checks it.
fn big() -> Vec<(String, Viewport)> {
    vec![(
        "big screen 1280x800".to_owned(),
        big_screen((1280.0, 800.0), 1.75),
    )]
}

fn check(skin: gogo_skins::BuiltinSkin, viewports: &[(String, Viewport)]) {
    check_in(skin, viewports, "none");
}

/// [`check`] with every game's update stopped as `state` says: "Continue update" and
/// "Finish update" are longer than "Update" and have to fit the fixed-height cell too.
fn check_in(skin: gogo_skins::BuiltinSkin, viewports: &[(String, Viewport)], state: &str) {
    let (scope, to) = scope();
    let scope = with_update_state(&scope, state);
    let mut failed = Vec::new();
    for mode in [Mode::Dark, Mode::Light] {
        for (size, v) in viewports {
            let f = grid(skin, mode, &scope, *v);
            let mut bad = problems(&f, &to);
            // The stopped key is laid out, so the checks above ran over it.
            if state != "none" {
                let word = if state == "half_laid" {
                    "Finish"
                } else {
                    "Continue"
                };
                let start = format!("{word} update of ");
                let has = f.tree.iter().any(|id| {
                    f.tree.get(id).is_some_and(|n| {
                        n.a11y.role == Role::Button
                            && n.a11y
                                .name
                                .as_deref()
                                .is_some_and(|n| n.starts_with(&start))
                    })
                });
                if !has {
                    bad.push(format!("no `{start}…` key"));
                }
            }
            if !bad.is_empty() {
                failed.push(format!(
                    "{} {mode:?} {size}: {}",
                    skin.name,
                    bad[..bad.len().min(3)].join("; ")
                ));
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Every window size of [`viewports`] and the compact ones, 640 and 700 wide at 900 and
/// 400 high, where a card is 170 px wide.
fn stopped_viewports() -> Vec<(String, Viewport)> {
    let mut v = viewports();
    v.extend([
        ("640x400".to_owned(), Viewport::new(640.0, 400.0)),
        ("700x480".to_owned(), Viewport::new(700.0, 480.0)),
        // Compact by its height alone.
        ("1000x450".to_owned(), Viewport::new(1000.0, 450.0)),
    ]);
    v
}

macro_rules! stopped {
    ($($test:ident: $skin:expr, $state:literal,)+) => {$(
        #[test]
        fn $test() {
            check_in($skin, &stopped_viewports(), $state);
        }
    )+};
}

stopped! {
    the_default_card_of_a_stopped_download_fits_its_cell: gogo_skins::default(), "download_stopped",
    the_instrument_card_of_a_stopped_download_fits_its_cell: gogo_skins::INSTRUMENT, "download_stopped",
    the_slab_card_of_a_stopped_download_fits_its_cell: gogo_skins::SLAB, "download_stopped",
    the_default_card_of_a_half_laid_update_fits_its_cell: gogo_skins::default(), "half_laid",
    the_instrument_card_of_a_half_laid_update_fits_its_cell: gogo_skins::INSTRUMENT, "half_laid",
    the_slab_card_of_a_half_laid_update_fits_its_cell: gogo_skins::SLAB, "half_laid",
}

/// 640, 800 (where Instrument and Slab once had three columns too narrow for their
/// cards, issue #971), 960 and 1280 wide, and big screen.
fn viewports() -> Vec<(String, Viewport)> {
    let mut viewports = windows(&[640.0, 800.0, 960.0, 1280.0]);
    viewports.extend(big());
    viewports
}

#[test]
fn the_default_grid_keeps_a_long_update_note_to_one_line_inside_the_card() {
    check(gogo_skins::default(), &viewports());
}

#[test]
fn the_instrument_grid_keeps_a_long_update_note_to_one_line_inside_the_card() {
    check(gogo_skins::INSTRUMENT, &viewports());
}

#[test]
fn the_slab_grid_keeps_a_long_update_note_to_one_line_inside_the_card() {
    check(gogo_skins::SLAB, &viewports());
}

/// A card says there is an update once, names the version once and has one button for it
/// (issue #888).
#[test]
fn a_card_says_an_update_once() {
    let (scope, to) = scope();
    let to = to.to_lowercase();
    for skin in gogo_skins::builtin() {
        let f = grid(*skin, Mode::Dark, &scope, Viewport::new(1280.0, 900.0));
        let tree = &f.tree;
        let mut updates = 0;
        for cell in tree
            .iter()
            .filter(|&id| tree.get(id).is_some_and(|n| n.item.is_some()))
        {
            let words: Vec<String> = under(tree, cell)
                .filter_map(|id| text(tree, id))
                .map(str::to_lowercase)
                .collect();
            if !words.iter().any(|w| w.contains(&to)) {
                continue;
            }
            updates += 1;
            let at = format!("{}: {words:?}", skin.name);
            assert_eq!(words.iter().filter(|w| w.contains(&to)).count(), 1, "{at}");
            // The button's own word aside.
            let said = words
                .iter()
                .filter(|w| w.contains("update") && *w != "update")
                .count();
            assert_eq!(said, 1, "{at}");
            assert_eq!(words.iter().filter(|w| *w == "update").count(), 1, "{at}");
        }
        assert!(updates > 0, "{}: no card with an update", skin.name);
    }
}
