//! Every built-in skin offers what the Default skin offers: on the same fictional data,
//! each route can invoke every action Default's can, with the same arguments, whatever it
//! looks like.

use std::collections::BTreeSet;

use gogo_contract::routes::ROUTES;
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::expr::Scope as _;
use gogo_skin::{ArgValue, Binding, DefaultSkin, Mode, SkinPackage, UiState, Value};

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
/// and why.
const LEFT_OUT: &[(&str, &str, &str, &str)] = &[
    (
        "instrument",
        "updates",
        "nav.go route=Str(\"game\") params=Str(\"1\")",
        "the row's \"All builds\" key goes to the game; only default's row, which has no such key, links its title",
    ),
    (
        "slab",
        "updates",
        "nav.go route=Str(\"game\") params=Str(\"1\")",
        "the row's \"All builds\" key goes to the game; only default's row, which has no such key, links its title",
    ),
];

/// Every job in `state`, a verify that found damage, so the buttons that hang on a job's
/// state are drawn.
fn jobs(state: &str) -> FixtureScope {
    let mut scope = FixtureScope::new();
    let Some(Value::List(mut jobs)) = scope.var("queue").cloned() else {
        panic!("the fixture has a queue");
    };
    for job in &mut jobs {
        let Value::Map(job) = job else {
            panic!("a job is a record");
        };
        job.insert("state".to_owned(), Value::str(state));
        job.insert("kind".to_owned(), Value::str("verify"));
        job.insert("stoppable".to_owned(), Value::Bool(true));
        let error = [
            ("class", "CORRUPT"),
            ("title", "Damaged"),
            ("message", "A file differs"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), Value::str(v)))
        .chain([("hint".to_owned(), Value::str(""))])
        .collect();
        job.insert("error".to_owned(), Value::Map(error));
    }
    scope.set_var("queue", Value::List(jobs));
    scope
}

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
    for state in ["queued", "running", "paused", "failed", "done", "cancelled"] {
        scopes.push((format!("jobs {state}"), jobs(state)));
    }
    let mut signed_out = FixtureScope::new();
    signed_out.set_field("account", "signed_in", Value::Bool(false));
    scopes.push(("signed out".to_owned(), signed_out));
    let mut not_installed = FixtureScope::new();
    not_installed.set_in_call("game", GAME_ID, "status", Value::str("not_installed"));
    scopes.push(("not installed".to_owned(), not_installed));
    for (state, abandonable) in [("add_stopped", true), ("remove_stopped", false)] {
        let mut scope = FixtureScope::new();
        scope.set_in_call("game", GAME_ID, "dlc_state", Value::str(state));
        scope.set_in_call("game", GAME_ID, "dlc_abandonable", Value::Bool(abandonable));
        scopes.push((format!("dlc {state}"), scope));
    }
    let mut mac = FixtureScope::new();
    mac.set_field("app", "os", Value::str("mac"));
    scopes.push(("mac".to_owned(), mac));
    scopes
}

/// The actions `route` of the skin can invoke, over all its views, tabs and ids.
fn calls(
    (pkg, mode): (&SkinPackage, Mode),
    route: &str,
    over: &str,
    scope: &FixtureScope,
) -> BTreeSet<String> {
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
                mode,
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
    // Loaded once: parsing a skin is most of what a bind costs here.
    let default = built_in(gogo_skins::default());
    let others: Vec<SkinPackage> = gogo_skins::builtin()
        .iter()
        .filter(|s| s.name != "default")
        .map(|s| built_in(*s))
        .collect();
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
                let drawn = default.manifest.drawn_mode(None);
                let expected = calls((&default, drawn), route, over, &scope);
                for pkg in &others {
                    let name = pkg.manifest.name.as_str();
                    let offered = pkg.manifest.modes.iter().flat_map(|&mode| {
                        let here = calls((pkg, mode), route, over, &scope);
                        // What one mode alone leaves out is missing too.
                        expected.difference(&here).cloned().collect::<Vec<_>>()
                    });
                    for call in offered {
                        let left_out = LEFT_OUT.iter().any(|(s, r, start, _)| {
                            *s == name && *r == over && call.starts_with(start)
                        });
                        if !left_out {
                            missing
                                .insert(format!("{name}: {route} over {over} ({state}): {call}"));
                        }
                    }
                }
            }
        }
    }
    assert!(missing.is_empty(), "not offered:\n{missing:#?}");
}

/// What the DLC tab and the overview offer in `scope`: each DLC call, in every skin.
#[track_caller]
fn dlc_calls_are(scope: &FixtureScope, expected: &[&str]) {
    for listed in gogo_skins::builtin() {
        let pkg = built_in(*listed);
        let mode = pkg.manifest.drawn_mode(None);
        let found: Vec<String> = calls((&pkg, mode), "game", "game", scope)
            .into_iter()
            .filter(|c| c.starts_with("dlc."))
            // The id of the game is every call's first argument.
            .map(|c| {
                let mut words = c.split(' ');
                let name = words.next().unwrap_or_default();
                let rest: Vec<&str> = words.filter(|w| !w.starts_with("id=")).collect();
                format!("{name} {}", rest.join(" ")).trim_end().to_owned()
            })
            .collect();
        assert_eq!(found, expected, "{}", listed.name);
    }
}

#[test]
fn the_dlc_controls_follow_what_the_game_can_take() {
    let game = |field: &str, value: Value| {
        let mut scope = FixtureScope::new();
        scope.set_in_call("game", GAME_ID, field, value);
        scope
    };
    // One DLC installed, one to add, which the overview offers as `all` too.
    dlc_calls_are(
        &FixtureScope::new(),
        &[
            r#"dlc.add dlc=Str("3")"#,
            r#"dlc.add dlc=Str("all")"#,
            r#"dlc.remove dlc=Str("2")"#,
        ],
    );
    // A stopped change is finished first.
    let stopped = game("dlc_state", Value::str("remove_stopped"));
    dlc_calls_are(&stopped, &["dlc.finish"]);
    let mut abandonable = game("dlc_state", Value::str("add_stopped"));
    abandonable.set_in_call("game", GAME_ID, "dlc_abandonable", Value::Bool(true));
    dlc_calls_are(&abandonable, &["dlc.abandon", "dlc.finish"]);
    // Nothing off Linux, or for a game that isn't set up.
    dlc_calls_are(&game("lane", Value::str("depot")), &[]);
    let mut mac = FixtureScope::new();
    mac.set_field("app", "os", Value::str("mac"));
    dlc_calls_are(&mac, &[]);
}

#[test]
fn the_account_row_opens_the_menu_when_signed_in() {
    let mut signed_out = FixtureScope::new();
    signed_out.set_field("account", "signed_in", Value::Bool(false));
    for listed in gogo_skins::builtin() {
        let pkg = built_in(*listed);
        let mode = pkg.manifest.drawn_mode(None);
        for (scope, offered) in [(&FixtureScope::new(), true), (&signed_out, false)] {
            let found = calls((&pkg, mode), "shell", "library", scope);
            let menu = found.iter().any(|c| c.trim_end() == "account.menu");
            assert_eq!(menu, offered, "{}", listed.name);
        }
    }
}
