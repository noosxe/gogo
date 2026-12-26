//! What the built-in skins offer for a game built as a Mac app (issue #797): nothing the
//! app refuses there, whatever the sources say about the game, and what it runs with as
//! text.

mod common;

use std::collections::BTreeSet;

use common::{TABS, has_text, page_in};
use gogo_gui_testkit::{FixtureScope, GAME_ID, scenes};
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::{Kind, Role};
use gogo_ui_layout::Viewport;

/// What these pages may not offer for a Mac game, by the start of the action's name.
const REFUSED: &[&str] = &[
    "env.",
    "exe.",
    "game.build",
    "game.setup",
    "game.update",
    "runner.",
    "saves.",
    "snapshot.",
];

/// The fixture on a Mac, its games built as Mac apps and every source filled.
fn mac(route: &str, id: Option<&str>) -> FixtureScope {
    let mut scope = FixtureScope::new().on(route, id);
    scope.set_field("app", "os", Value::str("mac"));
    built_as_apps(&mut scope);
    scope
}

fn built_as_apps(scope: &mut FixtureScope) {
    scope.set_in_call("game", GAME_ID, "lane", Value::str("mac_app"));
    scope.edit_var("apps", |apps| {
        let Value::List(apps) = apps else {
            panic!("no apps")
        };
        for app in apps {
            let Value::Map(app) = app else {
                panic!("an app is a record")
            };
            app.insert("entry_kind".to_owned(), Value::str("app_bundle"));
        }
    });
}

fn offered(b: &Bound) -> BTreeSet<&'static str> {
    b.actions.iter().map(|(_, call)| call.spec.name).collect()
}

/// The texts of the page, in lower case: a skin may capitalise.
fn texts(b: &Bound) -> impl Iterator<Item = String> + '_ {
    b.tree.iter().filter_map(|id| match &b.tree.get(id)?.kind {
        Kind::Text { text, .. } => Some(text.to_lowercase()),
        _ => None,
    })
}

/// Every page that shows a game, as (what it is, the page).
fn pages(
    skin: gogo_skins::BuiltinSkin,
    change: &dyn Fn(&mut FixtureScope),
) -> Vec<(String, Bound)> {
    let at = |route, id, ui: &[(&str, &str)]| {
        let mut scope = mac(route, id);
        change(&mut scope);
        page_in(skin, Mode::Light, &scope, ui)
    };
    let mut pages: Vec<_> = TABS
        .iter()
        .map(|tab| {
            let page = at("game", Some(GAME_ID), &[("tab", tab)]);
            (format!("{} {tab}", skin.name), page)
        })
        .collect();
    for (route, id) in [("saves", None), ("doctor", Some(GAME_ID)), ("apps", None)] {
        pages.push((format!("{} {route}", skin.name), at(route, id, &[])));
    }
    pages
}

#[test]
fn a_mac_game_offers_nothing_the_app_refuses() {
    for skin in gogo_skins::builtin() {
        for saves in ["unchecked", "conflicts"] {
            for os in ["mac", "linux"] {
                let pages = pages(*skin, &|scope| {
                    scope.set_field("app", "os", Value::str(os));
                    scope.set_in_call("game.saves", GAME_ID, "state", Value::str(saves));
                    scope.set_in_call("game.saves", GAME_ID, "cloud_writes", Value::Bool(true));
                });
                for (what, page) in pages {
                    let bad: Vec<_> = offered(&page)
                        .into_iter()
                        .filter(|name| REFUSED.iter().any(|r| name.starts_with(r)))
                        .collect();
                    assert!(bad.is_empty(), "{what}, {os}, saves {saves}: {bad:?}");
                    assert!(page.reveals.is_empty(), "{what}, {os}: a Reveal");
                }
            }
        }
    }
}

