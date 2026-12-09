//! The Default skin's colours as drawn, dark and light (issue #895): each status and job
//! state in its tone, and legible on what is behind it.

use std::collections::BTreeMap;

use gogo_contract::types::Status;
use gogo_gui_testkit::scenes::settle;
use gogo_gui_testkit::{FixtureScope, built_in};
use gogo_skin::expr::Scope as _;
use gogo_skin::{Binding, Mode, SkinPackage, TokenValue, UiState, Value};
use gogo_ui_ir::{Color, Fill, Kind, Node, Shape, Tree};
use gogo_ui_layout::Viewport;

fn default_skin() -> SkinPackage {
    built_in(gogo_skins::named("default").expect("the Default skin"))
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

fn page(pkg: &SkinPackage, mode: Mode, route: &str, scope: &FixtureScope) -> Tree {
    let ui = UiState::defaults(&pkg.manifest);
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

fn nodes(tree: &Tree) -> impl Iterator<Item = &Node> {
    tree.iter().filter_map(|id| tree.get(id))
}

/// The colour the text `word` is drawn in, and the fill of the box around it.
fn drawn(tree: &Tree, word: &str) -> (Color, Color) {
    let id = tree
        .iter()
        .find(|&id| {
            matches!(tree.get(id).map(|n| &n.kind), Some(Kind::Text { text, .. }) if &**text == word)
        })
        .unwrap_or_else(|| panic!("no `{word}`"));
    let Some(Kind::Text { style, .. }) = tree.get(id).map(|n| &n.kind) else {
        unreachable!()
    };
    let ground = std::iter::successors(tree.parent(id), |&i| tree.parent(i))
        .find_map(|i| match tree.get(i)?.paint.fill {
            Some(Fill::Solid(c)) if c.0[3] == 255 => Some(c),
            _ => None,
        })
        .unwrap_or_else(|| panic!("nothing behind `{word}`"));
    (style.color, ground)
}

/// A chip's dot beside the text `word` is filled in the word's colour and shows against
/// what is behind the chip.
fn assert_dot(tree: &Tree, word: &str, at: &str) {
    let (text, ground) = drawn(tree, word);
    let id = tree
        .iter()
        .find(|&id| {
            matches!(tree.get(id).map(|n| &n.kind), Some(Kind::Text { text, .. }) if &**text == word)
        })
        .unwrap_or_else(|| panic!("no `{word}`"));
    let chip = tree.parent(id).expect("the chip");
    let dot = tree
        .children(chip)
        .iter()
        .filter_map(|&c| tree.get(c))
        .find(|n| n.paint.shape == Shape::Circle)
        .unwrap_or_else(|| panic!("{at}: no dot"));
    assert_eq!(dot.paint.fill, Some(Fill::Solid(text)), "{at}");
    assert!(contrast(text, ground) >= 4.5, "{at}");
}

fn record(value: &Value) -> BTreeMap<String, Value> {
    let Value::Map(m) = value else {
        panic!("not a record")
    };
    m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn first(scope: &FixtureScope, name: &str) -> Value {
    match scope.var(name) {
        Some(Value::List(l)) => l[0].clone(),
        other => panic!("{name} is {other:?}"),
    }
}

/// The token a status is written in.
fn status_token(status: Status) -> &'static str {
    match status {
        Status::Ready => "success",
        Status::Running | Status::Downloading => "accent",
        Status::SettingUp | Status::UpdateAvailable | Status::Paused => "warn",
        Status::Failed => "error",
        Status::NotInstalled | Status::Queued => "text-lo",
    }
}

#[test]
fn each_game_status_is_written_in_its_tone() {
    let pkg = default_skin();
    for &mode in &pkg.manifest.modes {
        for &status in Status::ALL {
            // One installed game, in this status.
            let mut scope = FixtureScope::new().on("apps", None);
            let mut entry = record(&first(&scope, "apps"));
            let mut game = record(&entry["game"]);
            game.insert("status".to_owned(), Value::str(status.name()));
            entry.insert("game".to_owned(), Value::Map(game.into_iter().collect()));
            scope.set_var(
                "apps",
                Value::List(vec![Value::Map(entry.into_iter().collect())]),
            );

            let tree = page(&pkg, mode, "apps", &scope);
            let (text, ground) = drawn(&tree, status.word());
            assert_dot(&tree, status.word(), status.name());
            let name = status.name();
            assert_eq!(
                text,
                token(&pkg, mode, status_token(status)),
                "{mode} {name}"
            );
            assert!(contrast(text, ground) >= 4.5, "{mode} {name}");
        }
    }
}

#[test]
fn a_library_cards_update_note_and_its_dot_are_in_the_update_tone() {
    let pkg = default_skin();
    for &mode in &pkg.manifest.modes {
        let scope = FixtureScope::new().on("library", None);
        let ui = UiState::defaults(&pkg.manifest);
        let binding = Binding {
            scope: &scope,
            ui: &ui,
            mode,
            default: None,
        };
        let frame = settle(&pkg, &binding, Viewport::new(1280.0, 800.0), 0.0)
            .unwrap_or_else(|e| panic!("{e}"));
        let tree = &frame.tree;
        let warn = token(&pkg, mode, "warn");
        let (text, ground) = drawn(tree, "Update 1.1.0");
        assert_eq!(text, warn, "{mode}");
        assert!(contrast(text, ground) >= 4.5, "{mode}");
        assert!(
            nodes(tree)
                .any(|n| n.paint.shape == Shape::Circle && n.paint.fill == Some(Fill::Solid(warn))),
            "{mode}: no dot"
        );
    }
}

#[test]
fn each_queue_job_state_is_a_chip_in_its_colour() {
    let pkg = default_skin();
    let states = [
        ("queued", "Queued", "text-lo"),
        ("running", "Running", "accent"),
        ("paused", "Paused", "warn"),
        ("failed", "Failed", "error"),
        ("done", "Done", "success"),
        ("cancelled", "Cancelled", "text-md"),
    ];
    for &mode in &pkg.manifest.modes {
        for (state, word, colour) in states {
            // One job in this state, with no steps: theirs are words of their own.
            let mut scope = FixtureScope::new().on("queue", None);
            let mut job = record(&first(&scope, "queue"));
            job.insert("state".to_owned(), Value::str(state));
            job.insert("steps".to_owned(), Value::List(Vec::new()));
            scope.set_var(
                "queue",
                Value::List(vec![Value::Map(job.into_iter().collect())]),
            );

            let tree = page(&pkg, mode, "queue", &scope);
            let (text, ground) = drawn(&tree, word);
            assert_eq!(text, token(&pkg, mode, colour), "{mode} {state}");
            assert!(contrast(text, ground) >= 4.5, "{mode} {state}");
            assert_dot(&tree, word, state);
        }
    }
}

#[test]
fn the_main_button_has_its_own_legible_fill() {
    let pkg = default_skin();
    for &mode in &pkg.manifest.modes {
        let tree = page(&pkg, mode, "updates", &two_updates());
        let (text, ground) = drawn(&tree, "Update all");
        assert_eq!(text, token(&pkg, mode, "on-primary"), "{mode}");
        assert_eq!(ground, token(&pkg, mode, "primary"), "{mode}");
        assert!(contrast(text, ground) >= 4.5, "{mode}");
    }
    // In dark it is a deeper blue than the accent that links and bars are drawn in.
    let dark = |name| token(&pkg, Mode::Dark, name);
    assert_eq!(dark("primary"), Color([0x3b, 0x62, 0xc4, 0xff]));
    assert_ne!(dark("primary"), dark("accent"));
}

#[test]
fn a_state_the_skin_does_not_know_stays_grey() {
    let pkg = default_skin();
    for &mode in &pkg.manifest.modes {
        let mut scope = FixtureScope::new().on("queue", None);
        let mut job = record(&first(&scope, "queue"));
        job.insert("state".to_owned(), Value::str("foo"));
        job.insert("steps".to_owned(), Value::List(Vec::new()));
        scope.set_var(
            "queue",
            Value::List(vec![Value::Map(job.into_iter().collect())]),
        );
        let tree = page(&pkg, mode, "queue", &scope);
        let (text, _) = drawn(&tree, "Foo");
        assert_eq!(text, token(&pkg, mode, "text-md"), "{mode}");
        assert_dot(&tree, "Foo", "foo");
    }
}

/// A game's status is one of the contract's, and its word is the engine's: another one
/// is refused rather than drawn without a word.
#[test]
fn an_unknown_game_status_is_refused() {
    let pkg = default_skin();
    let mut scope = FixtureScope::new().on("apps", None);
    let mut entry = record(&first(&scope, "apps"));
    let mut game = record(&entry["game"]);
    game.insert("status".to_owned(), Value::str("foo"));
    entry.insert("game".to_owned(), Value::Map(game.into_iter().collect()));
    scope.set_var(
        "apps",
        Value::List(vec![Value::Map(entry.into_iter().collect())]),
    );
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: Mode::Dark,
        default: None,
    };
    let Err(refused) = pkg.bind("apps", &binding) else {
        panic!("the route bound");
    };
    assert!(
        refused.to_string().contains("unknown status `foo`"),
        "{refused}"
    );
}
