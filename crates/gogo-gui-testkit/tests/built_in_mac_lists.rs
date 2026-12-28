//! What the built-in skins offer for a Mac build on the pages that list games (issue
//! #1210): the Library, Updates and Installed apps pages have no control that the app
//! refuses there, also in a list that has Linux builds too, and say what is missing.

mod common;

use common::{buttons, has_text, lay_in, page_at, sticking_out, unreadable, with_update_state};
use gogo_gui_testkit::{FixtureScope, GAME_ID, scenes};
use gogo_skin::expr::Scope as _;
use gogo_skin::{ArgValue, Bound, Mode, Value};
use gogo_ui_ir::{Kind, NodeId};
use gogo_ui_layout::Viewport;

const UPDATING: &str = "Updating isn't available for Mac games yet.";
const REMOVING: &str = "Moving and removing aren't available for Mac games yet. In a terminal, \
                        gogo apps remove <id> removes a game with its saves; gogo apps list \
                        shows the ids.";
const ORPHANED: &str = "Orphaned: games whose menu entry is gone.";
const WIDE: Viewport = Viewport::new(1280.0, 800.0);

/// The games with an update in [`scope`].
const NEWER: [&str; 3] = [GAME_ID, "11", "13"];
/// The actions that work only for a Linux build in an app on Linux, by game.
const PER_GAME: [&str; 3] = ["game.update", "game.move", "game.remove"];
/// Those for all games at once.
const FOR_ALL: [&str; 3] = ["updates.check", "updates.apply_all", "apps.prune_orphaned"];

fn field<'a>(v: &'a mut Value, name: &str) -> &'a mut Value {
    let Value::Map(m) = v else {
        panic!("no record with {name}")
    };
    m.get_mut(name).unwrap_or_else(|| panic!("no {name}"))
}

fn items(v: &mut Value) -> &mut Vec<Value> {
    let Value::List(l) = v else { panic!("no list") };
    l
}

/// `route` of an app on `os`, where the `macs` are Mac builds and the `newer` games have
/// an update.
fn scope(route: &str, os: &str, macs: &[&str], newer: &[&str]) -> FixtureScope {
    let mut scope = FixtureScope::new().on(route, None);
    scope.set_field("app", "os", Value::str(os));
    let mut hint = match scope.var("updates") {
        Some(Value::List(l)) => l[0].clone(),
        other => panic!("{other:?}"),
    };
    let mut hints = Vec::new();
    let with_update = |game: &mut Value| {
        let id = field(game, "id").display();
        let update = if newer.contains(&&*id) {
            *field(game, "status") = Value::str("update_available");
            hint.clone()
        } else {
            Value::Null
        };
        *field(game, "update") = update;
        id
    };
    scope.edit_var("library", |l| {
        for game in items(l) {
            with_update(game);
        }
    });
    scope.edit_var("apps", |apps| {
        for app in items(apps) {
            let id = with_update(field(app, "game"));
            let kind = if macs.contains(&&*id) {
                "app_bundle"
            } else {
                "menu_entry"
            };
            *field(app, "entry_kind") = Value::str(kind);
            if newer.contains(&&*id) {
                hints.push(field(app, "game").clone());
            }
        }
    });
    let rows = hints.into_iter().map(|game| {
        *field(&mut hint, "game") = game;
        hint.clone()
    });
    scope.set_var("updates", Value::List(rows.collect()));
    scope
}