/// The same pages of a Linux build do offer them, so the check above sees them.
#[test]
fn a_linux_build_still_offers_them() {
    for skin in gogo_skins::builtin() {
        let mut seen = BTreeSet::new();
        let mut reveals = 0;
        let routes = [("saves", None), ("doctor", Some(GAME_ID)), ("apps", None)];
        let tabs = TABS.iter().map(|t| ("game", Some(GAME_ID), Some(*t)));
        for (route, id, tab) in routes.map(|(r, id)| (r, id, None)).into_iter().chain(tabs) {
            let ui: Vec<_> = tab.map(|t| ("tab", t)).into_iter().collect();
            let scope = FixtureScope::new().on(route, id);
            let page = page_in(*skin, Mode::Light, &scope, &ui);
            seen.extend(offered(&page).into_iter().map(|name| (route, name)));
            reveals += page.reveals.len();
        }
        for want in [
            ("game", "env.edit"),
            ("game", "exe.run"),
            ("game", "game.setup"),
            ("game", "game.update"),
            ("game", "runner.set_renderer"),
            ("game", "saves.check"),
            ("game", "snapshot.create"),
            ("game", "snapshot.set_auto"),
            ("doctor", "game.setup"),
            ("apps", "game.setup"),
            ("saves", "saves.check"),
            ("saves", "saves.pull"),
            ("saves", "saves.backup"),
        ] {
            assert!(seen.contains(&want), "{}: {want:?}", skin.name);
        }
        assert!(reveals > 0, "{}", skin.name);
    }
}

/// `game.runner` as the app reads it for a Mac game: only the current renderer and
/// runtime, and everything that is Linux's at rest.
fn runs(scope: &mut FixtureScope) {
    let map = |fields: &[(&str, Value)]| {
        let fields = fields.iter().map(|(k, v)| ((*k).to_owned(), v.clone()));
        Value::Map(fields.collect())
    };
    let (text, one) = (Value::str, |w: &str| Value::List(vec![Value::str(w)]));
    let (off, none) = (Value::Bool(false), Value::List(Vec::new()));
    let display = [
        ("mode", text("x11")),
        ("hdr", off.clone()),
        ("monitor", Value::Null),
    ];
    let galaxy = [
        ("setting", text("default")),
        ("state", text("not_installed")),
        ("on", off),
    ];
    let runner = map(&[
        ("platform", text("mac")),
        ("renderer", text("dxmt")),
        ("renderer_options", one("dxmt")),
        (
            "runtime",
            map(&[("id", text("winecx")), ("version", text("24.0.7_7"))]),
        ),
        ("runtime_options", one("winecx")),
        ("display", map(&display)),
        ("galaxy", map(&galaxy)),
        ("wrapper", none),
        ("args", one("-windowed")),
    ]);
    scope.edit_call("game.runner", GAME_ID, |value| *value = runner);
}

/// With the real data of a Mac game nothing hidden comes back.
#[test]
fn what_a_mac_game_runs_with_brings_no_control_back() {
    for skin in gogo_skins::builtin() {
        let mut shown = 0;
        for (what, page) in pages(*skin, &runs) {
            let bad: Vec<_> = offered(&page)
                .into_iter()
                .filter(|name| REFUSED.iter().any(|r| name.starts_with(r)))
                .collect();
            assert!(bad.is_empty(), "{what}: {bad:?}");
            assert!(page.reveals.is_empty(), "{what}: a Reveal");
            if has_text(&page, "Runs with") {
                shown += 1;
                for text in ["dxmt", "winecx 24.0.7_7", "-windowed"] {
                    assert!(has_text(&page, text), "{what}: {text}");
                }
                for text in ["Display mode", "Galaxy (Comet)", "Wrapper…", "Arguments…"] {
                    assert!(!has_text(&page, text), "{what}: {text}");
                }
            }
        }
        assert!(shown > 0, "{}", skin.name);
    }
}

