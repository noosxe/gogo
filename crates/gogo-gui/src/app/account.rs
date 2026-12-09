//! The account menu over the fake engine, driven as the shell drives the app.

use std::collections::BTreeMap;

use gogo_gui_model::{ErrorView, SourceKey};
use gogo_ui_interact::{Key, PointerButton};
use gogo_ui_shell::accesskit::Role;

use super::tests::{app, at, bounds, click_at, frame, key, press};
use super::*;

const ITEM: &str = "item \"Open game folder\" action=\"game.open_folder\" args=\"{$id} game\"";

/// The built-in skin with a button in the sidebar and an item of the game's menu that
/// ask for the account menu, and no account shown anywhere.
fn with_button() -> App {
    let mut files = gogo_skins::default().to_files();
    let mut edit = |name: &str, from: &str, to: String| {
        let (_, data) = files.iter_mut().find(|(p, _)| p == name).expect("a file");
        let text = String::from_utf8(std::mem::take(data)).expect("utf-8");
        assert!(text.contains(from), "{name}: {from}");
        *data = text.replace(from, &to).into_bytes();
    };
    let row = "button style=\"account\"";
    edit(
        "routes/shell.kdl",
        row,
        format!("button \"Who\" action=\"account.menu\"\n            {row}"),
    );
    edit(
        "routes/game.kdl",
        ITEM,
        "item \"Account\" action=\"account.menu\"".to_owned(),
    );
    let mut app = app();
    app.page.replace_built_in(files);
    frame(&mut app);
    app
}

/// Presses the button, and presents the menu.
fn open(app: &mut App, ms: u64) {
    press(app, Role::Button, "Who", ms);
    frame(app);
}

/// The menu's entries as a screen reader finds them, and whether each can be chosen.
fn items(app: &mut App) -> Vec<(String, bool)> {
    app.accessibility_tree()
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::MenuItem)
        .map(|(_, n)| (n.label().unwrap_or_default().to_owned(), !n.is_disabled()))
        .collect()
}

/// What the `account` source says from now on.
fn account(app: &mut App, signed_in: bool, username: Option<&str>) {
    let value = Value::Map(BTreeMap::from([
        ("signed_in".to_owned(), Value::Bool(signed_in)),
        (
            "username".to_owned(),
            username.map_or(Value::Null, Value::str),
        ),
        ("avatar".to_owned(), Value::Null),
    ]));
    let key = SourceKey::new("account", &[]).expect("a source");
    let backend = app.data.backend();
    let (_, slot) = backend
        .subscriptions
        .iter()
        .find(|(k, _)| *k == key)
        .expect("watched");
    slot.set(value);
    app.data.pump();
}

fn is_open(app: &App) -> bool {
    app.shown.popup.is_some()
}

/// Where the menu's box is.
fn card(app: &App) -> gogo_ui_layout::Rect {
    let popup = app.shown.popup.as_ref().expect("a menu");
    let node = popup.tree().by_key("popup/box").expect("its box");
    let layers = app.shown.layers();
    let layer = layers.iter().find(|l| l.id == popup.id).expect("its layer");
    layer.laid.rect(node).expect("laid out")
}

#[test]
fn the_account_is_watched_without_a_skin_that_shows_it() {
    let app = app();
    let backend = app.data.backend();
    assert!(
        backend
            .subscriptions
            .iter()
            .any(|(k, _)| k.name() == "account")
    );
}

#[test]
fn signed_in_it_says_who_and_offers_to_sign_out() {
    let mut app = with_button();
    open(&mut app, 10);
    assert_eq!(
        items(&mut app),
        [
            ("Signed in as player-one".to_owned(), false),
            ("Sign out\u{2026}".to_owned(), true),
            ("Sign out and delete local data\u{2026}".to_owned(), true),
        ]
    );
    let focus = app.interaction.focus().expect("focus").key.clone();
    assert_eq!(focus, "popup/item/1");
    assert!(
        !app.data
            .backend()
            .planned
            .iter()
            .any(|name| name.starts_with("account")),
        "opening plans nothing of the menu's"
    );
}

#[test]
fn only_deleting_local_data_is_set_apart() {
    let mut app = with_button();
    open(&mut app, 10);
    let popup = app.shown.popup.as_ref().expect("a menu");
    let apart: Vec<bool> = (0..3)
        .map(|i| {
            let key = format!("popup/item/{i}/rule");
            popup.tree().by_key(&key).is_some()
        })
        .collect();
    assert_eq!(apart, [false, false, true]);
}

#[test]
fn a_name_is_cleaned_and_cut_and_may_be_missing() {
    let mut app = with_button();
    account(&mut app, true, Some("a\u{202e}b\nc\u{7}"));
    open(&mut app, 10);
    assert_eq!(items(&mut app)[0].0, "Signed in as ab c");
    // Another value closes the menu: it lists something else.
    account(&mut app, true, Some(&"x".repeat(100)));
    frame(&mut app);
    assert!(!is_open(&app));
    open(&mut app, 20);
    let long = format!("Signed in as {}\u{2026}", "x".repeat(40));
    assert_eq!(items(&mut app)[0].0, long);
    account(&mut app, true, None);
    frame(&mut app);
    open(&mut app, 30);
    assert_eq!(items(&mut app)[0], ("Signed in".to_owned(), false));
}

