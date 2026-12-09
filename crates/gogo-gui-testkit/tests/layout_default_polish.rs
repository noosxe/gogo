//! The Default skin's layout (issue #895): one scale of headings, the same in a small
//! window; the library's counts and view choice on one row, and its cards' buttons at
//! the bottom; an installed app's row of actions.

use gogo_gui_testkit::scenes::{LibraryFrame, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::expr::Scope as _;
use gogo_skin::{
    ArgValue, Binding, Bound, Mode, PopupContent, SkinPackage, TokenValue, UiState, Value,
};
use gogo_ui_ir::{Color, Kind, NodeId, Role};
use gogo_ui_layout::Viewport;

/// A window as the app asks for it, and the smallest, where the skin is compact.
const SIZES: [(f32, f32); 2] = [(1280.0, 800.0), (640.0, 400.0)];

fn on(route: &str) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    scope
}

fn frame(scope: &FixtureScope, (w, h): (f32, f32)) -> LibraryFrame {
    let viewport = Viewport::new(w, h);
    settled_page(gogo_skins::DEFAULT, Mode::Light, scope, viewport)
        .unwrap_or_else(|e| panic!("{e}"))
}

/// Whether the node is the one named `name`, or under it.
fn within(f: &LibraryFrame, id: NodeId, name: &str) -> bool {
    let top = f.tree.by_name(name).unwrap_or_else(|| panic!("no {name}"));
    std::iter::successors(Some(id), |&i| f.tree.parent(i)).any(|i| i == top)
}

/// The sizes the route's own texts that read `word` are drawn at: the shell's navigation
/// says some of the same words.
fn sizes(f: &LibraryFrame, word: &str) -> Vec<f32> {
    f.tree
        .iter()
        .filter(|&id| within(f, id, "main"))
        .filter_map(|id| match &f.tree.get(id)?.kind {
            Kind::Text { text, style } if text == word => Some(style.size),
            _ => None,
        })
        .collect()
}

#[test]
fn every_heading_is_on_one_scale_in_a_small_window_too() {
    let signed_out = {
        let mut scope = on("sign-in");
        scope.set_field("account", "signed_in", Value::Bool(false));
        scope
    };
    // The route, a heading on it, and its size: page 28, section 18, item 14, label 12.
    let headings = [
        (on("library"), "Library", 28.0),
        (on("queue"), "Queue", 28.0),
        (on("updates"), "Updates", 28.0),
        (on("saves"), "Cloud saves", 28.0),
        (on("apps"), "Installed apps", 28.0),
        (on("runtimes"), "Runtimes", 28.0),
        (on("doctor"), "Doctor", 28.0),
        (on("settings"), "Settings", 28.0),
        (on("about"), "About gogo", 28.0),
        (on("game"), "Example Quest", 28.0),
        (on("runtimes"), "Renderers", 18.0),
        (on("sign-in"), "Signed in", 18.0),
        (signed_out, "Sign in to GOG", 18.0),
        (on("apps"), "Example Quest", 14.0),
        (on("runtimes"), "proton-9", 14.0),
        (on("settings"), "DOWNLOADS", 12.0),
    ];
    for size in SIZES {
        for (scope, word, expected) in &headings {
            let found = sizes(&frame(scope, size), word);
            assert_eq!(
                found.first(),
                Some(expected),
                "{word} at {size:?}: {found:?}"
            );
        }
    }
}

/// Where the route's content ends, inside its padding and the scrollbar's gutter.
fn content_end(f: &LibraryFrame) -> f64 {
    let outlet = f
        .tree
        .iter()
        .find(|&id| f.tree.key(id).is_some_and(|k| k.ends_with("/outlet.0")))
        .expect("the outlet");
    f.laid.content(outlet).expect("placed").x1
}

#[test]
fn the_librarys_counts_and_view_choice_share_a_row() {
    for size in SIZES {
        let f = frame(&on("library"), size);
        let rect = |name: &str| {
            let id = f.tree.by_name(name).unwrap_or_else(|| panic!("no {name}"));
            f.laid.rect(id).expect("placed")
        };
        let (counts, grid, list) = (rect("stats"), rect("view-grid"), rect("view-list"));
        for choice in [grid, list] {
            let middle = (choice.y0 + choice.y1) / 2.0;
            assert!(
                counts.y0 < middle && middle < counts.y1.max(choice.y1),
                "{size:?}: counts {counts:?}, choice {choice:?}"
            );
        }
        assert!(counts.x1 <= grid.x0 && grid.x1 <= list.x0, "{size:?}");
        let right = content_end(&f);
        assert!(
            (list.x1 - right).abs() < 0.5,
            "{size:?}: {} {right}",
            list.x1
        );
    }
}

