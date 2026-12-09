//! What the Default skin shows on each route beyond the game page, state by state: the
//! content is there, not only a tree that binds.

use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::ir::{Kind, Tree};
use gogo_skin::{Binding, DefaultSkin, Mode, SkinPackage, UiState, Value};

fn skin() -> SkinPackage {
    let d = gogo_skins::default();
    match SkinPackage::from_files(d.name, d.to_files()) {
        Ok(p) => p,
        Err(r) => panic!("{r}"),
    }
}

/// Binds `route` with the `ui` values given, and fails on any fallback.
fn bind(route: &str, scope: &FixtureScope, ui_values: &[(&str, &str)]) -> Tree {
    let pkg = skin();
    let mut ui = UiState::defaults(&pkg.manifest);
    for (name, value) in ui_values {
        ui.set(&pkg.manifest, name, Value::str(*value))
            .unwrap_or_else(|e| panic!("{name}={value}: {e}"));
    }
    let b = Binding {
        scope,
        ui: &ui,
        mode: Mode::Dark,
        default: Some(DefaultSkin {
            skin: &pkg,
            ui: &ui,
        }),
    };
    let bound = pkg
        .bind_with_fallback(route, &b)
        .unwrap_or_else(|e| panic!("{route}: {e}"));
    bound.tree.validate().expect("a valid tree");
    assert!(bound.fallbacks.is_empty(), "{:?}", bound.fallbacks);
    bound.tree
}

fn on(route: &str) -> FixtureScope {
    FixtureScope::new().on(route, None)
}

/// Every text drawn and every accessible name.
fn words(tree: &Tree) -> Vec<String> {
    let mut out = Vec::new();
    for node in tree.iter().filter_map(|id| tree.get(id)) {
        if let Kind::Text { text, .. } = &node.kind {
            out.push(text.to_string());
        }
        if let Some(name) = &node.a11y.name {
            out.push(name.to_string());
        }
    }
    out
}

#[track_caller]
fn shows(words: &[String], expected: &[&str]) {
    for e in expected {
        assert!(
            words.iter().any(|w| w.contains(e)),
            "no `{e}` in {words:#?}"
        );
    }
}

#[track_caller]
fn hides(words: &[String], unexpected: &[&str]) {
    for e in unexpected {
        assert!(!words.iter().any(|w| w.contains(e)), "`{e}` in {words:#?}");
    }
}

fn record<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Map(fields.map(|(k, v)| (k.to_owned(), v)).into_iter().collect())
}

fn list(items: Vec<Value>) -> Value {
    Value::List(items)
}

#[test]
fn sign_in_offers_signing_in_or_out() {
    let signed_in = words(&bind("sign-in", &on("sign-in"), &[]));
    shows(
        &signed_in,
        &["Signed in", "player-one", "Sign out and delete local data"],
    );
    hides(&signed_in, &["Sign in to GOG"]);

    let mut scope = on("sign-in");
    scope.set_field("account", "signed_in", Value::Bool(false));
    scope.set_field("account", "username", Value::Null);
    let signed_out = words(&bind("sign-in", &scope, &[]));
    shows(&signed_out, &["Sign in to GOG", "Login page"]);
    hides(&signed_out, &["Sign out"]);
}

#[test]
fn the_library_shows_every_game_in_both_views() {
    for view in ["grid", "list"] {
        let w = words(&bind("library", &on("library"), &[("view", view)]));
        shows(
            &w,
            &[
                "12 games",
                "Example Quest",
                "Pattern Peaks",
                "Play Placeholder Tactics",
                "Update Example Quest",
                "Details of Draft Kingdoms",
            ],
        );
        hides(
            &w,
            &["Play Draft Kingdoms", "Play Mock Harbor", "No games yet"],
        );
    }
}

#[test]
fn the_library_says_when_it_is_empty_or_signed_out() {
    let mut scope = on("library");
    scope.set_var("library", list(Vec::new()));
    scope.set_field("account", "signed_in", Value::Bool(false));
    for view in ["grid", "list"] {
        let w = words(&bind("library", &scope, &[("view", view)]));
        shows(&w, &["No games yet", "You are signed out"]);
    }
}

/// A job of the queue in `state`, from the fixture's first.
fn job_in(state: &str) -> FixtureScope {
    use gogo_skin::expr::Scope;
    let mut scope = on("queue");
    let Some(Value::List(jobs)) = scope.var("queue") else {
        panic!("no queue")
    };
    let Value::Map(mut job) = jobs[0].clone() else {
        panic!("not a job")
    };
    job.insert("state".to_owned(), Value::str(state));
    scope.set_var("queue", list(vec![Value::Map(job)]));
    scope
}

