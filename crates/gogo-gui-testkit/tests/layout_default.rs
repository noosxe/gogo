//! The Default skin's `game` and `shell` routes through layout (design 24 §8 PR C2):
//! every node is placed, boxes stay sane, and a few text-driven sizes are pinned so a font
//! or measure change shows up.

use gogo_gui_testkit::{FixtureScope, GAME_ID, scenes};
use gogo_skin::{Binding, Bound, Mode, SkinPackage, UiState, Value};
use gogo_ui_layout::{Laid, Scroll, Viewport, layout};
use gogo_ui_text::FontSet;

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

fn lay(bound: &Bound, w: f32, h: f32) -> Laid {
    layout(
        &bound.tree,
        &mut FontSet::bundled(),
        Viewport::new(w, h),
        &Scroll::none(),
    )
    .unwrap_or_else(|e| panic!("{e}"))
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

/// The `game` route inside the shell, as the window draws it, for a built-in skin.
fn page(skin: gogo_skins::BuiltinSkin, mode: Mode) -> Bound {
    let pkg = SkinPackage::from_files(skin.name, skin.to_files()).unwrap_or_else(|r| panic!("{r}"));
    let mut scope = FixtureScope::new();
    scope.set_route("game", Some(GAME_ID));
    let ui = UiState::defaults(&pkg.manifest);
    let b = Binding {
        scope: &scope,
        ui: &ui,
        mode: pkg.manifest.drawn_mode(Some(mode)),
        default: None,
    };
    pkg.bind("shell", &b).unwrap_or_else(|e| panic!("{e:?}"))
}

/// Every node under the outlet that sticks out past its content box (the pane less the
/// scrollbar gutter and the padding), as `key: right edge`.
fn sticking_out(bound: &Bound, laid: &Laid) -> Vec<String> {
    let outlet = bound
        .tree
        .iter()
        .find(|&id| bound.tree.key(id).is_some_and(|k| k.ends_with("/outlet.0")))
        .expect("outlet");
    let limit = laid.get(outlet).expect("outlet placed").content.x1;
    let mut out = Vec::new();
    for id in bound.tree.iter() {
        let Some(r) = laid.rect(id) else { continue };
        let inside =
            std::iter::successors(Some(id), |&i| bound.tree.parent(i)).any(|i| i == outlet);
        if inside && id != outlet && r.width() > 0.0 && r.x1 > limit + 0.5 {
            out.push(format!(
                "{}: {:.0} > {limit:.0}",
                bound.tree.key(id).unwrap_or("?"),
                r.x1
            ));
        }
    }
    out
}

/// Window sizes: the wide ones of the review, and the smallest the app allows.
const SIZES: [(f32, f32); 4] = [
    (1280.0, 800.0),
    (960.0, 600.0),
    (700.0, 600.0),
    (640.0, 600.0),
];

fn assert_inside(bound: &Bound, what: &str) {
    for (w, h) in SIZES {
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
        assert_inside(&page(gogo_skins::default(), mode), &format!("{mode:?}"));
    }
}

/// Every node of the card shows all its text, as the app's check before it presents it.
fn unreadable(bound: &Bound, laid: &Laid, card: gogo_ui_ir::NodeId) -> Vec<String> {
    let mut out = Vec::new();
    let mut nodes = vec![card];
    while let Some(node) = nodes.pop() {
        nodes.extend_from_slice(bound.tree.children(node));
        let (Some(text), Some(placed)) = (laid.text(node), laid.get(node)) else {
            continue;
        };
        let (w, h) = text.size();
        let c = placed.content;
        if text.is_truncated()
            || f64::from(w) > c.x1 - c.x0 + 0.5
            || f64::from(h) > c.y1 - c.y0 + 0.5
        {
            out.push(bound.tree.key(node).unwrap_or("?").to_owned());
        }
    }
    out
}

#[test]
fn the_inline_plan_card_fits_and_reads_at_narrow_widths() {
    for mode in [Mode::Dark, Mode::Light] {
        let (bound, card) =
            scenes::plan_page(gogo_skins::default(), mode, 600.0).unwrap_or_else(|e| panic!("{e}"));
        assert_inside(&bound, &format!("{mode:?} plan"));
        for (w, h) in SIZES {
            let laid = lay(&bound, w, h);
            let bad = unreadable(&bound, &laid, card);
            assert!(bad.is_empty(), "{mode:?} {w}: {}", bad.join("; "));
        }
    }
}
