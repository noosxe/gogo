//! S17 (design 26): every built-in skin loads through the public loader with no findings at
//! all, covers every route of the contract and binds each one against the fixture scope
//! without falling back (design 27 §9, §10).

use std::collections::BTreeSet;

use gogo_contract::routes::ROUTES;
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::ir::Kind;
use gogo_skin::{Binding, DefaultSkin, Mode, SkinPackage, UiState, Value};

const TABS: [&str; 7] = [
    "overview",
    "builds",
    "dlc",
    "saves",
    "snapshots",
    "setup",
    "files",
];

fn skins() -> impl Iterator<Item = SkinPackage> {
    gogo_skins::builtin().iter().map(|s| built_in(*s))
}

/// Every built-in skin in every mode it lists.
fn skin_modes() -> Vec<(SkinPackage, Mode)> {
    skins()
        .flat_map(|pkg| {
            let modes = pkg.manifest.modes.clone();
            modes.into_iter().map(move |m| (pkg.clone(), m))
        })
        .collect()
}

/// Binds `route` with the skin itself as the fallback, and fails if it was needed.
#[track_caller]
fn bind((pkg, mode): (&SkinPackage, Mode), route: &str, over: &str, tab: Option<&str>) {
    let what = format!("{}: {route} over {over} {tab:?}", pkg.manifest.name);
    let scope = FixtureScope::new().on(over, (over == "game").then_some(GAME_ID));
    let mut ui = UiState::defaults(&pkg.manifest);
    if let Some(tab) = tab {
        ui.set(&pkg.manifest, "tab", Value::str(tab))
            .unwrap_or_else(|e| panic!("{what}: {e}"));
    }
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode,
        default: Some(DefaultSkin { skin: pkg, ui: &ui }),
    };
    let bound = pkg
        .bind_with_fallback(route, &binding)
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    bound.tree.validate().expect("a valid tree");
    assert!(bound.fallbacks.is_empty(), "{what}: {:?}", bound.fallbacks);
}

#[test]
fn every_built_in_skin_loads_with_no_errors_and_no_warnings() {
    for (listed, pkg) in gogo_skins::builtin().iter().zip(skins()) {
        assert!(pkg.report().findings().is_empty(), "{}", pkg.report());
        assert!(pkg.report().is_clean(), "{}", pkg.report());
        assert_eq!(pkg.manifest.name, listed.name);
    }
}

#[test]
fn every_built_in_skin_covers_every_route_of_the_contract() {
    let contract: BTreeSet<&str> = ROUTES.iter().map(|r| r.name).collect();
    for pkg in skins() {
        let covered: BTreeSet<&str> = pkg.routes.keys().map(String::as_str).collect();
        assert_eq!(covered, contract, "{}", pkg.manifest.name);
    }
}

#[test]
fn every_route_binds_alone_and_inside_the_shell() {
    for (pkg, mode) in skin_modes() {
        for route in ROUTES.iter().map(|r| r.name).filter(|r| *r != "shell") {
            bind((&pkg, mode), route, route, None);
            bind((&pkg, mode), "shell", route, None);
        }
    }
}

#[test]
fn the_game_route_binds_on_every_tab() {
    for (pkg, mode) in skin_modes() {
        for tab in TABS {
            bind((&pkg, mode), "game", "game", Some(tab));
            bind((&pkg, mode), "shell", "game", Some(tab));
        }
    }
}

/// Signed out, the library and the sign-in page offer to sign in, in words.
#[test]
fn signed_out_is_said_and_offers_to_sign_in() {
    for (pkg, mode) in skin_modes() {
        for route in ["library", "sign-in"] {
            let mut scope = FixtureScope::new().on(route, None);
            scope.set_field("account", "signed_in", Value::Bool(false));
            let ui = UiState::defaults(&pkg.manifest);
            let binding = Binding {
                scope: &scope,
                ui: &ui,
                mode,
                default: None,
            };
            let tree = pkg
                .bind(route, &binding)
                .unwrap_or_else(|e| panic!("{route}: {e}"))
                .tree;
            let said = tree.iter().filter_map(|id| tree.get(id)).any(|node| {
                matches!(&node.kind, Kind::Text { text, .. } if text.to_lowercase().starts_with("sign in"))
            });
            assert!(said, "{}: {route} does not say sign in", pkg.manifest.name);
        }
    }
}

/// A state is a word on screen, never a colour alone (S18).
#[test]
fn a_jobs_state_and_a_games_status_are_written_out() {
    for (pkg, mode) in skin_modes() {
        for (route, word) in [
            ("queue", "running"),
            ("queue", "queued"),
            ("library", "downloading"),
            ("library", "ready"),
        ] {
            let scope = FixtureScope::new().on(route, None);
            let ui = UiState::defaults(&pkg.manifest);
            let binding = Binding {
                scope: &scope,
                ui: &ui,
                mode,
                default: None,
            };
            let tree = pkg
                .bind(route, &binding)
                .unwrap_or_else(|e| panic!("{route}: {e}"))
                .tree;
            let written = tree.iter().filter_map(|id| tree.get(id)).any(
                |node| matches!(&node.kind, Kind::Text { text, .. } if text.to_lowercase() == word),
            );
            assert!(
                written,
                "{}: {route} does not say {word}",
                pkg.manifest.name
            );
        }
    }
}
