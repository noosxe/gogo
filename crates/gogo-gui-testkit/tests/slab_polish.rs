//! The Slab skin's colours and states as drawn (issue #897): the colour of "do this" is not
//! the colour of "is fine", a warning keeps its yellow in dark mode, a switch says whether
//! it is on, and the Files tab's download is the main key only while something is left.

use gogo_gui_testkit::scenes::settled_page;
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::expr::Scope as _;
use gogo_skin::{Binding, Mode, SkinPackage, TokenValue, UiState, Value};
use gogo_ui_ir::{Color, Fill, Kind, Role, Tree};
use gogo_ui_layout::Viewport;

fn slab() -> SkinPackage {
    built_in(gogo_skins::SLAB)
}

fn token(pkg: &SkinPackage, mode: Mode, name: &str) -> Color {
    match pkg.tokens[&mode].get(name).map(|t| &t.value) {
        Some(TokenValue::Colour(c)) => Color([c.r, c.g, c.b, c.a]),
        other => panic!("{name} is {other:?}"),
    }
}

fn contrast(a: Color, b: Color) -> f64 {
    let luminance = |c: Color| {
        let channel = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.0[0]) + 0.7152 * channel(c.0[1]) + 0.0722 * channel(c.0[2])
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn page(mode: Mode, route: &str, tab: Option<&str>, scope: &FixtureScope) -> Tree {
    let pkg = slab();
    let mut ui = UiState::defaults(&pkg.manifest);
    if let Some(tab) = tab {
        ui.set(&pkg.manifest, "tab", Value::str(tab))
            .unwrap_or_else(|e| panic!("{e:?}"));
    }
    let binding = Binding {
        scope,
        ui: &ui,
        mode,
        default: None,
    };
    pkg.bind(route, &binding)
        .unwrap_or_else(|e| panic!("{route}: {e:?}"))
        .tree
}

/// The route inside the shell, with its lists realised.
fn settled(mode: Mode, route: &str) -> Tree {
    settled_page(
        gogo_skins::SLAB,
        mode,
        &on(route),
        Viewport::new(1280.0, 800.0),
    )
    .unwrap_or_else(|e| panic!("{e}"))
    .tree
}

fn on(route: &str) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    scope
}

/// The colour text `matches` is drawn in, and the nearest solid fill behind it. The first
/// such text; one that is not there stops the test, so a rename cannot make it vacuous.
fn drawn(tree: &Tree, matches: impl Fn(&str) -> bool) -> (Color, Color) {
    let id = tree
        .iter()
        .find(|&id| {
            matches!(tree.get(id).map(|n| &n.kind), Some(Kind::Text { text, .. }) if matches(text))
        })
        .expect("the text is on the page");
    let Some(Kind::Text { style, .. }) = tree.get(id).map(|n| &n.kind) else {
        unreachable!()
    };
    let ground = std::iter::successors(tree.parent(id), |&i| tree.parent(i))
        .find_map(|i| match tree.get(i)?.paint.fill {
            Some(Fill::Solid(c)) if c.0[3] == 255 => Some(c),
            _ => None,
        })
        .expect("something is behind the text");
    (style.color, ground)
}

#[test]
fn a_done_state_is_not_the_colour_of_the_main_key() {
    let pkg = slab();
    for mode in [Mode::Light, Mode::Dark] {
        let tree = settled(mode, "library");
        let (ready, chip) = drawn(&tree, |t| t.eq_ignore_ascii_case("Ready"));
        let (play, key) = drawn(&tree, |t| t.eq_ignore_ascii_case("Play"));
        assert_ne!(chip, key, "{mode:?}: Ready and Play on one ground");
        assert_eq!(chip, token(&pkg, mode, "ok-fill"), "{mode:?}");
        assert_eq!(key, token(&pkg, mode, "lime"), "{mode:?}");
        assert!(contrast(ready, chip) >= 4.5, "{mode:?}: Ready");
        assert!(contrast(play, key) >= 4.5, "{mode:?}: Play");
    }
}

#[test]
fn a_warning_block_keeps_its_yellow_and_dark_text_in_both_modes() {
    let pkg = slab();
    for mode in [Mode::Light, Mode::Dark] {
        let yellow = token(&pkg, mode, "yellow-block");
        // The warning keeps its identity: the same yellow as the chips, in dark too.
        assert_eq!(yellow, token(&pkg, mode, "yellow"), "{mode:?}");
        let tree = settled(mode, "library");
        let (text, ground) = drawn(&tree, |t| t.eq_ignore_ascii_case("updates waiting"));
        assert_eq!(ground, yellow, "{mode:?}: the card");
        assert!(contrast(text, ground) >= 4.5, "{mode:?}: the card");
        let tree = settled(mode, "game");
        let (text, ground) = drawn(&tree, |t| {
            t.to_ascii_lowercase().starts_with("update ")
                && t.to_ascii_lowercase().ends_with("is available")
        });
        assert_eq!(ground, yellow, "{mode:?}: the banner");
        assert!(contrast(text, ground) >= 4.5, "{mode:?}: the banner");
        // The doctor's warning card on the Overview tab (the fixture's game has one warning).
        let tree = page(mode, "game", Some("overview"), &on("game"));
        let (text, ground) = drawn(&tree, |t| {
            t.to_ascii_lowercase().starts_with("doctor: 1 warning")
        });
        assert_eq!(ground, yellow, "{mode:?}: the doctor card");
        assert!(contrast(text, ground) >= 4.5, "{mode:?}: the doctor card");
    }
}

