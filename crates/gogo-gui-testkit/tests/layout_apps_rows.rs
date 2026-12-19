//! An installed app's row of actions on the Default and Instrument skins (issues #895,
//! #896): five actions in view, the rest in its menu, and a job under way leaves only the
//! folder there.

mod common;

use common::apps::{TITLE, app, bind_apps, buttons_in_view, entry, field, items, menu, with};
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::Value;

const SKINS: [gogo_skins::BuiltinSkin; 2] = [gogo_skins::DEFAULT, gogo_skins::INSTRUMENT];

/// Notes in `bad` that `got` is not `want`.
fn same<T: PartialEq + std::fmt::Debug>(bad: &mut Vec<String>, got: T, want: T, what: &str) {
    if got != want {
        bad.push(format!("{what}: {got:?}, not {want:?}"));
    }
}

#[test]
fn an_idle_apps_row_shows_five_actions_and_keeps_the_rest_in_its_menu() {
    let mut bad = Vec::new();
    for skin in SKINS {
        let pkg = built_in(skin);
        let skin = skin.name;
        let bound = bind_apps(&pkg, &app("ready", &[]));
        same(
            &mut bad,
            buttons_in_view(&bound),
            [
                format!("Play {TITLE}"),
                format!("Details of {TITLE}"),
                format!("More actions for {TITLE}"),
                format!("Remove game {TITLE}"),
                format!("Remove game, keep settings: {TITLE}"),
            ]
            .to_vec(),
            &format!("{skin} buttons"),
        );
        // What each entry calls is what its button called.
        same(
            &mut bad,
            menu(&bound),
            [
                entry("Open folder of", "game.open_folder", &[GAME_ID, "game"]),
                entry("Verify", "game.verify", &[GAME_ID]),
                entry("Run setup for", "game.setup", &[GAME_ID]),
                entry("Move", "game.move", &[GAME_ID, "chosen"]),
                entry(
                    "Move to default folder:",
                    "game.move",
                    &[GAME_ID, "default"],
                ),
            ]
            .to_vec(),
            &format!("{skin} menu"),
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn a_download_or_set_up_under_way_leaves_only_the_folder_in_the_menu() {
    let mut bad = Vec::new();
    for skin in SKINS {
        let pkg = built_in(skin);
        let skin = skin.name;
        let names = |scope: &FixtureScope| -> Vec<String> {
            menu(&bind_apps(&pkg, scope))
                .into_iter()
                .map(|(name, ..)| name)
                .collect()
        };
        let folder = [format!("Open folder of {TITLE}")];
        // The app says so in the queue, and leaves the installed game's status as it was.
        let kinds = [
            "download",
            "update",
            "setup",
            "dlc_add",
            "dlc_remove",
            "move",
            "verify",
            "rollback",
        ];
        for kind in kinds {
            for state in ["queued", "running", "paused"] {
                let scope = app("ready", &[(kind, state)]);
                same(
                    &mut bad,
                    names(&scope),
                    folder.to_vec(),
                    &format!("{skin} {kind} {state}"),
                );
            }
        }
        for status in ["downloading", "setting_up", "queued", "paused"] {
            same(
                &mut bad,
                names(&app(status, &[])),
                folder.to_vec(),
                &format!("{skin} {status}"),
            );
        }
        // A job that is over, or one that leaves the files alone, hides nothing.
        for job in [
            ("download", "done"),
            ("download", "failed"),
            ("setup", "cancelled"),
            ("verify", "done"),
            ("saves", "running"),
            ("snapshot", "running"),
            ("remove", "queued"),
        ] {
            same(
                &mut bad,
                names(&app("ready", &[job])).len(),
                5,
                &format!("{skin} {job:?}"),
            );
        }
        // A job about no game, a runtime's install, is nobody's.
        let mut scope = app("ready", &[("download", "running")]);
        let job = items(&scope, "queue")[0].clone();
        scope.set_var("queue", Value::List(vec![with(&job, "game", Value::Null)]));
        same(
            &mut bad,
            names(&scope).len(),
            5,
            &format!("{skin}: no game"),
        );
        // Nor does another game's.
        let mut scope = app("ready", &[("download", "running")]);
        let job = items(&scope, "queue")[0].clone();
        let other = with(field(&job, "game"), "id", Value::str("another"));
        scope.set_var("queue", Value::List(vec![with(&job, "game", other)]));
        same(
            &mut bad,
            names(&scope).len(),
            5,
            &format!("{skin}: another game"),
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
