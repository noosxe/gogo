//! The choices every built-in skin offers on Settings and Queue: all the built-in skins
//! are listed, and the chosen one of a row looks different from the others.

use gogo_gui_testkit::{FixtureScope, built_in};
use gogo_skin::ir::{Node, Tree};
use gogo_skin::{Binding, DefaultSkin, Mode, SkinPackage, UiState};

fn skins() -> impl Iterator<Item = SkinPackage> {
    gogo_skins::builtin().iter().map(|s| built_in(*s))
}

fn bind(pkg: &SkinPackage, route: &str) -> Tree {
    let scope = FixtureScope::new().on(route, None);
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: Mode::Dark,
        default: Some(DefaultSkin { skin: pkg, ui: &ui }),
    };
    let bound = pkg
        .bind_with_fallback(route, &binding)
        .unwrap_or_else(|e| panic!("{}: {route}: {e}", pkg.manifest.name));
    assert!(bound.fallbacks.is_empty(), "{:?}", bound.fallbacks);
    bound.tree
}

fn named<'t>(tree: &'t Tree, name: &str) -> &'t Node {
    tree.iter()
        .filter_map(|id| tree.get(id))
        .find(|n| n.a11y.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no `{name}`"))
}

/// `chosen` is painted unlike every one of `others`, and they are painted alike.
#[track_caller]
fn marked(skin: &str, tree: &Tree, chosen: &str, others: &[String]) {
    let chosen_paint = &named(tree, chosen).paint;
    let first = &named(tree, &others[0]).paint;
    for other in others {
        let paint = &named(tree, other).paint;
        assert!(
            paint != chosen_paint,
            "{skin}: `{chosen}` looks like `{other}`"
        );
        assert!(paint == first, "{skin}: `{other}` is marked too");
    }
}

#[test]
fn settings_lists_every_built_in_skin_and_marks_the_chosen_one() {
    // The fictional data's chosen skin is the default one, whichever skin draws it.
    let others: Vec<String> = gogo_skins::builtin()
        .iter()
        .filter(|s| s.name != "default")
        .map(|s| format!("Use the {} skin", s.name))
        .collect();
    assert_eq!(others.len() + 1, gogo_skins::builtin().len());
    for pkg in skins() {
        let tree = bind(&pkg, "settings");
        marked(&pkg.manifest.name, &tree, "Use the default skin", &others);
    }
}

#[test]
fn the_chosen_rate_limit_is_marked() {
    let others: Vec<String> = [1, 10, 50]
        .map(|mb| format!("Limit downloads to {mb} MB/s"))
        .into();
    for pkg in skins() {
        for route in ["settings", "queue"] {
            let tree = bind(&pkg, route);
            let name = format!("{}: {route}", pkg.manifest.name);
            marked(&name, &tree, "Download without a rate limit", &others);
        }
    }
}
