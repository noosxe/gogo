//! The built-in skins over data that isn't there: every route, tab and view binds when lists
//! are empty or hold one item and optional fields are null (design 26 §3, design 27 §7). The
//! tests of the words themselves are of the Default skin.
//! A missing part leaves no `null`, no dangling separator and no half-written line.

mod common;

use common::{TABS, words};
use gogo_contract::routes::ROUTES;
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::expr::Scope;
use gogo_skin::ir::Tree;
use gogo_skin::{Binding, DefaultSkin, Mode, SkinPackage, UiState, Value};

fn skin() -> SkinPackage {
    let d = gogo_skins::default();
    match SkinPackage::from_files(d.name, d.to_files()) {
        Ok(p) => p,
        Err(r) => panic!("{r}"),
    }
}

/// Binds `route` of `scope`, and fails on an error or a fallback.
#[track_caller]
fn bind(
    pkg: &SkinPackage,
    route: &str,
    scope: &FixtureScope,
    ui_value: Option<(&str, &str)>,
) -> Tree {
    bind_in(pkg, pkg.manifest.drawn_mode(None), route, scope, ui_value)
}

#[track_caller]
fn bind_in(
    pkg: &SkinPackage,
    mode: Mode,
    route: &str,
    scope: &FixtureScope,
    ui_value: Option<(&str, &str)>,
) -> Tree {
    let mut ui = UiState::defaults(&pkg.manifest);
    if let Some((name, value)) = ui_value {
        ui.set(&pkg.manifest, name, Value::str(value))
            .unwrap_or_else(|e| panic!("{name}={value}: {e}"));
    }
    let b = Binding {
        scope,
        ui: &ui,
        mode,
        default: Some(DefaultSkin { skin: pkg, ui: &ui }),
    };
    let bound = pkg
        .bind_with_fallback(route, &b)
        .unwrap_or_else(|e| panic!("{route} {ui_value:?}: {e}"));
    bound.tree.validate().expect("a valid tree");
    assert!(
        bound.fallbacks.is_empty(),
        "{route} {ui_value:?}: {:?}",
        bound.fallbacks
    );
    bound.tree
}

/// No `null`, and nothing left of a line whose value is missing.
#[track_caller]
fn tidy(what: &str, words: &[String]) {
    for w in words {
        let t = w.trim();
        let dangling = t.starts_with('·')
            || t.starts_with("missing")
            || t.contains("· ·")
            // "<title> missing ·" leads into its link.
            || (t.ends_with('·') && !t.ends_with("missing ·"))
            || t == "Played"
            || t.ends_with("· Played")
            || ["checked", "Checked", "last played", "Last sync", "Last launched"]
                .iter()
                .any(|end| t.ends_with(end));
        assert!(!dangling && !t.contains("null"), "{what}: `{w}`");
    }
}

/// Every route, tab and view of every built-in skin, in every mode it lists, over
/// `scope`, each also inside the shell.
fn every_screen(scope: &FixtureScope) {
    for skin in gogo_skins::builtin() {
        let pkg = gogo_gui_testkit::built_in(*skin);
        for &mode in &pkg.manifest.modes {
            every_screen_of(&pkg, mode, scope);
        }
    }
}

fn every_screen_of(pkg: &SkinPackage, mode: Mode, scope: &FixtureScope) {
    for spec in ROUTES.iter().filter(|r| r.name != "shell") {
        let route = spec.name;
        let ids: &[Option<&str>] = match route {
            "game" => &[Some(GAME_ID)],
            "doctor" => &[None, Some(GAME_ID)],
            _ => &[None],
        };
        let views: Vec<Option<(&str, &str)>> = match route {
            "game" => TABS.iter().map(|t| Some(("tab", *t))).collect(),
            "library" => vec![Some(("view", "grid")), Some(("view", "list"))],
            _ => vec![None],
        };
        for id in ids {
            let scope = scope.clone().on(route, *id);
            for view in &views {
                let what = format!("{} {mode} {route} {id:?} {view:?}", pkg.manifest.name);
                tidy(&what, &words(&bind_in(pkg, mode, route, &scope, *view)));
                tidy(&what, &words(&bind_in(pkg, mode, "shell", &scope, *view)));
            }
        }
    }
}