#[test]
fn each_job_state_offers_its_own_controls() {
    const ALL: [&str; 4] = ["Pause ", "Resume ", "Retry ", "Cancel "];
    for (state, offered) in [
        ("queued", &["Pause ", "Cancel "][..]),
        ("running", &["Pause ", "Cancel "]),
        ("paused", &["Resume ", "Cancel "]),
        ("failed", &["Retry "]),
        ("cancelled", &["Resume "]),
        ("done", &[]),
    ] {
        let w = words(&bind("queue", &job_in(state), &[]));
        let label = gogo_contract::label::label(state);
        shows(&w, &["Sample Racer", &label]);
        for control in ALL {
            let name = format!("{control}Sample Racer");
            assert_eq!(
                w.contains(&name),
                offered.contains(&control),
                "{state}: {name}"
            );
        }
    }
}

#[test]
fn the_queue_shows_steps_files_errors_and_the_empty_state() {
    let w = words(&bind("queue", &on("queue"), &[]));
    shows(
        &w,
        &[
            "1 active · 2 queued",
            "62%",
            "Check the build",
            "data/tracks.pak",
            "Files don't match",
            "Repair Template Tales",
        ],
    );
    let mut scope = on("queue");
    scope.set_var("queue", list(Vec::new()));
    shows(&words(&bind("queue", &scope, &[])), &["Nothing is queued"]);
}

/// The fixture's `updates` route with its one update twice: "Update all" shows from two.
fn two_updates() -> FixtureScope {
    use gogo_skin::expr::Scope as _;
    let mut scope = FixtureScope::new().on("updates", None);
    let Some(Value::List(hints)) = scope.var("updates").cloned() else {
        panic!("no updates")
    };
    let one = hints.first().cloned().expect("an update in the fixture");
    scope.set_var("updates", Value::List(vec![one; 2]));
    scope
}

#[test]
fn updates_lists_the_hints_and_says_when_there_are_none() {
    // One update is its row's own "Update"; two add "Update all".
    let w = words(&bind("updates", &on("updates"), &[]));
    shows(&w, &["Example Quest", "1.0.2", "1.1.0"]);
    hides(&w, &["Update all"]);
    shows(
        &words(&bind("updates", &two_updates(), &[])),
        &["Update all"],
    );
    hides(&w, &["Removes DLC", "up to date"]);

    let mut scope = on("updates");
    scope.set_var("updates", list(Vec::new()));
    let w = words(&bind("updates", &scope, &[]));
    shows(&w, &["No updates found"]);
    hides(&w, &["Update all"]);
}

#[test]
fn the_shell_offers_signing_in_only_when_signed_out() {
    let mut scope = on("library");
    hides(&words(&bind("shell", &scope, &[])), &["Sign in"]);
    scope.set_field("account", "signed_in", Value::Bool(false));
    shows(&words(&bind("shell", &scope, &[])), &["Sign in"]);
}

#[test]
fn saves_shows_each_installed_games_state_and_offers_what_it_allows() {
    let w = words(&bind("saves", &on("saves"), &[]));
    shows(
        &w,
        &[
            "In sync",
            "Newer on this machine",
            "Conflicts",
            "Cloud saves off",
            "No cloud saves for this game",
            "Saves/campaign.sav",
            "Uploading (Push and Sync)",
            // Only the counts that are not zero.
            "1 to upload",
            "1 conflict",
            "Pull saves of Example Quest",
            "Back up cloud saves of Example Quest",
            "Check now: saves of Stub Valley",
        ],
    );
    // Off or unsupported: nothing to move. And while cloud writes are off, nothing
    // that would write is offered.
    hides(
        &w,
        &[
            "Push saves of Mock Harbor",
            "Pull saves of Stub Valley",
            "Back up cloud saves of Mock Harbor",
            "Back up cloud saves of Stub Valley",
            "Push saves of Example Quest",
            "Sync saves of Example Quest",
        ],
    );

    let mut scope = on("saves");
    scope.set_call("game.saves", "9", writable("to_push"));
    let w = words(&bind("saves", &scope, &[]));
    for button in ["Push saves of ", "Sync saves of "] {
        assert!(w.iter().any(|w| w.starts_with(button)), "{button}: {w:?}");
    }

    let mut scope = on("saves");
    scope.set_var("apps", list(Vec::new()));
    shows(&words(&bind("saves", &scope, &[])), &["No installed games"]);
}

#[test]
fn the_saves_intro_says_uploading_is_off_only_while_it_is() {
    const PULL: &str = "Pull downloads your saves from GOG.";
    const OFF: &str = "isn't switched on yet";

    let w = words(&bind("saves", &on("saves"), &[]));
    shows(&w, &[PULL, OFF]);

    // The flag is app-wide, so every game's saves carry it.
    let mut scope = on("saves");
    for id in 1..=12 {
        scope.set_call("game.saves", &id.to_string(), writable("to_push"));
    }
    let w = words(&bind("saves", &scope, &[]));
    shows(&w, &[PULL]);
    hides(&w, &[OFF]);
}

/// A game's saves while cloud writes are on.
fn writable(state: &str) -> Value {
    let count = record([
        ("pull", Value::Num(0.0)),
        ("push", Value::Num(1.0)),
        ("delete", Value::Num(0.0)),
        ("conflict", Value::Num(0.0)),
    ]);
    record([
        ("state", Value::str(state)),
        ("last_sync", Value::Null),
        ("counts", count),
        ("files", list(Vec::new())),
        ("quota", Value::Null),
        ("checked_at", Value::Null),
        ("notes", list(Vec::new())),
        ("skipped", list(Vec::new())),
        ("cloud_writes", Value::Bool(true)),
    ])
}