#[test]
fn the_buttons_of_a_row_of_cards_end_on_one_line_at_the_bottom() {
    for size in SIZES {
        let f = frame(&on("library"), size);
        // Each card's cell, and how far above the cell's bottom its last button ends.
        let cards: Vec<(f64, f64)> = f
            .tree
            .iter()
            .filter(|&id| f.tree.get(id).is_some_and(|n| n.item.is_some()))
            .filter_map(|cell| {
                let c = f.laid.rect(cell)?;
                let lowest = f
                    .tree
                    .iter()
                    .filter(|&id| {
                        f.tree.get(id).is_some_and(|n| n.a11y.role == Role::Button)
                            && std::iter::successors(f.tree.parent(id), |&i| f.tree.parent(i))
                                .any(|i| i == cell)
                    })
                    .filter_map(|id| f.laid.rect(id))
                    .map(|r| r.y1)
                    .reduce(f64::max)?;
                (c.height() > 0.0).then_some((c.y0, c.y1 - lowest))
            })
            .collect();
        assert!(cards.len() >= 3, "{size:?}: {} cards", cards.len());
        for &(row, below) in &cards {
            // The card's own padding and border, whatever the card says above them.
            assert!(
                (12.0..=14.0).contains(&below),
                "{size:?}: the row at {row} has {below} px under a button"
            );
        }
    }
}

const TITLE: &str = "Example Quest";

fn default_skin() -> SkinPackage {
    built_in(gogo_skins::DEFAULT)
}

/// A copy of the record `value` with `field` set.
fn with(value: &Value, field: &str, to: Value) -> Value {
    let Value::Map(m) = value else {
        panic!("not a record")
    };
    let mut m = m.clone();
    m.insert(field.to_owned(), to);
    Value::Map(m)
}

fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    match value {
        Value::Map(m) => &m[name],
        other => panic!("not a record: {other:?}"),
    }
}

fn items(scope: &FixtureScope, name: &str) -> Vec<Value> {
    match scope.var(name) {
        Some(Value::List(l)) => l.clone(),
        other => panic!("{name} is {other:?}"),
    }
}

/// The `apps` route with one installed game, in `status`, and the queue's jobs for it:
/// each a kind and a state.
fn app(status: &str, jobs: &[(&str, &str)]) -> FixtureScope {
    let mut scope = on("apps");
    let entry = items(&scope, "apps")[0].clone();
    let game = with(field(&entry, "game"), "status", Value::str(status));
    let job = items(&scope, "queue")[0].clone();
    let jobs = jobs
        .iter()
        .map(|&(kind, state)| {
            let job = with(&job, "game", game.clone());
            let job = with(&job, "kind", Value::str(kind));
            with(&job, "state", Value::str(state))
        })
        .collect();
    scope.set_var("apps", Value::List(vec![with(&entry, "game", game)]));
    scope.set_var("queue", Value::List(jobs));
    scope
}

fn bind(scope: &FixtureScope) -> Bound {
    let pkg = default_skin();
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope,
        ui: &ui,
        mode: Mode::Dark,
        default: None,
    };
    pkg.bind("apps", &binding).unwrap_or_else(|e| panic!("{e}"))
}

/// The accessible names of the buttons in view, in order.
fn buttons(bound: &Bound) -> Vec<String> {
    bound
        .tree
        .iter()
        .filter_map(|id| bound.tree.get(id))
        .filter(|n| matches!(n.a11y.role, Role::Button | Role::MenuButton))
        .filter_map(|n| n.a11y.name.clone())
        // The two for orphaned games are the page's, not a row's.
        .filter(|n| !n.contains("orphaned"))
        .collect()
}

/// What the row's menu offers: each entry's name, action and arguments.
fn menu(bound: &Bound) -> Vec<(String, &'static str, Vec<String>)> {
    let PopupContent::Menu(entries) = &bound.popups.first().expect("the menu").content else {
        panic!("not a menu")
    };
    entries
        .iter()
        .map(|e| {
            let call = bound
                .actions
                .get(e.action.expect("an action"))
                .expect("a call");
            let args = call
                .args
                .iter()
                .map(|a| match &a.value {
                    ArgValue::Value(v) => v.display(),
                    other => panic!("{other:?}"),
                })
                .collect();
            (e.name.clone(), call.spec.name, args)
        })
        .collect()
}

