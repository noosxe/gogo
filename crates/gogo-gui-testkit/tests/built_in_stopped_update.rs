//! A stopped update on the library's cards and the Updates page's rows (issue #1037): the
//! card says "Continue update" for a download that stopped and "Finish update" for a lay
//! that stopped, in text and not by colour alone, and never offers a fresh "Update".

mod common;

use common::{buttons, has_text, page_at, with_update_state};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::expr::Scope as _;
use gogo_skin::{Mode, Value};
use gogo_ui_layout::Viewport;

const TITLE: &str = "Example Quest";

/// The buttons of the page that act on the fixture game, as (name, action, arguments).
fn of_game(b: &gogo_skin::Bound) -> Vec<(String, &'static str, String)> {
    buttons(b, "")
        .into_iter()
        .map(|(n, a, args)| (n, a, args.join(" ")))
        .filter(|(_, a, args)| {
            args == GAME_ID && *a == "game.update" || *args == format!("game {GAME_ID}")
        })
        .collect()
}

fn surfaces() -> [(&'static str, FixtureScope); 2] {
    let mut updates = FixtureScope::new().on("updates", None);
    // One update, so the page is a single row.
    let Some(Value::List(hints)) = updates.var("updates").cloned() else {
        panic!("no updates")
    };
    updates.set_var("updates", Value::List(vec![hints[0].clone()]));
    [
        ("library", FixtureScope::new().on("library", None)),
        ("updates", updates),
    ]
}

#[test]
fn a_stopped_update_has_its_own_key_and_never_a_fresh_update() {
    for skin in gogo_skins::builtin() {
        for mode in [Mode::Light, Mode::Dark] {
            for (surface, base) in surfaces() {
                let at = |state: &str| {
                    let b = page_at(
                        *skin,
                        mode,
                        &with_update_state(&base, state),
                        Viewport::new(1280.0, 800.0),
                    );
                    (of_game(&b), b)
                };
                let what = |state: &str| format!("{} {mode:?} {surface} {state}", skin.name);

                // No state: the Update key as before.
                let (none, _) = at("none");
                let updates: Vec<_> = none
                    .iter()
                    .filter(|b| b.1 == "game.update" && b.2 == GAME_ID)
                    .collect();
                assert_eq!(updates.len(), 1, "{}: {none:?}", what("none"));
                assert_eq!(updates[0].0, format!("Update {TITLE}"));
                assert_eq!(updates[0].2, GAME_ID);
                assert!(
                    none.iter().all(|b| !b.0.contains("update of")),
                    "{}",
                    what("none")
                );

                // A download that stopped: the same action, so the plan card still comes up
                // and asks before anything runs, under a name that says what it does.
                let (stopped, b) = at("download_stopped");
                assert_eq!(
                    stopped
                        .iter()
                        .filter(|b| b.1 == "game.update")
                        .collect::<Vec<_>>(),
                    [&(
                        format!("Continue update of {TITLE}"),
                        "game.update",
                        GAME_ID.to_owned()
                    )],
                    "{}: {stopped:?}",
                    what("download_stopped")
                );
                assert!(
                    has_text(&b, "Continue update"),
                    "{}",
                    what("download_stopped")
                );
                assert!(
                    stopped.iter().all(|b| b.0 != format!("Update {TITLE}")),
                    "{}",
                    what("download_stopped")
                );

                // A lay that stopped: the key opens the game page, which has the finish and
                // undo cards with their own confirms. No card arms `game.update` or the
                // finish by itself.
                let (laid, b) = at("half_laid");
                // The key to the game page is left out while an update is stopped: the card has
                // no room for it beside the longer keys, and "Finish update" opens that page.
                for (list, state) in [
                    (&none, "none"),
                    (&stopped, "download_stopped"),
                    (&laid, "half_laid"),
                ] {
                    let details = list.iter().any(|b| b.0.starts_with("Details of"));
                    assert_eq!(
                        details,
                        state == "none" && surface == "library",
                        "{}",
                        what(state)
                    );
                }
                assert!(
                    laid.iter().all(|b| b.1 != "game.update"),
                    "{}: {laid:?}",
                    what("half_laid")
                );
                let finish: Vec<_> = laid
                    .iter()
                    .filter(|b| b.0 == format!("Finish update of {TITLE}"))
                    .collect();
                assert_eq!(finish.len(), 1, "{}: {laid:?}", what("half_laid"));
                assert_eq!(finish[0].1, "nav.go");
                assert_eq!(finish[0].2, format!("game {GAME_ID}"));
                assert!(has_text(&b, "Finish update"), "{}", what("half_laid"));
                assert!(
                    laid.iter()
                        .all(|b| !b.1.starts_with("game.update_") && b.1 != "updates.apply_all"),
                    "{}: {laid:?}",
                    what("half_laid")
                );
            }
        }
    }
}

/// "Update all" asks through the same plan card, whatever a game's update state is.
#[test]
fn a_stopped_update_leaves_update_all_alone() {
    for skin in gogo_skins::builtin() {
        let mut scope = FixtureScope::new().on("updates", None);
        let Some(Value::List(hints)) = scope.var("updates").cloned() else {
            panic!("no updates")
        };
        scope.set_var("updates", Value::List(vec![hints[0].clone(); 2]));
        let b = page_at(
            *skin,
            Mode::Light,
            &with_update_state(&scope, "download_stopped"),
            Viewport::new(1280.0, 800.0),
        );
        let all = buttons(&b, "Update all");
        assert_eq!(all.len(), 1, "{}: {all:?}", skin.name);
        assert_eq!(all[0].1, "updates.apply_all");
    }
}

/// A download that stopped when the cached builds list no longer has the build: no update
/// hint, so no "Continue update" (design 25), and Details is the card's way to the game page.
#[test]
fn a_stopped_download_with_no_update_hint_keeps_its_details_key() {
    for skin in gogo_skins::builtin() {
        let mut scope =
            with_update_state(&FixtureScope::new().on("library", None), "download_stopped");
        let Some(Value::List(mut games)) = scope.var("library").cloned() else {
            panic!("no library")
        };
        for game in &mut games {
            if let Value::Map(g) = game {
                g.insert("update".to_owned(), Value::Null);
            }
        }
        scope.set_var("library", Value::List(games));
        let b = page_at(*skin, Mode::Light, &scope, Viewport::new(1280.0, 800.0));
        let keys = of_game(&b);
        assert!(
            keys.iter().all(|k| k.1 != "game.update"),
            "{}: {keys:?}",
            skin.name
        );
        let details: Vec<_> = keys
            .iter()
            .filter(|k| k.0 == format!("Details of {TITLE}"))
            .collect();
        assert_eq!(details.len(), 1, "{}: {keys:?}", skin.name);
        assert_eq!(details[0].1, "nav.go");
        assert_eq!(details[0].2, format!("game {GAME_ID}"));
    }
}