#[test]
fn what_a_mac_game_runs_with_is_text() {
    let words = |w: &[&str]| Value::List(w.iter().map(|w| Value::str(*w)).collect());
    for skin in gogo_skins::builtin() {
        let page = |renderer: &str, args: Value| {
            let mut scope = mac("game", Some(GAME_ID));
            scope.edit_call("game.runner", GAME_ID, |runner| {
                let Value::Map(runner) = runner else {
                    panic!("no runner")
                };
                runner.insert("renderer".to_owned(), Value::str(renderer));
                runner.insert("args".to_owned(), args);
            });
            page_in(*skin, Mode::Light, &scope, &[("tab", "overview")])
        };
        let b = page("made-up-renderer", words(&["-windowed", "-nologo"]));
        for text in ["Runs with", "made-up-renderer", "-windowed", "-nologo"] {
            assert!(has_text(&b, text), "{}: {text}", skin.name);
        }
        for text in ["Display mode", "Galaxy (Comet)", "Autosnapshot"] {
            assert!(!has_text(&b, text), "{}: {text}", skin.name);
        }
        assert!(!has_text(&b, "None"), "{}", skin.name);
        assert!(has_text(&page("dxmt", words(&[])), "None"), "{}", skin.name);
        // Nothing is known of it yet: no card.
        assert!(
            !has_text(&page("", words(&[])), "Runs with"),
            "{}",
            skin.name
        );
    }
}

/// What stands in the place of what is hidden, and only there.
#[test]
fn a_mac_game_says_what_is_not_available_and_a_linux_build_does_not() {
    const SNAPSHOTS: &str = "Snapshots aren't available for Mac games yet.";
    const SAVES: &str = "Cloud saves aren't available for Mac games yet.";
    const PULL: &str = "Pull downloads your saves from GOG.";
    let small = Viewport::new(640.0, 400.0);
    for skin in gogo_skins::builtin() {
        for is_mac in [true, false] {
            let what = format!("{} mac: {is_mac}", skin.name);
            let page = |route: &str, tab: &str, change: &dyn Fn(&mut FixtureScope)| {
                let id = (route == "game").then_some(GAME_ID);
                let mut scope = FixtureScope::new().on(route, id);
                if is_mac {
                    scope = mac(route, id);
                }
                change(&mut scope);
                page_in(*skin, Mode::Light, &scope, &[("tab", tab)])
            };
            let writes = |scope: &mut FixtureScope| {
                for id in [GAME_ID, "9", "11", "12", "13"] {
                    scope.set_in_call("game.saves", id, "cloud_writes", Value::Bool(true));
                }
            };

            let b = page("game", "snapshots", &|_| {});
            assert_eq!(has_text(&b, SNAPSHOTS), is_mac, "{what}");
            let b = page("saves", "overview", &writes);
            assert_eq!(has_text(&b, SAVES), is_mac, "{what}");
            assert_eq!(has_text(&b, PULL), !is_mac, "{what}");
            // Its games are listed all the same.
            assert!(has_text(&b, "Example Quest"), "{what}");
            let b = page("saves", "overview", &|scope| {
                scope.set_var("apps", Value::List(Vec::new()));
            });
            assert_eq!(has_text(&b, SAVES), is_mac, "{what}, none installed");
            assert_eq!(has_text(&b, PULL), !is_mac, "{what}, none installed");

            // The status takes the place of the Update button.
            let newer = |scope: &mut FixtureScope| {
                scope.set_in_call("game", GAME_ID, "status", Value::str("update_available"));
            };
            let b = page("game", "overview", &newer);
            assert_eq!(has_text(&b, "Update available"), is_mac, "{what}");

            let card = texts(&b).any(|t| t.starts_with("snapshots · "));
            assert_eq!(card, !is_mac, "{what}: the card");

            // The count beside the cover, and in the line a small window has instead.
            let counts = |b: &Bound| {
                texts(b)
                    .filter(|t| t == "snapshots" || t.contains("snapshots: "))
                    .count()
            };
            let wide = counts(&page("game", "builds", &|_| {}));
            let line = counts(&page("game", "builds", &|scope| scope.set_area(small)));
            // The tab has the word too.
            let beside = usize::from(!is_mac && skin.name != "default");
            assert_eq!((wide, line), (1 + beside, 1 + beside), "{what}");
        }
    }
}