fn entry(name: &str, action: &'static str, args: &[&str]) -> (String, &'static str, Vec<String>) {
    (
        format!("{name} {TITLE}"),
        action,
        args.iter().map(|&a| a.to_owned()).collect(),
    )
}

#[test]
fn an_idle_apps_row_shows_five_actions_and_keeps_the_rest_in_its_menu() {
    let bound = bind(&app("ready", &[]));
    assert_eq!(
        buttons(&bound),
        [
            format!("Play {TITLE}"),
            format!("Details of {TITLE}"),
            format!("More actions for {TITLE}"),
            format!("Remove game {TITLE}"),
            format!("Remove game, keep settings: {TITLE}"),
        ]
    );
    // What each entry calls is what its button called.
    assert_eq!(
        menu(&bound),
        [
            entry("Open the folder of", "game.open_folder", &[GAME_ID, "game"]),
            entry("Verify", "game.verify", &[GAME_ID]),
            entry("Run setup for", "game.setup", &[GAME_ID]),
            entry("Move", "game.move", &[GAME_ID, "chosen"]),
            entry(
                "Move to default folder:",
                "game.move",
                &[GAME_ID, "default"]
            ),
        ]
    );
}

#[test]
fn a_download_or_set_up_under_way_leaves_only_the_folder_in_the_menu() {
    let names = |scope: &FixtureScope| -> Vec<String> {
        menu(&bind(scope))
            .into_iter()
            .map(|(name, ..)| name)
            .collect()
    };
    let folder = [format!("Open the folder of {TITLE}")];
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
            assert_eq!(names(&scope), folder, "{kind} {state}");
        }
    }
    for status in ["downloading", "setting_up", "queued", "paused"] {
        assert_eq!(names(&app(status, &[])), folder, "{status}");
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
        assert_eq!(names(&app("ready", &[job])).len(), 5, "{job:?}");
    }
    // A job about no game, a runtime's install, is nobody's.
    let mut scope = app("ready", &[("download", "running")]);
    let job = items(&scope, "queue")[0].clone();
    scope.set_var("queue", Value::List(vec![with(&job, "game", Value::Null)]));
    assert_eq!(names(&scope).len(), 5);
    // Nor does another game's.
    let mut scope = app("ready", &[("download", "running")]);
    let job = items(&scope, "queue")[0].clone();
    let other = with(field(&job, "game"), "id", Value::str("another"));
    scope.set_var("queue", Value::List(vec![with(&job, "game", other)]));
    assert_eq!(names(&scope).len(), 5);
}

#[test]
fn the_removes_stay_marked_and_at_the_rows_far_end_at_every_size() {
    let pkg = default_skin();
    let Some(TokenValue::Colour(error)) = pkg.tokens[&Mode::Light].get("error").map(|t| &t.value)
    else {
        panic!("no error colour")
    };
    let error = Color([error.r, error.g, error.b, error.a]);
    for size in SIZES {
        let f = frame(&app("ready", &[]), size);
        let named = |name: String| {
            f.tree
                .iter()
                .find(|&id| {
                    f.tree
                        .get(id)
                        .is_some_and(|n| n.a11y.name.as_deref() == Some(name.as_str()))
                })
                .unwrap_or_else(|| panic!("no {name}"))
        };
        let rect = |id: NodeId| f.laid.rect(id).expect("placed");
        let removes = [
            named(format!("Remove game {TITLE}")),
            named(format!("Remove game, keep settings: {TITLE}")),
        ];
        for id in removes {
            let border = f.tree.get(id).expect("a node").paint.border[0];
            assert_eq!(border.map(|s| s.color), Some(error), "{size:?}");
        }
        // Every action is inside the page, and the removes end where the row does.
        let more = rect(named(format!("More actions for {TITLE}")));
        let last = rect(removes[1]);
        let end = content_end(&f);
        assert!(
            more.x1 <= end && last.x1 <= end,
            "{size:?}: {} {} {end}",
            more.x1,
            last.x1
        );
        // The button's row of removes, the row of actions, and the card around it.
        let card = std::iter::successors(Some(removes[1]), |&i| f.tree.parent(i))
            .nth(3)
            .expect("the card");
        let row_end = f.laid.content(card).expect("placed").x1;
        assert!(
            (row_end - last.x1).abs() < 0.5,
            "{size:?}: the last button ends at {}, its row at {row_end}",
            last.x1
        );
        let first = rect(removes[0]);
        assert!(
            first.y0 >= more.y1 || first.x0 >= more.x1 + 12.0,
            "{size:?}: {first:?} beside {more:?}"
        );
    }
}
