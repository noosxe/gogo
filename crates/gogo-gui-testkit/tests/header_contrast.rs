//! The header and nav keys of every built-in skin can be read as drawn (issue #924): each
//! key's text at 4.5:1 or more against every colour of the ground under it, its own fill
//! or gradient or, where it has none, what is under it. Signed out on the sign-in page
//! and signed in on each nav route, so every key is seen on and off, dark and light.

mod common;

use common::page_with;
use gogo_gui_testkit::FixtureScope;
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::{Color, Fill, Kind, NodeId, Role, Tree};

/// The routes the nav keys go to.
const ROUTES: [&str; 8] = [
    "library", "queue", "updates", "saves", "apps", "runtimes", "doctor", "settings",
];

fn luminance([r, g, b]: [f64; 3]) -> f64 {
    let channel = |v: f64| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `c` drawn over the opaque colour `under`.
fn over(c: Color, under: [f64; 3]) -> [f64; 3] {
    let [r, g, b, a] = c.0.map(|v| f64::from(v) / 255.0);
    [
        r * a + under[0] * (1.0 - a),
        g * a + under[1] * (1.0 - a),
        b * a + under[2] * (1.0 - a),
    ]
}

/// The colours of the ground a node is drawn on: its own fill (each stop of a gradient),
/// laid over what is under it where it isn't opaque. An error where nothing up the tree
/// fills, or a fill this test can't read: that text would go unchecked.
fn ground(tree: &Tree, id: NodeId) -> Result<Vec<[f64; 3]>, String> {
    let parent = || match tree.parent(id) {
        Some(p) => ground(tree, p),
        None => Err("nothing up the tree fills under it".to_owned()),
    };
    let colours: Vec<Color> = match &tree.get(id).expect("a node").paint.fill {
        None => return parent(),
        Some(Fill::Solid(c)) => vec![*c],
        Some(Fill::Linear { stops, .. } | Fill::Radial { stops }) => {
            stops.iter().map(|s| s.color).collect()
        }
        Some(other) => return Err(format!("a fill this test can't read: {other:?}")),
    };
    if colours.iter().all(|c| c.0[3] == 255) {
        return Ok(colours.iter().map(|&c| over(c, [0.0; 3])).collect());
    }
    let under = parent()?;
    Ok(colours
        .iter()
        .flat_map(|&c| under.iter().map(move |&u| over(c, u)))
        .collect())
}

fn under(tree: &Tree, id: NodeId, top: NodeId) -> bool {
    std::iter::successors(Some(id), |&i| tree.parent(i)).any(|i| i == top)
}

/// Every text of a key in the bar that is below 4.5:1 on its ground.
fn unreadable(bound: &Bound) -> Vec<String> {
    let tree = &bound.tree;
    let nav = tree.by_name("nav").expect("the header or nav");
    let keys: Vec<NodeId> = tree
        .iter()
        .filter(|&id| {
            under(tree, id, nav)
                && tree
                    .get(id)
                    .is_some_and(|n| matches!(n.a11y.role, Role::Button | Role::MenuButton))
        })
        .collect();
    assert!(!keys.is_empty(), "no keys in the bar");
    let mut out = Vec::new();
    for key in keys {
        for id in tree.iter().filter(|&t| under(tree, t, key)) {
            let Kind::Text { text, style } = &tree.get(id).expect("a node").kind else {
                continue;
            };
            if text.trim().is_empty() {
                continue;
            }
            let grounds = match ground(tree, id) {
                Ok(g) => g,
                Err(why) => {
                    out.push(format!(
                        "{text:?} in {}: {why}",
                        tree.key(key).unwrap_or("?")
                    ));
                    continue;
                }
            };
            for g in grounds {
                let ratio = contrast(over(style.color, g), g);
                if ratio < 4.5 {
                    out.push(format!(
                        "{:?} in {}: {ratio:.2}:1",
                        text,
                        tree.key(key).unwrap_or("?")
                    ));
                }
            }
        }
    }
    out
}

/// The scopes to check: signed out on the sign-in page, then signed in on each nav route.
fn scopes() -> Vec<(String, FixtureScope)> {
    let mut out = Vec::new();
    let mut out_scope = FixtureScope::new();
    out_scope.set_route("sign-in", None);
    out_scope.set_field("account", "signed_in", Value::Bool(false));
    out_scope.set_field("account", "username", Value::Null);
    out.push(("signed out on sign-in".to_owned(), out_scope));
    // The Sign in key off: signed out on another page.
    let mut off = FixtureScope::new();
    off.set_route("library", None);
    off.set_field("account", "signed_in", Value::Bool(false));
    off.set_field("account", "username", Value::Null);
    out.push(("signed out on library".to_owned(), off));
    for route in ROUTES {
        let mut scope = FixtureScope::new();
        scope.set_route(route, None);
        out.push((format!("signed in on {route}"), scope));
    }
    out
}

#[test]
fn every_header_and_nav_key_reads_on_its_ground() {
    let mut failed = Vec::new();
    for skin in [
        gogo_skins::default(),
        gogo_skins::INSTRUMENT,
        gogo_skins::SLAB,
    ] {
        for mode in [Mode::Dark, Mode::Light] {
            for (what, scope) in scopes() {
                let bad = unreadable(&page_with(skin, mode, &scope));
                if !bad.is_empty() {
                    failed.push(format!("{} {mode:?} {what}: {}", skin.name, bad.join("; ")));
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn the_instrument_sign_in_key_is_a_blue_key_on_and_off() {
    // On the sign-in page the key is on; anywhere else it is off.
    for route in ["sign-in", "library"] {
        let mut scope = FixtureScope::new();
        scope.set_route(route, None);
        scope.set_field("account", "signed_in", Value::Bool(false));
        scope.set_field("account", "username", Value::Null);
        for mode in [Mode::Dark, Mode::Light] {
            let bound = page_with(gogo_skins::INSTRUMENT, mode, &scope);
            let tree = &bound.tree;
            // The header's key, not the sign-in page's own Sign in button.
            let nav = tree.by_name("nav").expect("the header");
            let key = tree
                .iter()
                .find(|&id| {
                    under(tree, id, nav)
                        && tree.get(id).is_some_and(|n| n.a11y.role == Role::Button)
                        && tree.children(id).iter().any(|&k| {
                            matches!(&tree.get(k).expect("a node").kind,
                                Kind::Text { text, .. } if text.eq_ignore_ascii_case("sign in"))
                        })
                })
                .expect("the header's Sign in key");
            let ground = ground(tree, key).unwrap_or_else(|e| panic!("{route} {mode:?}: {e}"));
            let blue = ground.iter().all(|&[r, g, b]| b > r + 0.3 && b > g + 0.2);
            assert!(blue, "{route} {mode:?}: {ground:?}");
        }
    }
}