/// The setup tab is named for the system the app runs on; its section stays `setup`.
#[test]
fn the_setup_tab_says_linux_on_linux_only() {
    let big = scenes::big_screen((1280.0, 800.0), 1.75);
    for skin in gogo_skins::builtin() {
        for area in [Viewport::new(1280.0, 800.0), big] {
            for (mut scope, want) in [
                (FixtureScope::new().on("game", Some(GAME_ID)), "Linux setup"),
                (mac("game", Some(GAME_ID)), "Setup"),
            ] {
                scope.set_area(area);
                scope.set_field("app", "big_screen", Value::Bool(area == big));
                let b = page_in(*skin, Mode::Light, &scope, &[("tab", "setup")]);
                let tabs = b.tree.iter().filter_map(|id| b.tree.get(id));
                let tabs: Vec<_> = tabs.filter(|n| n.a11y.role == Role::Tab).collect();
                let names: Vec<_> = tabs.iter().filter_map(|n| n.a11y.name.as_deref()).collect();
                let all = [
                    "Overview",
                    "Builds",
                    "DLC",
                    "Cloud saves",
                    "Snapshots",
                    want,
                    "Files",
                ];
                assert_eq!(names, all, "{}", skin.name);
                assert_eq!(tabs[5].a11y.selected, Some(true), "{}: {want}", skin.name);
                let drawn = texts(&b).any(|t| t == want.to_lowercase());
                assert!(drawn, "{}: {want}", skin.name);
                assert_eq!(texts(&b).any(|t| t == "linux setup"), want == "Linux setup");
            }
        }
    }
}

/// `game.env` as the app reads it for a Mac game is only there to read, and with no rows
/// the table doesn't say that the game has none: its launcher always sets some.
#[test]
fn a_mac_games_variables_have_no_control() {
    let row = |name: &str, value: Value, source: &str, beats: &[&str], stray| {
        let fields = [
            ("name", Value::str(name)),
            ("value", value),
            ("source", Value::str(source)),
            (
                "beats",
                Value::List(beats.iter().map(|b| Value::str(*b)).collect()),
            ),
            ("locked", Value::Bool(true)),
            ("own", Value::Bool(false)),
            ("stray", Value::Bool(stray)),
            ("stored", Value::str("")),
        ];
        Value::Map(fields.map(|(k, v)| (k.to_owned(), v)).into())
    };
    let rows = Value::List(vec![
        row("MY_TOKEN", Value::Masked, "compat", &[], false),
        row(
            "WINEPREFIX",
            Value::str("~/p"),
            "override",
            &["launcher"],
            false,
        ),
        row("my\\u{2e}name", Value::str("1"), "launcher", &[], true),
    ]);
    for skin in gogo_skins::builtin() {
        for (rows, wants) in [
            (rows.clone(), &["MY_TOKEN", "WINEPREFIX", "~/p"][..]),
            (Value::List(Vec::new()), &["Nothing to show"]),
        ] {
            let mut shown = 0;
            for (what, page) in pages(*skin, &|scope| {
                scope.set_call("game.env", GAME_ID, rows.clone());
            }) {
                let mut offered = offered(&page).into_iter();
                assert!(offered.all(|name| !name.starts_with("env.")), "{what}");
                assert!(page.reveals.is_empty(), "{what}: a Reveal");
                assert!(!has_text(&page, "No variables set"), "{what}");
                shown += usize::from(wants.iter().all(|text| has_text(&page, text)));
            }
            assert!(shown > 0, "{}: {wants:?}", skin.name);
        }
    }
}
