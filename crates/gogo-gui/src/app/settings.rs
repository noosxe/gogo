//! The window's on-or-off settings: how a skin sets them and what the sources say.

use gogo_gui_model::{GuiFlag, SourceKey};
use gogo_skin::expr::Scope as _;
use gogo_ui_shell::accesskit::Role;

use super::choosing::{error, go_to_settings};
use super::commands::ctrl_k;
use super::tests::{SIZE, app, bounds, click_at, frame, press};
use super::*;
use crate::prefs::Prefs;

/// Field `field` of the `app` source.
fn app_says(app: &mut App, field: &str) -> Option<Value> {
    // No route of the test's reads it, so nothing has watched it yet.
    app.data
        .watch(SourceKey::new("app", &[]).into_iter().collect());
    match app.data.scope().var("app") {
        Some(Value::Map(fields)) => fields.get(field).cloned(),
        _ => None,
    }
}

/// Field `field` of the row of the `settings` source for `flag`.
fn row_says(app: &App, flag: GuiFlag, field: &str) -> Option<Value> {
    let scope = app.data.scope();
    let Some(Value::List(rows)) = scope.var("settings") else {
        return None;
    };
    let key = Value::str(flag.key());
    rows.iter().find_map(|row| match row {
        Value::Map(row) if row.get("key") == Some(&key) => row.get(field).cloned(),
        _ => None,
    })
}

fn kept_app(state: &std::path::Path) -> App {
    let mut app = app().with_prefs(Prefs::load(Some(state.to_owned())));
    frame(&mut app);
    go_to_settings(&mut app, 10);
    app
}

#[test]
fn the_settings_route_sets_each_and_the_next_run_has_it() {
    let tmp = tempfile::tempdir().expect("a temporary folder");
    for (flag, label, field) in [
        (GuiFlag::BigScreen, "Big screen", "big_screen"),
        (GuiFlag::ReducedMotion, "Reduced motion", "reduced_motion"),
    ] {
        let mut app = kept_app(tmp.path());
        assert_eq!(app_says(&mut app, field), Some(Value::Bool(false)));
        assert_eq!(row_says(&app, flag, "source"), Some(Value::str("default")));

        press(&mut app, Role::Switch, label, 100);

        assert_eq!(error(&app), None);
        assert_eq!(
            app_says(&mut app, field),
            Some(Value::Bool(true)),
            "{label}"
        );
        assert_eq!(row_says(&app, flag, "value"), Some(Value::Bool(true)));
        assert_eq!(row_says(&app, flag, "source"), Some(Value::str("file")));
        assert!(app.data.backend().runs.is_empty(), "the engine has no part");
        let mut next = kept_app(tmp.path());
        assert_eq!(
            app_says(&mut next, field),
            Some(Value::Bool(true)),
            "{label}"
        );
    }
}

#[test]
fn a_value_that_is_neither_true_nor_false_changes_nothing_and_says_so() {
    let mut app = app();

    app.set_flag(GuiFlag::BigScreen, &Value::str("large"));

    assert!(!app.prefs.on(GuiFlag::BigScreen));
    let error = error(&app).expect("an error");
    assert!(
        error.contains("gui.big_screen takes true or false"),
        "{error}"
    );
}

#[test]
fn a_choice_that_can_not_be_saved_applies_and_says_so() {
    let tmp = tempfile::tempdir().expect("a temporary folder");
    let blocked = tmp.path().join("gui");
    std::fs::write(&blocked, "a file where the folder goes").expect("a write");
    let mut app = app().with_prefs(Prefs::load(Some(blocked)));

    app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
    frame(&mut app);

    assert_eq!(app_says(&mut app, "big_screen"), Some(Value::Bool(true)));
    assert!(error(&app).is_some_and(|e| e.contains("could not be saved")));
}

#[test]
fn a_setting_set_to_what_it_is_changes_nothing_drawn() {
    let mut app = app();
    go_to_settings(&mut app, 10);
    app.set_flag(GuiFlag::ReducedMotion, &Value::Bool(true));
    frame(&mut app);
    let revision = app.data.revision();

    app.set_flag(GuiFlag::ReducedMotion, &Value::Bool(true));

    assert_eq!(app.data.revision(), revision);
    assert!(!app.stale());
}

/// A frame as the shell asks for it, presented. Returns its scale and its logical size.
fn window(app: &mut App, (w, h): (f32, f32), scale: f64) -> (f64, (f64, f64)) {
    let frame = app.frame(w, h, scale);
    let drawn = (frame.scale, (frame.list.width, frame.list.height));
    app.show(Duration::ZERO);
    drawn
}

fn big() -> App {
    let mut app = app();
    app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
    app
}

#[test]
fn big_screen_zooms_on_top_of_the_window_s_scale() {
    for (size, os, zoom) in [
        ((1280.0, 800.0), 1.0, 1.75),
        ((1920.0, 1080.0), 2.0, 1.75),
        // No further than the smallest window still fits.
        ((960.0, 600.0), 1.0, 1.5),
        ((1920.0, 480.0), 1.0, 1.2),
        ((640.0, 400.0), 1.25, 1.0),
        ((500.0, 300.0), 1.0, 1.0),
    ] {
        let (scale, (w, h)) = window(&mut big(), size, os);

        assert!((scale - os * zoom).abs() < 1e-6, "{size:?}: {scale}");
        assert!((w - f64::from(size.0) / zoom).abs() < 1e-3, "{size:?}: {w}");
        assert!((h - f64::from(size.1) / zoom).abs() < 1e-3, "{size:?}: {h}");
        assert_eq!(window(&mut app(), size, os).0, os, "off");
    }
}

#[test]
fn a_press_in_the_zoomed_layout_and_the_tree_s_transform_follow_the_zoom() {
    let mut app = big();
    window(&mut app, SIZE, 1.0);
    // Where the layout has it: the zoomed frame's logical px.
    let (x, y) = bounds(&mut app, Role::Button, "Library");
    // The root's transform takes the tree to device px: the same place the shell reads
    // the pointer at.
    let tree = app.accessibility_tree();
    let root = &tree.nodes.iter().find(|(id, _)| id.0 == 0);
    let transform = root.and_then(|(_, n)| n.transform()).expect("a transform");
    assert_eq!(transform.as_coeffs()[0], 1.75);

    click_at(&mut app, (x, y), 10);

    assert_eq!(app.data.location().route, "library");
}

#[test]
fn turning_big_screen_on_draws_the_next_frame_larger_and_closes_a_popup() {
    let mut app = app();
    window(&mut app, SIZE, 1.0);
    ctrl_k(&mut app, 10);
    window(&mut app, SIZE, 1.0);
    assert!(app.shown.popup.is_some());

    app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
    assert!(app.stale(), "a frame is asked for");
    let (scale, _) = window(&mut app, SIZE, 1.0);

    assert_eq!(scale, 1.75);
    assert!(app.shown.popup.is_none(), "the palette");
}

#[test]
fn turning_big_screen_on_closes_a_menu() {
    let mut app = app();
    window(&mut app, SIZE, 1.0);
    super::menus::open(&mut app, Role::Button, "More", 10);
    assert!(app.shown.popup.is_some());

    app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
    window(&mut app, SIZE, 1.0);

    assert!(app.shown.popup.is_none());
}