#[test]
fn apps_lists_installed_games_and_their_actions() {
    let w = words(&bind("apps", &on("apps"), &[]));
    shows(
        &w,
        &[
            "proton-9",
            "Never launched",
            "Play Placeholder Tactics",
            "Remove game Example Quest",
            "Remove game, keep settings: Example Quest",
            "Remove orphaned games",
            "games whose menu entry is gone",
        ],
    );
    hides(&w, &["Play Mock Harbor"]);

    let mut scope = on("apps");
    scope.set_var("apps", list(Vec::new()));
    shows(&words(&bind("apps", &scope, &[])), &["No installed games"]);
}

#[test]
fn runtimes_lists_both_catalogs() {
    let w = words(&bind("runtimes", &on("runtimes"), &[]));
    shows(
        &w,
        &[
            "proton-8",
            "vkd3d",
            "8.0-5",
            "no game",
            "none",
            "Install latest d7vk",
            "Remove unused versions of dxvk",
        ],
    );
    hides(&w, &["Remove unused versions of d7vk"]);

    let mut scope = on("runtimes");
    scope.set_var("runtimes", list(Vec::new()));
    scope.set_var("renderers", list(Vec::new()));
    shows(
        &words(&bind("runtimes", &scope, &[])),
        &["No runtimes", "No renderers"],
    );
}

#[test]
fn doctor_shows_one_games_checks_only_when_asked_for_it() {
    let all = words(&bind("doctor", &on("doctor"), &[]));
    shows(&all, &["Sample Racer", "3 ok · 1 warning · 0 failed"]);
    // One game has a warning and the other is clean: one mark, a badge's name and text.
    let marks = |word: &str| all.iter().filter(|w| *w == word).count();
    assert_eq!((marks("Warning"), marks("Failed")), (2, 0), "{all:#?}");
    hides(&all, &["No Vulkan device found", "Run again"]);

    let one = FixtureScope::new().on("doctor", Some(GAME_ID));
    let one = words(&bind("doctor", &one, &[]));
    shows(
        &one,
        &["Example Quest", "No Vulkan device found", "Run again"],
    );
    // Stopping is offered only while the `processes` check warns.
    hides(&one, &["Stop leftover processes"]);

    for (result, offered) in [("warn", true), ("ok", false)] {
        let mut left = FixtureScope::new().on("doctor", Some(GAME_ID));
        let check = record([
            ("name", Value::str("processes")),
            ("result", Value::str(result)),
            ("message", Value::str("2 process(es) still running")),
            ("hint", Value::str("")),
            ("fix", Value::Null),
        ]);
        left.set_in_call("game.doctor", GAME_ID, "checks", list(vec![check]));
        let said = words(&bind("doctor", &left, &[]));
        if offered {
            shows(&said, &["Stop leftover processes"]);
        } else {
            hides(&said, &["Stop leftover processes"]);
        }
    }

    // Linux only, whatever a macOS doctor's check says.
    let mut mac = FixtureScope::new().on("doctor", Some(GAME_ID));
    mac.set_field("app", "os", Value::str("mac"));
    let check = record([
        ("name", Value::str("processes")),
        ("result", Value::str("warn")),
        ("message", Value::str("1 process(es) still running")),
        ("hint", Value::str("")),
        ("fix", Value::Null),
    ]);
    mac.set_in_call("game.doctor", GAME_ID, "checks", list(vec![check]));
    hides(
        &words(&bind("doctor", &mac, &[])),
        &["Stop leftover processes"],
    );

    let mut empty = on("doctor");
    empty.set_var("doctor.all", list(Vec::new()));
    shows(
        &words(&bind("doctor", &empty, &[])),
        &["Nothing to check yet"],
    );
}

#[test]
fn settings_has_controls_for_the_skin_keys_and_lists_the_rest() {
    let w = words(&bind("settings", &on("settings"), &[]));
    shows(
        &w,
        &[
            "Use the default skin",
            "Reduced motion",
            "Big screen",
            "Limit downloads to 10 MB/s",
            "snapshots.keep_auto",
            "Open settings file",
        ],
    );
    shows(
        &w,
        &[
            "Use the system mode",
            "Use the dark mode",
            "Use the light mode",
        ],
    );

    // With no settings at all there is nothing to control, and nothing fails.
    let mut scope = on("settings");
    scope.set_var("settings", list(Vec::new()));
    let w = words(&bind("settings", &scope, &[]));
    shows(&w, &["Open settings file"]);
    hides(&w, &["Reduced motion", "Limit downloads"]);
}

#[test]
fn about_shows_what_the_app_says_of_itself() {
    let w = words(&bind("about", &on("about"), &[]));
    shows(
        &w,
        &["Version 0.0.0-test", "Skin format 1.0", "Running on Linux"],
    );
}