/// The settings with `gui.big_screen` switched on, so one switch is on and one off.
fn one_switch_on() -> FixtureScope {
    let mut scope = on("settings");
    let Some(Value::List(all)) = scope.var("settings").cloned() else {
        panic!("no settings")
    };
    let all = all
        .iter()
        .map(|s| match s {
            Value::Map(m) if m.get("key") == Some(&Value::str("gui.big_screen")) => {
                let mut m = m.clone();
                m.insert("value".to_owned(), Value::Bool(true));
                Value::Map(m)
            }
            other => other.clone(),
        })
        .collect();
    scope.set_var("settings", Value::List(all));
    scope
}

/// The word `On` or `Off` beside each switch, and the switch's own fill.
#[test]
fn a_switch_says_on_or_off_beside_it() {
    for mode in [Mode::Light, Mode::Dark] {
        let tree = page(mode, "settings", None, &one_switch_on());
        let switches: Vec<_> = tree
            .iter()
            .filter(|&id| tree.get(id).is_some_and(|n| n.a11y.role == Role::Switch))
            .collect();
        // The two of Appearance and comfort, and the app's reporting switch.
        assert_eq!(switches.len(), 3, "{mode:?}: the three switches");
        let mut seen = Vec::new();
        for id in switches {
            let node = tree.get(id).expect("a switch");
            let checked = node.a11y.checked.expect("a state");
            // Beside it, or in it: the app's switch is the whole line, its word too.
            let word = tree
                .children(tree.parent(id).expect("a field"))
                .iter()
                .chain(tree.children(id))
                .find_map(|&kid| match &tree.get(kid)?.kind {
                    Kind::Text { text, .. }
                        if text.eq_ignore_ascii_case("on") || text.eq_ignore_ascii_case("off") =>
                    {
                        Some(text.to_ascii_lowercase())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{mode:?}: no word"));
            assert_eq!(word, if checked { "on" } else { "off" }, "{mode:?}");
            seen.push((checked, word, node.paint.fill.clone()));
        }
        // One of each, so both words are checked, and an on switch is not drawn as an off one.
        assert!(
            seen.iter().any(|s| s.0) && seen.iter().any(|s| !s.0),
            "{mode:?}"
        );
        let on_fill = &seen.iter().find(|s| s.0).expect("an on switch").2;
        let off_fill = &seen.iter().find(|s| !s.0).expect("an off switch").2;
        assert_ne!(on_fill, off_fill, "{mode:?}: on and off look the same");
    }
}

/// The fill behind the one "Download" key of the Files tab, when its files are as given.
fn download_ground(downloaded: bool) -> Color {
    let mut scope = on("game");
    let files = match scope.call("game.files", &[&Value::str(GAME_ID)]) {
        Some(Ok(Value::List(l))) => l,
        other => panic!("game.files is {other:?}"),
    };
    // An empty list means nothing to do, so the key would be plain: not a test of the rule.
    assert!(!files.is_empty(), "no files to set");
    let files = files
        .iter()
        .map(|f| {
            let Value::Map(m) = f else { panic!("a record") };
            let mut m = m.clone();
            m.insert("downloaded".to_owned(), Value::Bool(downloaded));
            Value::Map(m)
        })
        .collect();
    scope.set_call("game.files", GAME_ID, Value::List(files));
    let tree = page(Mode::Light, "game", Some("files"), &scope);
    let keys: Vec<_> = tree
        .iter()
        .filter(|&id| {
            matches!(tree.get(id).map(|n| &n.kind), Some(Kind::Text { text, .. }) if text.eq_ignore_ascii_case("Download"))
        })
        .collect();
    assert_eq!(keys.len(), 1, "one Download key, not both");
    drawn(&tree, |t| t.eq_ignore_ascii_case("Download")).1
}

#[test]
fn the_files_download_is_the_main_key_only_while_something_is_left() {
    let pkg = slab();
    let lime = token(&pkg, Mode::Light, "lime");
    let todo = download_ground(false);
    let done = download_ground(true);
    assert_eq!(todo, lime, "something to download");
    assert_ne!(done, lime, "everything downloaded");
}