/// The words of the shell with the about page in it, checked to be tidy.
#[track_caller]
fn shell(scope: &FixtureScope) -> Vec<String> {
    let scope = scope.clone().on("about", None);
    let w = words(&bind(&skin(), "shell", &scope, None));
    tidy("shell", &w);
    w
}

/// The words of one route over `scope`, checked to be tidy.
#[track_caller]
fn shown(route: &str, id: Option<&str>, scope: &FixtureScope, tab: &str) -> Vec<String> {
    let scope = scope.clone().on(route, id);
    let view = (route == "game").then_some(("tab", tab));
    let w = words(&bind(&skin(), route, &scope, view));
    tidy(route, &w);
    w
}

fn overview(scope: &FixtureScope) -> Vec<String> {
    shown("game", Some(GAME_ID), scope, "overview")
}

#[track_caller]
fn has(words: &[String], expected: &str) {
    assert!(
        words.iter().any(|w| w.contains(expected)),
        "no `{expected}` in {words:#?}"
    );
}

#[track_caller]
fn lacks(words: &[String], unexpected: &str) {
    assert!(
        !words.iter().any(|w| w.contains(unexpected)),
        "`{unexpected}` in {words:#?}"
    );
}

fn map(fields: &[(&str, Value)]) -> Value {
    Value::Map(
        fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

#[test]
fn every_screen_binds_with_nothing_to_show() {
    every_screen(&FixtureScope::emptied());
}

#[test]
fn every_screen_binds_with_every_optional_field_null() {
    every_screen(&FixtureScope::without_optionals());
}

#[test]
fn every_screen_binds_with_one_item_in_every_list() {
    every_screen(&FixtureScope::single_items());
}

#[test]
fn every_screen_binds_with_every_saves_and_galaxy_state() {
    for saves in [
        "in_sync",
        "to_pull",
        "to_push",
        "conflicts",
        "disabled",
        "no_remote_config",
        "unchecked",
    ] {
        for galaxy in ["signed_in", "signed_out", "not_installed"] {
            let mut scope = FixtureScope::new();
            for id in [GAME_ID, "9", "11", "12", "13"] {
                scope.set_in_call("game.saves", id, "state", Value::str(saves));
            }
            scope.set_in_call(
                "game.runner",
                GAME_ID,
                "galaxy",
                map(&[
                    ("setting", Value::str("default")),
                    ("state", Value::str(galaxy)),
                    ("on", Value::Bool(galaxy == "signed_in")),
                ]),
            );
            every_screen(&scope);
        }
    }
}

#[test]
fn a_game_that_is_not_set_up_has_no_cards_about_its_setup() {
    for lane in ["none", "installer", "depot"] {
        let mut scope = FixtureScope::new();
        scope.set_in_call("game", GAME_ID, "lane", Value::str(lane));
        every_screen(&scope);
        let w = overview(&scope);
        lacks(&w, "Runs with");
        lacks(&w, "Autosnapshot");
    }
    let w = overview(&FixtureScope::new());
    has(&w, "Runs with");
}

/// What one built-in skin draws on a tab of the game page.
fn game_tab(skin: &gogo_skins::BuiltinSkin, scope: &FixtureScope, tab: &str) -> Vec<String> {
    let pkg = gogo_gui_testkit::built_in(*skin);
    let scope = scope.clone().on("game", Some(GAME_ID));
    let mode = pkg.manifest.drawn_mode(None);
    words(&bind_in(&pkg, mode, "game", &scope, Some(("tab", tab))))
}

#[test]
fn every_skin_says_so_on_the_tabs_of_a_game_that_is_not_set_up() {
    let mut scope = FixtureScope::new();
    scope.set_in_call("game", GAME_ID, "lane", Value::str("none"));
    for skin in gogo_skins::builtin() {
        for tab in ["snapshots", "setup"] {
            let w = game_tab(skin, &scope, tab);
            has(&w, "Not set up on this machine.");
            lacks(&w, "Autosnapshot");
            lacks(&w, "Run doctor");
            lacks(
                &game_tab(skin, &FixtureScope::new(), tab),
                "Not set up on this machine.",
            );
        }
        lacks(&game_tab(skin, &scope, "overview"), "Runs with");
    }
}

#[test]
fn a_runner_with_nothing_to_say_has_no_card() {
    let mut scope = FixtureScope::new();
    scope.set_in_call("game.runner", GAME_ID, "renderer", Value::str(""));
    for skin in gogo_skins::builtin() {
        lacks(&game_tab(skin, &scope, "overview"), "Runs with");
        has(
            &game_tab(skin, &FixtureScope::new(), "overview"),
            "Runs with",
        );
    }
}

#[test]
fn a_doctor_that_never_ran_says_so() {
    let mut scope = FixtureScope::new();
    let zero = map(&[
        ("ok", Value::Num(0.0)),
        ("warn", Value::Num(0.0)),
        ("fail", Value::Num(0.0)),
    ]);
    scope.set_in_call("game.doctor", GAME_ID, "checked_at", Value::Null);
    scope.set_in_call("game.doctor", GAME_ID, "summary", zero);
    scope.set_in_call("game.doctor", GAME_ID, "checks", Value::List(Vec::new()));
    every_screen(&scope);
    for skin in gogo_skins::builtin() {
        let w = game_tab(skin, &scope, "setup");
        has(&w, "Doctor: not checked yet");
        assert!(!w.iter().any(|w| w.contains("0 warnings")), "{w:#?}");
        let ran = game_tab(skin, &FixtureScope::new(), "setup");
        lacks(&ran, "Doctor: not checked yet");
    }
}

#[test]
fn the_saves_tile_is_only_there_for_a_game_with_cloud_saves() {
    for state in ["disabled", "no_remote_config"] {
        let mut scope = FixtureScope::new();
        scope.set_in_call("game.saves", GAME_ID, "state", Value::str(state));
        lacks(&overview(&scope), "Saves");
    }
    // The tile counts the files that differ, and says when they were compared. A file
    // that is only noted (`record`, `forget`) differs in nothing.
    let file = |action: &str| {
        let fields = [("action", Value::str(action))];
        Value::Map(fields.map(|(k, v)| (k.to_owned(), v)).into())
    };
    for (actions, said) in [
        (&[][..], "checked 1 min ago"),
        (&["record", "forget"], "checked 1 min ago"),
        (&["upload", "record"], "1 file differs · checked 1 min ago"),
        (
            &["upload", "download"],
            "2 files differ · checked 1 min ago",
        ),
    ] {
        let mut scope = FixtureScope::new();
        let files = actions.iter().map(|a| file(a)).collect();
        scope.set_in_call("game.saves", GAME_ID, "files", Value::List(files));
        let w = overview(&scope);
        has(&w, "Saves in sync");
        assert!(w.iter().any(|w| w == said), "{actions:?}: {w:#?}");
    }
}

#[test]
fn saves_nobody_compared_are_not_checked_rather_than_in_trouble() {
    let mut scope = FixtureScope::new();
    scope.set_in_call("game.saves", GAME_ID, "state", Value::str("unchecked"));
    let w = overview(&scope);
    has(&w, "Saves not checked yet");
    lacks(&w, "Saves need attention");
    scope.set_in_call("game", GAME_ID, "lane", Value::str("none"));
    lacks(&overview(&scope), "Saves not checked yet");
}

#[test]
fn every_skin_says_saves_were_not_checked_and_offers_only_to_check() {
    let mut scope = FixtureScope::new();
    for id in [GAME_ID, "9", "11", "12", "13"] {
        scope.set_in_call("game.saves", id, "state", Value::str("unchecked"));
    }
    for skin in gogo_skins::builtin() {
        let pkg = gogo_gui_testkit::built_in(*skin);
        let route = scope.clone().on("saves", None);
        let mode = pkg.manifest.drawn_mode(None);
        let w = words(&bind_in(&pkg, mode, "saves", &route, None));
        let any = |start: &str| w.iter().any(|w| w.starts_with(start));
        assert!(
            any("Not checked yet") && any("Check now: saves of"),
            "{w:#?}"
        );
        // A backup reads the cloud itself: it needs no check first.
        assert!(any("Back up cloud saves of"), "{w:#?}");
        for start in [
            "Pull saves of",
            "Push saves of",
            "Sync saves of",
            "1 to upload",
        ] {
            assert!(!any(start), "{start}: {w:#?}");
        }
        for tab in ["overview", "saves"] {
            // Instrument and Slab set some words in capitals.
            let w: Vec<String> = game_tab(skin, &scope, tab)
                .iter()
                .map(|w| w.to_lowercase())
                .collect();
            assert!(
                w.iter().any(|w| w.contains("not checked yet")),
                "{tab}: {w:#?}"
            );
            assert!(!w.iter().any(|w| w.contains("attention")), "{tab}: {w:#?}");
        }
    }
}

#[test]
fn the_dlc_tile_follows_what_there_is_to_add() {
    let dlc = |installed: bool| {
        map(&[
            ("id", Value::str("2")),
            ("title", Value::str("Bonus Pack")),
            ("owned", Value::Bool(true)),
            ("installed", Value::Bool(installed)),
            ("download_size", Value::Num(1.0)),
            ("disk_size", Value::Num(1.0)),
            ("in_this_build", Value::Bool(true)),
        ])
    };
    let with = |items: Vec<Value>| {
        let mut scope = FixtureScope::new();
        scope.set_call("game.dlc", GAME_ID, Value::List(items));
        overview(&scope)
    };

    let none = with(Vec::new());
    lacks(&none, "DLC 0 of 0");
    lacks(&none, "missing");
    lacks(&none, "Add…");

    let all_installed = with(vec![dlc(true)]);
    has(&all_installed, "DLC 1 of 1");
    lacks(&all_installed, "missing");
    lacks(&all_installed, "Add…");

    let one_missing = with(vec![dlc(false)]);
    has(&one_missing, "DLC 0 of 1");
    has(&one_missing, "Bonus Pack missing ·");
    has(&one_missing, "Add…");
}

#[test]
fn a_warning_count_with_no_warning_listed_has_no_second_line() {
    let mut scope = FixtureScope::new();
    scope.set_in_call("game.doctor", GAME_ID, "checks", Value::List(Vec::new()));
    let w = overview(&scope);
    has(&w, "Doctor: 1 warning");
    lacks(&w, "No Vulkan device found");
    // Control: with the list present, the same tile shows the warning's message.
    has(&overview(&FixtureScope::new()), "No Vulkan device found");
}

#[test]
fn the_meta_line_has_only_the_parts_that_are_known() {
    for known in 0..32u8 {
        let is = |bit: u8| known & (1 << bit) != 0;
        let mut scope = FixtureScope::new();
        let mut parts = Vec::new();
        let mut set =
            |field: &str, there: bool, value: Value, missing: Value, part: &'static str| {
                if there {
                    parts.push(part);
                }
                scope.set_in_call("game", GAME_ID, field, if there { value } else { missing });
            };
        let day = 86_400.0;
        set(
            "genre",
            is(0),
            Value::str("Puzzle"),
            Value::str(""),
            "Puzzle",
        );
        set("year", is(1), Value::Num(2001.0), Value::Num(0.0), "2001");
        set(
            "playtime",
            is(2),
            Value::Num(7200.0),
            Value::Null,
            "Played 2 h",
        );
        set(
            "last_played",
            is(3),
            Value::Num(gogo_gui_testkit::NOW - 3.0 * day),
            Value::Null,
            "last played 3 days ago",
        );
        set(
            "size_on_disk",
            is(4),
            Value::Num(5e9),
            Value::Null,
            "5.0 GB",
        );
        let line = parts.join(" · ");
        let w = overview(&scope);
        if !line.is_empty() {
            assert!(w.contains(&line), "no `{line}` in {w:#?}");
            // Control for the absences below: these words do show when known.
            if is(2) {
                has(&w, "Played");
            }
            if is(3) {
                has(&w, "last played");
            }
        } else {
            lacks(&w, "Played");
            lacks(&w, "last played");
        }
    }
}

#[test]
fn a_game_the_doctor_list_lacks_is_still_shown() {
    let mut scope = FixtureScope::new();
    scope.set_var("doctor.all", Value::List(Vec::new()));
    let w = shown("doctor", Some(GAME_ID), &scope, "");
    has(&w, "This game");
    has(&w, "Nothing to check yet.");
}

#[test]
fn the_shell_names_a_job_that_has_no_game_by_its_kind() {
    use gogo_skin::expr::Scope;
    let mut scope = FixtureScope::new();
    let Some(Value::Map(summary)) = scope.var("queue.summary") else {
        panic!("no queue summary")
    };
    let Some(Value::Map(mut job)) = summary.get("current").cloned() else {
        panic!("no current job")
    };
    for field in ["game", "total", "eta", "fraction"] {
        job.insert(field.to_owned(), Value::Null);
    }
    job.insert("kind".to_owned(), Value::str("runtime_install"));
    scope.set_field("queue.summary", "current", Value::Map(job));
    let w = shell(&scope);
    has(&w, "Runtime install");
    lacks(&w, "min left");
    lacks(&w, "%");
}

#[test]
fn a_signed_in_account_with_no_name_has_no_empty_line() {
    let mut scope = FixtureScope::new();
    scope.set_field("account", "username", Value::Null);
    let sign_in = shown("sign-in", None, &scope, "");
    assert!(!sign_in.iter().any(String::is_empty), "{sign_in:#?}");
    has(&shell(&scope), "Signed in");
}

/// The words of a contract identifier, as the contract spells them.
const IDENTIFIERS: [&str; 26] = [
    "download",
    "update",
    "setup",
    "dlc_add",
    "dlc_remove",
    "saves",
    "runtime_install",
    "move",
    "rollback",
    "verify",
    "snapshot",
    "remove",
    "queued",
    "running",
    "paused",
    "failed",
    "cancelled",
    "ok",
    "warn",
    "fail",
    "installer",
    "patch",
    "lang_pack",
    "asks_first",
    "pending",
    "now",
];

#[track_caller]
fn no_identifiers(what: &str, w: &[String]) {
    // Only words that are nothing but lowercase letters and underscores: a file name or a
    // variable such as `DXVK_HUD` is shown as it is.
    let spelled =
        |p: &str| p.contains('_') && p.chars().all(|c| c.is_ascii_lowercase() || c == '_');
    for word in w {
        assert!(
            !IDENTIFIERS.contains(&word.as_str()) && !word.split(' ').any(spelled),
            "{what}: raw `{word}` in {w:#?}"
        );
    }
}

#[test]
fn no_skin_shows_a_contract_identifier_where_there_are_words_for_it() {
    let scope = FixtureScope::new();
    for skin in gogo_skins::builtin() {
        let pkg = gogo_gui_testkit::built_in(*skin);
        let mode = pkg.manifest.drawn_mode(None);
        for route in ["queue", "doctor", "saves", "updates", "runtimes"] {
            let on = scope.clone().on(route, None);
            no_identifiers(route, &words(&bind_in(&pkg, mode, route, &on, None)));
        }
        for tab in ["overview", "saves", "snapshots", "setup", "files"] {
            no_identifiers(tab, &game_tab(skin, &scope, tab));
        }
    }
}

#[test]
fn every_skin_says_not_checked_for_an_update_nobody_checked() {
    let mut scope = FixtureScope::new().on("updates", None);
    let Some(Value::List(rows)) = scope.var("updates").cloned() else {
        panic!("the fixture has updates");
    };
    let unchecked = rows.into_iter().map(|row| {
        let Value::Map(mut m) = row else { panic!() };
        m.insert("state".to_owned(), Value::str("not_checked"));
        m.insert("to".to_owned(), Value::str(""));
        Value::Map(m)
    });
    scope.set_var("updates", Value::List(unchecked.collect()));
    for skin in gogo_skins::builtin() {
        let pkg = gogo_gui_testkit::built_in(*skin);
        let mode = pkg.manifest.drawn_mode(None);
        let w = words(&bind_in(&pkg, mode, "updates", &scope, None));
        has(&w, "not checked");
    }
}
