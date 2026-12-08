//! The Default skin's `game` and `shell` routes through layout (design 24 §8 PR C2):
//! every node is placed, boxes stay sane, and a few text-driven sizes are pinned so a font
//! or measure change shows up.

mod common;

use common::{game_scope, lay, page_at, sticking_out, unreadable};
use gogo_gui_testkit::{FixtureScope, GAME_ID, scenes};
use gogo_skin::{Binding, Bound, Mode, SkinPackage, UiState, Value};
use gogo_ui_layout::{Laid, Viewport};

fn bind(route: &str) -> Bound {
    bind_with(route, &FixtureScope::new())
}

fn bind_with(route: &str, scope: &FixtureScope) -> Bound {
    let d = gogo_skins::default();
    let pkg = SkinPackage::from_files(d.name, d.to_files()).unwrap_or_else(|r| panic!("{r}"));
    let ui = UiState::defaults(&pkg.manifest);
    let b = Binding {
        scope,
        ui: &ui,
        mode: Mode::Dark,
        default: None,
    };
    pkg.bind(route, &b)
        .unwrap_or_else(|e| panic!("{route}: {e:?}"))
}

fn size_of(bound: &Bound, laid: &Laid, name: &str) -> (f64, f64) {
    let id = bound
        .tree
        .by_name(name)
        .unwrap_or_else(|| panic!("no node `{name}`"));
    let r = laid
        .rect(id)
        .unwrap_or_else(|| panic!("`{name}` not placed"));
    (r.width(), r.height())
}

#[test]
fn every_node_of_both_routes_is_placed_with_a_sane_box() {
    for route in ["game", "shell"] {
        let bound = bind(route);
        let laid = lay(&bound, 1280.0, 800.0);
        assert_eq!(laid.order().len(), bound.tree.len(), "{route}");
        for id in bound.tree.iter() {
            let r = laid.rect(id).expect("placed");
            let key = bound.tree.key(id).unwrap_or("?");
            assert!(
                r.width() >= 0.0 && r.height() >= 0.0,
                "{route} {key}: {r:?}"
            );
            assert!(
                r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite(),
                "{route} {key}"
            );
            if let Some(t) = laid.text(id) {
                assert!(
                    t.width() <= r.width() as f32 + 1.0,
                    "{route} {key}: text wider than box"
                );
            }
        }
        let root = laid.rect(bound.tree.root()).expect("root");
        assert_eq!((root.width(), root.height()), (1280.0, 800.0));
    }
}

#[test]
fn text_driven_sizes_of_the_game_route_are_pinned() {
    let bound = bind("game");
    let laid = lay(&bound, 1153.0, 1200.0);
    // Content width 1153: the same text must measure the same with the bundled fonts.
    assert_eq!(size_of(&bound, &laid, "crumb"), (1153.0, 18.0));
    assert_eq!(size_of(&bound, &laid, "cover"), (132.0, 176.0));
    assert_eq!(size_of(&bound, &laid, "title"), (997.0, 46.0));
    assert_eq!(size_of(&bound, &laid, "play"), (128.0, 40.0));
    assert_eq!(size_of(&bound, &laid, "verify"), (106.0, 40.0));
    assert_eq!(size_of(&bound, &laid, "files"), (135.0, 40.0));
    assert_eq!(size_of(&bound, &laid, "builds"), (713.0, 253.0));
    assert_eq!(size_of(&bound, &laid, "runs-with"), (420.0, 311.0));
}

#[test]
fn the_same_route_at_two_widths_reflows_without_overlap_in_the_title_row() {
    let bound = bind("game");
    let wide = lay(&bound, 1400.0, 1200.0);
    let narrow = lay(&bound, 900.0, 1200.0);
    let (ww, _) = size_of(&bound, &wide, "title");
    let (nw, _) = size_of(&bound, &narrow, "title");
    assert!(nw < ww, "{nw} {ww}");
    let id = bound.tree.by_name("play").expect("play");
    let r = narrow.rect(id).expect("rect");
    assert_eq!(narrow.hit(r.x0 + 1.0, r.y0 + 1.0), Some(id));
}

