//! The choices every built-in skin offers on Settings and Queue: all the built-in skins
//! are listed, and the chosen one of a row looks different from the others. The rate
//! limit is worded the same wherever it is shown.

use gogo_gui_testkit::{FixtureScope, built_in};
use gogo_skin::expr::Scope;
use gogo_skin::ir::{Kind, Node, Tree};
use gogo_skin::{Binding, DefaultSkin, Mode, SkinPackage, UiState, Value};

fn skins() -> impl Iterator<Item = SkinPackage> {
    gogo_skins::builtin().iter().map(|s| built_in(*s))
}

fn bind(pkg: &SkinPackage, route: &str) -> Tree {
    bind_in(pkg, route, &FixtureScope::new().on(route, None))
}

fn bind_in(pkg: &SkinPackage, route: &str, scope: &FixtureScope) -> Tree {
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope,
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

/// The fixture on `route` with the download rate limit at `limit` bytes per second.
fn limited(route: &str, limit: Option<f64>) -> FixtureScope {
    // The shell draws the current route, so it needs one.
    let current = if route == "shell" { "library" } else { route };
    let mut scope = FixtureScope::new().on(current, None);
    let Some(Value::Map(mut summary)) = scope.var("queue.summary").cloned() else {
        panic!("the fixture has a queue summary");
    };
    summary.insert(
        "rate_limit".to_owned(),
        limit.map_or(Value::Null, Value::Num),
    );
    scope.set_var("queue.summary", Value::Map(summary));
    let Some(Value::List(mut rows)) = scope.var("settings").cloned() else {
        panic!("the fixture has settings");
    };
    for row in &mut rows {
        if let Value::Map(row) = row
            && row.get("key") == Some(&Value::str("download.limit"))
        {
            row.insert("value".to_owned(), Value::Num(limit.unwrap_or(0.0)));
        }
    }
    scope.set_var("settings", Value::List(rows));
    scope
}

#[test]
fn the_rate_limit_is_worded_the_same_everywhere() {
    for (limit, word) in [(None, "unlimited"), (Some(10_000_000.0), "10.0 MB/s")] {
        let said = format!("rate limit: {}", word.to_lowercase());
        for pkg in skins() {
            for route in ["shell", "queue", "settings"] {
                let tree = bind_in(&pkg, route, &limited(route, limit));
                let texts: Vec<String> = tree
                    .iter()
                    .filter_map(|id| tree.get(id))
                    .filter_map(|n| match &n.kind {
                        Kind::Text { text, .. } => Some(text.to_string()),
                        _ => None,
                    })
                    .collect();
                let at = format!("{}: {route}, {limit:?}", pkg.manifest.name);
                // Instrument's queue titles a card "Rate limit" and gives the value alone.
                let carded = texts.iter().any(|t| t.eq_ignore_ascii_case("Rate limit"))
                    && texts.iter().any(|t| t == word);
                assert!(
                    carded || texts.iter().any(|t| t.to_lowercase().contains(&said)),
                    "{at}: no `{said}` in {texts:#?}"
                );
                assert!(
                    !texts
                        .iter()
                        .any(|t| t == "off" || t.to_lowercase().contains("limit off")),
                    "{at}: {texts:#?}"
                );
            }
        }
    }
}
