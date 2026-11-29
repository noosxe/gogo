//! Every built-in skin offers what the Default skin offers: on the same fictional data,
//! each route can invoke every action Default's can, with the same arguments, whatever it
//! looks like.

use std::collections::BTreeSet;

use gogo_contract::routes::ROUTES;
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::{ArgValue, Binding, DefaultSkin, SkinPackage, UiState, Value};

const TABS: [&str; 7] = [
    "overview",
    "builds",
    "dlc",
    "saves",
    "snapshots",
    "setup",
    "files",
];

/// What a skin does otherwise on purpose: the skin, the route, what the call starts with,
/// and why. None today; add an entry with a reason.
const LEFT_OUT: &[(&str, &str, &str, &str)] = &[];

/// The fictional states the skins are compared on.
fn scopes() -> Vec<(String, FixtureScope)> {
    let mut scopes = vec![
        ("full".to_owned(), FixtureScope::new()),
        ("empty".to_owned(), FixtureScope::emptied()),
        ("no optionals".to_owned(), FixtureScope::without_optionals()),
        ("one item".to_owned(), FixtureScope::single_items()),
    ];
    for saves in [
        "to_pull",
        "to_push",
        "conflicts",
        "disabled",
        "no_remote_config",
    ] {
        let mut scope = FixtureScope::new();
        scope.set_in_call("game.saves", GAME_ID, "state", Value::str(saves));
        scopes.push((format!("saves {saves}"), scope));
    }
    scopes
}

/// The actions `route` of the skin can invoke, over all its views, tabs and ids.
fn calls(pkg: &SkinPackage, route: &str, over: &str, scope: &FixtureScope) -> BTreeSet<String> {
    let ids: &[Option<&str>] = match over {
        "game" => &[Some(GAME_ID)],
        "doctor" => &[None, Some(GAME_ID)],
        _ => &[None],
    };
    let views: Vec<Option<(&str, &str)>> = match over {
        "game" => TABS.iter().map(|t| Some(("tab", *t))).collect(),
        "library" => vec![Some(("view", "grid")), Some(("view", "list"))],
        _ => vec![None],
    };
    let mut out = BTreeSet::new();
    for id in ids {
        let scope = scope.clone().on(over, *id);
        for view in &views {
            let mut ui = UiState::defaults(&pkg.manifest);
            if let Some((name, value)) = view {
                ui.set(&pkg.manifest, name, Value::str(*value))
                    .unwrap_or_else(|e| panic!("{}: {name}={value}: {e}", pkg.manifest.name));
            }
            let binding = Binding {
                scope: &scope,
                ui: &ui,
                mode: pkg.manifest.drawn_mode(),
                default: Some(DefaultSkin { skin: pkg, ui: &ui }),
            };
            let bound = pkg
                .bind_with_fallback(route, &binding)
                .unwrap_or_else(|e| panic!("{}: {route}: {e}", pkg.manifest.name));
            for (_, call) in bound.actions.iter() {
                let args: Vec<String> = call
                    .args
                    .iter()
                    .map(|a| match &a.value {
                        ArgValue::Value(v) => format!("{}={v:?}", a.param.name),
                        ArgValue::OnInput(_) => format!("{}=input", a.param.name),
                    })
                    .collect();
                out.insert(format!("{} {}", call.spec.name, args.join(" ")));
            }
        }
    }
    out
}

#[test]
fn every_built_in_skin_offers_every_action_of_the_default_skin() {
    let default = built_in(gogo_skins::default());
    let mut missing = BTreeSet::new();
    for (state, scope) in scopes() {
        for spec in ROUTES {
            // The shell is compared around each route in turn.
            let pages: Vec<(&str, &str)> = if spec.name == "shell" {
                ROUTES
                    .iter()
                    .filter(|r| r.name != "shell")
                    .map(|r| ("shell", r.name))
                    .collect()
            } else {
                vec![(spec.name, spec.name)]
            };
            for (route, over) in pages {
                let expected = calls(&default, route, over, &scope);
                for skin in gogo_skins::builtin() {
                    let pkg = built_in(*skin);
                    let offered = calls(&pkg, route, over, &scope);
                    for call in expected.difference(&offered) {
                        let left_out = LEFT_OUT.iter().any(|(s, r, start, _)| {
                            *s == skin.name && *r == over && call.starts_with(start)
                        });
                        if !left_out {
                            missing.insert(format!(
                                "{}: {route} over {over} ({state}): {call}",
                                skin.name
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(missing.is_empty(), "not offered:\n{missing:#?}");
}