#[test]
fn signed_out_it_offers_to_sign_in() {
    let mut app = with_button();
    account(&mut app, false, None);
    frame(&mut app);
    app.data.backend_mut().prompts.insert(
        "account.sign_in",
        PromptSpec::Confirm {
            label: "Sign in".to_owned(),
        },
    );
    open(&mut app, 10);
    assert_eq!(items(&mut app), [("Sign in".to_owned(), true)]);
    key(&mut app, Key::Enter, 20);
    frame(&mut app);
    assert!(!is_open(&app));
    assert!(app.shown.dialog.is_some(), "the app asks");
}

#[test]
fn signing_out_shows_the_plan_before_anything_runs() {
    for (down, purge) in [(0, false), (1, true)] {
        let mut app = with_button();
        open(&mut app, 10);
        for ms in 0..down {
            key(&mut app, Key::ArrowDown, 20 + ms);
        }
        key(&mut app, Key::Enter, 30);
        frame(&mut app);
        frame(&mut app);
        assert_eq!(app.data.backend().planned.last(), Some(&"account.sign_out"));
        assert!(app.data.backend().runs.is_empty(), "{purge}");
        assert!(app.shown.dialog.is_some(), "the card");
        assert!(!is_open(&app));
    }
}

#[test]
fn it_hangs_from_the_button_that_asked() {
    let mut app = with_button();
    let (x, y) = bounds(&mut app, Role::Button, "Who");
    open(&mut app, 10);
    let card = card(&app);
    assert!(card.x0 <= x, "{card:?} {x}");
    // Above or below the button, close to it.
    let gap = (card.y0 - y).abs().min((card.y1 - y).abs());
    assert!(gap < 60.0, "{card:?} {y}");
    // The same button again is a press outside: it closes.
    click_at(&mut app, (x, y), 20);
    frame(&mut app);
    assert!(!is_open(&app));
}

#[test]
fn without_a_control_it_is_at_the_top_right() {
    let mut app = with_button();
    press(&mut app, Role::Button, "More", 10);
    frame(&mut app);
    press(&mut app, Role::MenuItem, "Account", 20);
    frame(&mut app);
    frame(&mut app);
    assert!(is_open(&app));
    assert_eq!(items(&mut app).len(), 3);
    let card = card(&app);
    let width = f64::from(app.shown.size.0);
    assert!((card.x1 - (width - 8.0)).abs() < 1.0, "{card:?}");
    assert!((card.y0 - 8.0).abs() < 1.0, "{card:?}");
}

#[test]
fn it_closes_as_other_popups_do() {
    let mut app = with_button();
    open(&mut app, 10);
    key(&mut app, Key::Escape, 20);
    assert!(!is_open(&app));
    assert_eq!(app.data.location().route, "game", "Esc did not go back");

    let library = bounds(&mut app, Role::Button, "Library");
    open(&mut app, 30);
    click_at(&mut app, library, 40);
    frame(&mut app);
    assert!(!is_open(&app));
    assert_eq!(app.data.location().route, "game", "nothing was pressed");

    open(&mut app, 50);
    app.invoke_named("nav.back", InputEvent(1_000));
    frame(&mut app);
    assert!(!is_open(&app), "a route change");

    open(&mut app, 60);
    app.draw((1000.0, 700.0));
    app.show(at(70));
    assert!(!is_open(&app), "a resize");

    frame(&mut app);
    open(&mut app, 80);
    app.popups.clear();
    frame(&mut app);
    open(&mut app, 90);
    app.data
        .failures()
        .report(ErrorView::failed("x", "it failed".to_owned()));
    app.data.pump();
    frame(&mut app);
    frame(&mut app);
    assert!(app.shown.dialog.is_some(), "a safety screen");
    assert!(!is_open(&app) && app.popups.is_empty());
}

#[test]
fn before_it_is_on_the_display_only_esc_acts() {
    let mut app = with_button();
    let who = bounds(&mut app, Role::Button, "Who");
    click_at(&mut app, who, 10);
    assert!(!app.popups.is_empty() && !is_open(&app));
    // Whatever the page had planned already.
    let planned = app.data.backend().planned.clone();
    let button = PointerButton::Primary;
    let (x, y) = who;
    app.input(Input::PointerDown { button, x, y }, at(20));
    app.input(Input::PointerUp { button, x, y }, at(21));
    let enter = Input::KeyDown {
        key: Key::Enter,
        mods: Default::default(),
        repeat: false,
    };
    app.input(enter, at(22));
    assert_eq!(app.data.backend().planned, planned);
}

#[test]
fn a_skins_popup_look_does_not_reach_the_account_menu() {
    let mut app = with_button();
    app.set_mode("dark");
    frame(&mut app);
    open(&mut app, 10);
    let own = crate::colors::of(gogo_skin::Mode::Dark);
    let popup = app.shown.popup.as_ref().expect("a menu");
    let tree = popup.tree();
    let card = tree
        .get(tree.by_key("popup/box").expect("its box"))
        .expect("node");
    assert_eq!(card.paint.fill, Some(gogo_ui_ir::Fill::Solid(own.card)));
    assert_eq!(card.paint.border[0].map(|s| s.color), Some(own.edge));
}