/// The games `name` is offered for, by id, each once.
fn games(b: &Bound, name: &str) -> Vec<String> {
    let calls = b.actions.iter().filter(|(_, c)| c.spec.name == name);
    let mut ids: Vec<_> = calls
        .map(|(_, c)| match &c.args[0].value {
            ArgValue::Value(v) => v.display(),
            other => panic!("{other:?}"),
        })
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn offers(b: &Bound, name: &str) -> bool {
    b.actions.iter().any(|(_, call)| call.spec.name == name)
}

/// The slots of inline plan cards.
fn plans(b: &Bound) -> usize {
    b.plans.iter().filter(|p| p.action.is_some()).count()
}

fn sorted(ids: &[&str]) -> Vec<String> {
    let mut ids: Vec<_> = ids.iter().map(|id| (*id).to_owned()).collect();
    ids.sort();
    ids
}

fn text_node(b: &Bound, word: &str) -> Option<NodeId> {
    b.tree.iter().find(|id| {
        matches!(b.tree.get(*id).map(|n| &n.kind), Some(Kind::Text { text, .. }) if text == word)
    })
}

/// Every skin at the sizes that lay these pages out in their own way.
fn everywhere(route: &str, scope: &FixtureScope, check: &dyn Fn(&str, &Bound, Viewport)) {
    let sizes = [
        (WIDE, false),
        (Viewport::new(640.0, 400.0), false),
        (scenes::big_screen((1280.0, 800.0), 1.75), true),
        (scenes::big_screen((960.0, 600.0), 1.35), true),
    ];
    for skin in gogo_skins::builtin() {
        for (area, big) in sizes {
            let mut scope = scope.clone();
            scope.set_field("app", "big_screen", Value::Bool(big));
            let b = page_at(*skin, Mode::Light, &scope, area);
            let what = format!("{} {route} {}x{}", skin.name, area.width, area.height);
            check(&what, &b, area);
        }
    }
}

#[test]
fn an_app_on_a_mac_offers_none_of_them() {
    // Whatever the sources say the games are.
    for macs in [&["9", "11", "12", "13", GAME_ID][..], &[]] {
        for state in ["none", "download_stopped", "half_laid"] {
            for route in ["library", "updates", "apps"] {
                let mut scope = with_update_state(&scope(route, "mac", macs, &NEWER), state);
                // Its badge brings the default skin's Actions column back.
                scope.edit_var("updates", |hints| {
                    for hint in items(hints) {
                        *field(hint, "removes_dlc") = Value::Bool(true);
                    }
                });
                everywhere(route, &scope, &|what, b, _| {
                    for name in PER_GAME.iter().chain(&FOR_ALL) {
                        assert!(!offers(b, name), "{what}, {state}: {name}");
                    }
                    assert_eq!(plans(b), 0, "{what}, {state}");
                });
            }
        }
    }
}

#[test]
fn a_mixed_list_offers_them_for_the_linux_builds_only() {
    let macs = ["11", "12"];
    for state in ["none", "download_stopped"] {
        let at = |route| with_update_state(&scope(route, "linux", &macs, &NEWER), state);
        for route in ["library", "updates"] {
            everywhere(route, &at(route), &|what, b, _| {
                let got = games(b, "game.update");
                assert_eq!(got, sorted(&[GAME_ID, "13"]), "{what}, {state}");
            });
        }
    }
    everywhere(
        "apps",
        &scope("apps", "linux", &macs, &NEWER),
        &|what, b, _| {
            for name in ["game.move", "game.remove"] {
                let got = games(b, name);
                // Sample Racer (9) downloads, so it is not to be moved.
                let mut want = vec![GAME_ID, "13"];
                if name == "game.remove" {
                    want.push("9");
                }
                assert_eq!(got, sorted(&want), "{what}: {name}");
            }
            assert!(offers(b, "apps.prune_orphaned"), "{what}");
            assert!(has_text(b, ORPHANED) && has_text(b, REMOVING), "{what}");
        },
    );
}

/// "Update all" counts the games it would update; a Mac build is not one.
#[test]
fn update_all_needs_two_linux_builds() {
    for (macs, all, plan) in [
        (&[][..], true, true),
        (&["11"], true, true),
        (&["11", "13"], false, true),
        (&NEWER, false, false),
    ] {
        let scope = scope("updates", "linux", macs, &NEWER);
        everywhere("updates", &scope, &|what, b, _| {
            let what = format!("{what}, Mac builds {macs:?}");
            assert_eq!(!buttons(b, "Update all").is_empty(), all, "{what}");
            assert_eq!(plans(b) == 1, plan, "{what}");
            assert!(offers(b, "updates.check"), "{what}");
            assert_eq!(has_text(b, UPDATING), !macs.is_empty(), "{what}");
        });
    }
}

/// The updates are still said, and each page says what is missing, but not of no games.
#[test]
fn a_mac_still_shows_the_updates_and_says_what_is_missing() {
    let macs = ["9", "11", "12", "13", GAME_ID];
    for skin in gogo_skins::builtin() {
        for os in ["mac", "linux"] {
            let is_mac = os == "mac";
            let what = format!("{} on {os}", skin.name);
            let macs = if is_mac { &macs[..] } else { &[] };
            let page = |scope: &FixtureScope| page_at(*skin, Mode::Light, scope, WIDE);

            let b = page(&scope("updates", os, macs, &NEWER));
            for title in ["Example Quest", "Placeholder Tactics", "1.1.0"] {
                assert!(has_text(&b, title), "{what}: {title}");
            }
            assert_eq!(has_text(&b, UPDATING), is_mac, "{what}");
            let b = page(&scope("updates", os, macs, &[]));
            assert!(has_text(&b, "No updates found."), "{what}");
            assert!(!has_text(&b, UPDATING), "{what}: no updates");

            let b = page(&scope("library", os, macs, &NEWER));
            let said = ["Update 1.1.0", "Version 1.1.0"];
            assert!(said.iter().any(|t| has_text(&b, t)), "{what}");

            let mut apps = scope("apps", os, macs, &NEWER);
            let b = page(&apps);
            assert_eq!(has_text(&b, REMOVING), is_mac, "{what}");
            assert_eq!(has_text(&b, ORPHANED), !is_mac, "{what}");
            // What works on a Mac stays.
            assert!(
                offers(&b, "game.open_folder") && offers(&b, "game.verify"),
                "{what}"
            );
            apps.set_var("apps", Value::List(Vec::new()));
            let b = page(&apps);
            assert!(!has_text(&b, REMOVING), "{what}: no games");
            assert_eq!(has_text(&b, ORPHANED), !is_mac, "{what}: no games");
        }
    }
}

/// The default skin has nothing for its Actions column on a Mac; on Linux it stays, also
/// with no button in it.
#[test]
fn an_empty_actions_column_is_left_out_on_a_mac_only() {
    for skin in gogo_skins::builtin() {
        let column =
            |scope: &FixtureScope| has_text(&page_at(*skin, Mode::Light, scope, WIDE), "Actions");
        let mac = scope("updates", "mac", &NEWER, &NEWER);
        let has_builds = skin.name != "default";
        assert_eq!(column(&mac), has_builds, "{}", skin.name);
        assert!(
            column(&with_update_state(&mac, "half_laid")),
            "{}",
            skin.name
        );
        let mut linux = scope("updates", "linux", &[], &NEWER);
        assert!(column(&linux), "{}", skin.name);
        linux.edit_var("updates", |hints| {
            for hint in items(hints) {
                *field(hint, "state") = Value::str("not_checked");
            }
        });
        assert!(column(&linux), "{}, nothing checked", skin.name);
    }
}

/// The sentences wrap: nothing of them is cut off or sticks out, at any size.
#[test]
fn the_sentences_are_shown_in_full() {
    for (route, sentence) in [("updates", UPDATING), ("apps", REMOVING)] {
        let scope = scope(route, "mac", &NEWER, &NEWER);
        everywhere(route, &scope, &|what, b, area| {
            let laid = lay_in(b, area);
            let node = text_node(b, sentence).unwrap_or_else(|| panic!("{what}: no sentence"));
            assert_eq!(unreadable(b, &laid, node), [""; 0], "{what}");
            let key = b.tree.key(node).expect("a key");
            let out = sticking_out(b, &laid);
            assert!(!out.iter().any(|o| o.starts_with(key)), "{what}: {out:?}");
            if route == "apps" && area.width < 1000.0 {
                let lines = laid.text(node).expect("laid text").size().1;
                assert!(lines > 30.0, "{what}: on one line, {lines} px");
            }
        });
    }
}
