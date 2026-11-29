//! The window's on-or-off settings: how a skin sets them and what the sources say.

use gogo_gui_model::{GuiFlag, SourceKey};
use gogo_skin::expr::Scope as _;
use gogo_ui_shell::accesskit::Role;

use super::choosing::{error, go_to_settings};
use super::tests::{app, frame, press};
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
