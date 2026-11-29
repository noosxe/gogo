//! S13 and S19 on the built-in skins: the Tab order of the `game` and `shell` routes is the tree
//! order, and that is the order they read in (design 24 §8 PR E1).

mod common;

use common::*;
use gogo_gui_testkit::FixtureScope;
use gogo_skin::{Binding, Bound, UiState};
use gogo_skins::BuiltinSkin;
use gogo_ui_interact::{FocusOrder, Frame, Intent, Key, Layer, LayerKind};
use gogo_ui_ir::{NodeId, Tree};
use gogo_ui_layout::{Laid, Rect, Scroll, Viewport, layout};
use gogo_ui_text::FontSet;

fn route(skin: BuiltinSkin, route: &str, width: f32) -> (Bound, Laid) {
    let package = gogo_gui_testkit::built_in(skin);
    let scope = FixtureScope::new();
    let ui = UiState::defaults(&package.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: package.manifest.drawn_mode(None),
        default: None,
    };
    let bound = package
        .bind(route, &binding)
        .unwrap_or_else(|e| panic!("{route}: {e:?}"));
    let laid = layout(
        &bound.tree,
        &mut FontSet::bundled(),
        Viewport::new(width, 800.0),
        &Scroll::none(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    (bound, laid)
}

/// Every built-in skin with each of `cases`.
fn each_with<T: Clone, const N: usize>(cases: [T; N]) -> impl Iterator<Item = (BuiltinSkin, T)> {
    gogo_skins::builtin()
        .iter()
        .flat_map(move |s| cases.clone().map(|case| (*s, case)))
}

/// The box around the focusable controls at and under `node`.
fn controls(tree: &Tree, laid: &Laid, node: NodeId) -> Option<Rect> {
    let own = tree
        .get(node)
        .filter(|n| n.a11y.focusable)
        .and_then(|_| laid.rect(node));
    tree.children(node)
        .iter()
        .filter_map(|&child| controls(tree, laid, child))
        .chain(own)
        .reduce(|a, b| {
            Rect::new(
                a.x0.min(b.x0),
                a.y0.min(b.y0),
                a.x1.max(b.x1),
                a.y1.max(b.y1),
            )
        })
}

/// Whether `a` is read before `b`: wholly above it, or beside it and to its left.
fn reads_before(a: &Rect, b: &Rect) -> bool {
    let above = a.y1 <= b.y0;
    let below = b.y1 <= a.y0;
    above || (!below && a.x1 <= b.x0)
}

#[test]
fn s13_built_in_focus_order_is_reading_order() {
    let screens = [("game", 1280.0), ("shell", 1280.0), ("game", 960.0)];
    for (skin, (name, width)) in each_with(screens) {
        let (bound, laid) = route(skin, name, width);
        let name = format!("{} {name}", skin.name);
        let tree = &bound.tree;
        // Within every container, the parts holding controls come in reading order.
        let mut compared = 0;
        for parent in tree.iter() {
            let boxes: Vec<(NodeId, Rect)> = tree
                .children(parent)
                .iter()
                .filter_map(|&c| Some((c, controls(tree, &laid, c)?)))
                .collect();
            for (i, (a, first)) in boxes.iter().enumerate() {
                for (b, second) in &boxes[i + 1..] {
                    compared += 1;
                    assert!(
                        reads_before(first, second),
                        "{name} {width}: {:?} {first:?} then {:?} {second:?}",
                        tree.key(*a),
                        tree.key(*b),
                    );
                }
            }
        }
        assert!(compared > 0, "{name}");
    }
}

/// The focusable keys at and under `node` as they read, worked out from the geometry
/// alone: a control before what is inside it, then the children by where they are.
fn read(tree: &Tree, laid: &Laid, node: NodeId, out: &mut Vec<String>) {
    if tree.get(node).is_some_and(|n| n.a11y.focusable) {
        out.push(tree.key(node).unwrap().to_owned());
    }
    // Backwards to start with, so that nothing rests on the tree's own order.
    let mut left: Vec<(NodeId, Rect)> = tree
        .children(node)
        .iter()
        .rev()
        .filter_map(|&c| Some((c, controls(tree, laid, c)?)))
        .collect();
    while !left.is_empty() {
        let first = (0..left.len())
            .find(|&i| {
                left.iter()
                    .enumerate()
                    .all(|(j, other)| i == j || !reads_before(&other.1, &left[i].1))
            })
            .expect("one reads first");
        let (child, _) = left.remove(first);
        read(tree, laid, child, out);
    }
}

#[test]
fn s13_built_in_tab_walks_in_reading_order_and_reaches_every_action() {
    for (skin, name) in each_with(["game", "shell"]) {
        let (bound, laid) = route(skin, name, 1280.0);
        let name = format!("{} {name}", skin.name);
        let tree = &bound.tree;
        let identity = identities(tree);
        let layers = [Layer::new(PAGE, LayerKind::Page, tree, &laid).identity(&identity)];
        let frame = Frame { layers: &layers };
        let mut expected = Vec::new();
        read(tree, &laid, tree.root(), &mut expected);
        assert!(expected.len() > 5, "{name}");
        let order = FocusOrder::of(&frame);
        let keys: Vec<&str> = order.targets().iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, expected, "{name}");
        for id in tree.action_nodes() {
            let key = tree.key(id).unwrap();
            assert!(keys.contains(&key), "{name}: `{key}` has no Tab stop");
        }
        let mut d = Driver::new();
        let walked: Vec<String> = (0..expected.len()).map(|_| d.tab(&frame)).collect();
        assert_eq!(walked, expected, "{name}");
    }
}

#[test]
fn s19_built_in_play_and_search_keys() {
    let keys = [
        ("game", Key::Char('p'), NONE, Some("play")),
        ("shell", Key::Char('k'), CTRL, None),
    ];
    for (skin, (name, key, mods, node)) in each_with(keys) {
        let (bound, laid) = route(skin, name, 1280.0);
        let identity = identities(&bound.tree);
        let layers = [Layer::new(PAGE, LayerKind::Page, &bound.tree, &laid).identity(&identity)];
        let mut d = Driver::new();
        let out = d.down(&Frame { layers: &layers }, key, mods);
        match (node, &out[..]) {
            (Some(id), [Intent::Invoke { target, action, .. }]) => {
                assert_eq!(bound.tree.by_name(id), Some(target.node));
                let call = bound.actions.get(*action).expect("a call");
                assert_eq!(call.spec.name, "game.play");
            }
            // The skin's own "Ctrl K" button does not see it.
            (None, [Intent::Palette { .. }]) => {}
            (_, other) => panic!("{} {name}: {other:?}", skin.name),
        }
    }
}