#[test]
fn a_long_word_in_an_env_row_is_cut_inside_its_column() {
    let mut scope = FixtureScope::new();
    let row = [
        ("name", Value::str("A".repeat(200))),
        ("value", Value::str("/".repeat(400))),
        ("source", Value::str("override")),
    ];
    let row = Value::Map(row.into_iter().map(|(k, v)| (k.to_owned(), v)).collect());
    scope.set_call("game.env", GAME_ID, Value::List(vec![row]));
    let bound = bind_with("game", &scope);
    for width in [700.0, 1280.0] {
        let laid = lay(&bound, width, 800.0);
        for id in bound.tree.iter() {
            let key = bound.tree.key(id).unwrap_or("?");
            if let (Some(t), Some(r)) = (laid.text(id), laid.rect(id))
                && key.contains("env-table")
            {
                assert!(t.width() <= r.width() as f32 + 1.0, "{width} {key}");
            }
        }
    }
}

/// Window sizes: the wide ones of the review, and the smallest the app allows.
const SIZES: [(f32, f32); 4] = [
    (1280.0, 800.0),
    (960.0, 600.0),
    (700.0, 600.0),
    (640.0, 600.0),
];

fn page(mode: Mode, w: f32, h: f32) -> Bound {
    page_at(
        gogo_skins::default(),
        mode,
        &game_scope(),
        Viewport::new(w, h),
    )
}

/// Nothing of the page `bound` makes for a window size sticks out at any of [`SIZES`].
fn assert_inside(bound: impl Fn(f32, f32) -> Bound, what: &str) {
    for (w, h) in SIZES {
        let bound = &bound(w, h);
        let laid = lay(bound, w, h);
        let mut out = sticking_out(bound, &laid);
        for id in bound.tree.iter() {
            if let (Some(t), Some(r)) = (laid.text(id), laid.rect(id))
                && t.width() > r.width() as f32 + 1.0
            {
                out.push(format!(
                    "{}: text wider than its box",
                    bound.tree.key(id).unwrap_or("?")
                ));
            }
        }
        assert!(
            out.is_empty(),
            "{what} {w}: {} nodes, first: {}",
            out.len(),
            out[..out.len().min(6)].join("; ")
        );
    }
}

#[test]
fn the_default_game_overview_stays_inside_the_window_at_narrow_widths() {
    for mode in [Mode::Dark, Mode::Light] {
        assert_inside(|w, h| page(mode, w, h), &format!("{mode:?}"));
    }
}

#[test]
fn the_inline_plan_card_fits_and_reads_at_narrow_widths() {
    for mode in [Mode::Dark, Mode::Light] {
        let plan = |w, h| {
            scenes::plan_page(gogo_skins::default(), mode, Viewport::new(w, h))
                .unwrap_or_else(|e| panic!("{e}"))
        };
        // The card alone: the table above it is the Updates page's own affair.
        for (w, h) in SIZES {
            let (bound, card) = plan(w, h);
            let laid = lay(&bound, w, h);
            let key = bound.tree.key(card).expect("a key");
            let mut bad: Vec<_> = sticking_out(&bound, &laid)
                .into_iter()
                .filter(|line| line.starts_with(key))
                .collect();
            bad.extend(unreadable(&bound, &laid, card));
            assert!(bad.is_empty(), "{mode:?} {w}: {}", bad.join("; "));
        }
    }
}

/// The Overview's Builds card (issue #905): every version, date and badge whole and
/// inside its cell, at every window size. Big screen is `layout_big_screen`'s.
#[test]
fn the_overview_builds_card_shows_every_value_whole() {
    for mode in [Mode::Dark, Mode::Light] {
        for (w, h) in SIZES {
            let bound = page(mode, w, h);
            let tree = &bound.tree;
            let card = tree.by_name("builds").expect("the Builds card");
            let laid = lay(&bound, w, h);
            let mut bad = unreadable(&bound, &laid, card);
            for cell in tree
                .iter()
                .filter(|&id| {
                    tree.get(id)
                        .is_some_and(|n| n.a11y.role == gogo_ui_ir::Role::Cell)
                })
                .filter(|&id| {
                    std::iter::successors(Some(id), |&i| tree.parent(i)).any(|i| i == card)
                })
            {
                let c = laid.content(cell).expect("placed");
                for kid in tree.children(cell) {
                    let k = laid.rect(*kid).expect("placed");
                    if k.width() > 0.0 && (k.x0 < c.x0 - 0.5 || k.x1 > c.x1 + 0.5) {
                        bad.push(format!("{}: past its cell", tree.key(*kid).unwrap_or("?")));
                    }
                }
            }
            assert!(bad.is_empty(), "{mode:?} {w}: {}", bad.join("; "));
        }
    }
}
