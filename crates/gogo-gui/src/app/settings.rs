//! The window's on-or-off settings: how a skin sets them and what the sources say.

use gogo_gui_model::{GuiFlag, SourceKey};
use gogo_skin::Mode;
use gogo_skin::expr::Scope as _;
use gogo_ui_interact::Key;
use gogo_ui_shell::accesskit::Role;

use super::choosing::{error, go_to_settings, installed, light};
use super::commands::ctrl_k;
use super::tests::{SIZE, app, at, bounds, click_at, frame, press};
use super::*;
use crate::desktop::{Desktop, Preference};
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
    key_says(app, flag.key(), field)
}

/// Field `field` of the row of the `settings` source for `key`.
fn key_says(app: &App, key: &str, field: &str) -> Option<Value> {
    let scope = app.data.scope();
    let Some(Value::List(rows)) = scope.var("settings") else {
        return None;
    };
    let key = Value::str(key);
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
    let tmp = crate::skins::private_tmp();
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
    let tmp = crate::skins::private_tmp();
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

/// Every control of what is on the display, as `(name, bounds)` in logical px.
fn controls(app: &mut App) -> Vec<(String, f64, f64, f64, f64)> {
    let tree = app.accessibility_tree();
    tree.nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::Button || n.role() == Role::Switch)
        .filter_map(|(_, n)| {
            let r = n.bounds()?;
            Some((
                n.label().unwrap_or_default().to_owned(),
                r.x0,
                r.y0,
                r.x1,
                r.y1,
            ))
        })
        .collect()
}

#[test]
fn big_screen_keeps_the_page_and_the_app_s_screens_inside_the_safe_area() {
    // 5% of 1280x800, in the logical px of a frame zoomed 1.75 times.
    let (x, y) = (64.0 / 1.75, 40.0 / 1.75);
    let inside = |app: &mut App, what: &str| {
        let (width, height) = (1280.0 / 1.75, 800.0 / 1.75);
        let controls = controls(app);
        assert!(!controls.is_empty(), "{what}");
        for (name, x0, y0, _, y1) in controls {
            // What a skin's column scrolls or clips may run past the far edges.
            assert!(
                x0 >= x - 0.5 && y0 >= y - 0.5,
                "{what}: {name} at {x0},{y0}"
            );
            if what != "page" {
                assert!(x0 <= width - x && y1 <= height - y + 0.5, "{what}: {name}");
            }
        }
    };
    let mut app = big();
    window(&mut app, SIZE, 1.0);
    inside(&mut app, "page");

    app.skin_failed("a long enough reason to be shown");
    window(&mut app, SIZE, 1.0);
    inside(&mut app, "error");
}

#[test]
fn big_screen_zooms_on_top_of_the_window_s_scale() {
    for (size, os, zoom) in [
        ((1280.0, 800.0), 1.0, 1.75),
        ((1920.0, 1080.0), 2.0, 1.75),
        // No further than the smallest window still fits.
        ((960.0, 600.0), 1.0, 1.35),
        ((1920.0, 480.0), 1.0, 1.08),
        ((640.0, 400.0), 1.25, 1.0),
    ] {
        let (scale, (w, h)) = window(&mut big(), size, os);

        assert!((scale - os * zoom).abs() < 1e-6, "{size:?}: {scale}");
        assert!((w - f64::from(size.0) / zoom).abs() < 1e-3, "{size:?}: {w}");
        assert!((h - f64::from(size.1) / zoom).abs() < 1e-3, "{size:?}: {h}");
        assert_eq!(window(&mut app(), size, os).0, os, "off");
    }
}

#[test]
fn a_window_under_the_smallest_size_is_laid_out_at_it_and_scaled_down() {
    // Under 640x400 in either dimension: the layout keeps 640x400 and the frame is
    // scaled to fit; the least is 0.25 (and a size of 0, a minimised window, is that).
    for (size, zoom) in [
        ((640.0, 400.0), 1.0),
        ((639.0, 400.0), 639.0 / 640.0),
        ((320.0, 200.0), 0.5),
        ((200.0, 400.0), 200.0 / 640.0),
        ((640.0, 100.0), 0.25),
        ((100.0, 50.0), 0.25),
        ((0.0, 0.0), 0.25),
    ] {
        for (on, os) in [(false, 1.0), (true, 1.0), (false, 2.0)] {
            let mut app = if on { big() } else { app() };
            let (scale, (w, h)) = window(&mut app, size, os);
            let zoom = f64::from(zoom as f32);
            assert!((scale - os * zoom).abs() < 1e-6, "{size:?} {on}: {scale}");
            assert!(
                scale.is_finite() && w.is_finite() && h.is_finite(),
                "{size:?}"
            );
            assert!(w >= 640.0 - 1e-3 && h >= 400.0 - 1e-3, "{size:?}: {w}x{h}");
        }
    }
}

#[test]
fn a_click_lands_on_the_control_drawn_there_scaled_down_or_zoomed() {
    // (case, zoomed layout, window size, button, the root's scale, route reached,
    // whether the route is checked to differ before the click)
    for (case, zoomed, size, label, scale, route, check_before) in [
        (
            "scaled down",
            false,
            (320.0, 200.0),
            "Queue",
            0.5,
            "queue",
            true,
        ),
        ("zoomed", true, SIZE, "Library", 1.75, "library", false),
    ] {
        let mut app = if zoomed { big() } else { app() };
        window(&mut app, size, 1.0);
        let (x, y) = bounds(&mut app, Role::Button, label);
        // The root's transform takes the tree to device px: what the shell reads the pointer at.
        let tree = app.accessibility_tree();
        let root = &tree.nodes.iter().find(|(id, _)| id.0 == 0);
        let transform = root.and_then(|(_, n)| n.transform()).expect("a transform");
        assert_eq!(transform.as_coeffs()[0], scale, "{case}");
        if check_before {
            assert_ne!(app.data.location().route, route, "{case}");
        }

        click_at(&mut app, (x, y), 10);

        assert_eq!(app.data.location().route, route, "{case}");
    }
}

#[test]
fn no_text_overruns_its_box_in_a_window_far_under_the_smallest_size() {
    // The game page's tables (overview, builds and the others) too.
    let tabs = [
        "Overview",
        "Builds",
        "DLC",
        "Cloud saves",
        "Snapshots",
        "Linux setup",
        "Files",
    ];
    for size in [
        (200.0, 400.0),
        (200.0, 120.0),
        (160.0, 100.0),
        (100.0, 50.0),
    ] {
        let mut app = app();
        window(&mut app, size, 1.0);
        for (i, tab) in tabs.into_iter().enumerate() {
            let point = bounds(&mut app, Role::Tab, tab);
            click_at(&mut app, point, 10 + 10 * i as u64);
            window(&mut app, size, 1.0);
            let screen = app.shown.screen.as_ref().expect("a screen");
            for id in screen.tree.iter() {
                assert!(
                    super::inline::text_fits(screen, id),
                    "{size:?} {tab}: {:?} overruns",
                    screen.tree.key(id)
                );
            }
        }
    }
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

#[test]
fn the_desktop_s_preference_reaches_the_sources_and_only_a_change_asks_for_a_frame() {
    let desktop = Desktop::default();
    let mut app = app().with_desktop(desktop.clone());
    go_to_settings(&mut app, 10);
    assert_eq!(
        app_says(&mut app, "reduced_motion"),
        Some(Value::Bool(false))
    );
    frame(&mut app);
    assert!(!app.wake(), "nothing new");

    assert!(desktop.hear(Preference::ReducedMotion(true)));
    assert!(app.wake());
    frame(&mut app);

    assert_eq!(
        app_says(&mut app, "reduced_motion"),
        Some(Value::Bool(true))
    );
    let reduced = GuiFlag::ReducedMotion;
    assert_eq!(row_says(&app, reduced, "value"), Some(Value::Bool(true)));
    assert_eq!(
        row_says(&app, reduced, "source"),
        Some(Value::str("default"))
    );
    assert!(!app.wake(), "heard already");

    // The toggle now reads on, and turning it off wins over the desktop.
    press(&mut app, Role::Switch, "Reduced motion", 100);
    assert_eq!(
        app_says(&mut app, "reduced_motion"),
        Some(Value::Bool(false))
    );
    app.wake();
    assert_eq!(
        app_says(&mut app, "reduced_motion"),
        Some(Value::Bool(false))
    );
}

/// S15 today: nothing in the engine moves by itself, so with reduced motion on a window
/// that is left alone asks for no frame.
#[test]
fn a_window_left_alone_asks_for_no_frame_with_reduced_motion_on() {
    let mut app = app();
    app.set_flag(GuiFlag::ReducedMotion, &Value::Bool(true));
    assert_eq!(
        app_says(&mut app, "reduced_motion"),
        Some(Value::Bool(true))
    );
    // The plan the page's inline card asked for arrives with the first wake.
    frame(&mut app);
    app.wake();
    frame(&mut app);
    for ms in 0..3 {
        frame(&mut app);
        assert!(!app.wake() && !app.stale(), "frame {ms}");
    }
}

/// What `gui.mode` says, and where from.
fn mode_row(app: &App) -> (Option<Value>, Option<Value>) {
    (
        key_says(app, "gui.mode", "value"),
        key_says(app, "gui.mode", "source"),
    )
}

fn row(value: &str, source: &str) -> (Option<Value>, Option<Value>) {
    (Some(Value::str(value)), Some(Value::str(source)))
}

#[test]
fn the_settings_route_sets_the_mode_and_the_next_run_has_it() {
    let tmp = crate::skins::private_tmp();
    let mut app = kept_app(tmp.path());
    assert_eq!(mode_row(&app), row("system", "default"));
    assert_eq!(app.page.mode(), Mode::Dark, "Default lists dark first");

    press(&mut app, Role::Button, "Use the light mode", 100);

    assert_eq!(error(&app), None);
    assert_eq!(app.page.mode(), Mode::Light);
    assert_eq!(mode_row(&app), row("light", "file"));
    assert!(!app.wake() && !app.stale(), "one frame");
    let mut again = kept_app(tmp.path());
    assert_eq!(again.page.mode(), Mode::Light);

    press(&mut again, Role::Button, "Use the system mode", 100);
    assert_eq!(again.page.mode(), Mode::Dark);
    assert_eq!(mode_row(&again), row("system", "file"));
}

#[test]
fn a_mode_the_window_does_not_know_is_refused() {
    let mut app = app().with_prefs(Prefs::load(None));
    app.set_mode("mauve");
    frame(&mut app);

    let error = error(&app).expect("an error");
    assert!(error.contains("gui.mode takes system, dark or light"));
    assert_eq!(app.page.mode(), Mode::Dark);
}

#[test]
fn only_a_change_of_the_mode_drawn_asks_for_a_frame() {
    let desktop = Desktop::default();
    let mut app = app().with_desktop(desktop.clone());
    frame(&mut app);

    // Followed while nothing is chosen.
    assert!(desktop.hear(Preference::Mode(Some(Mode::Light))));
    assert!(app.wake());
    frame(&mut app);
    assert_eq!(app.page.mode(), Mode::Light);
    assert!(!app.wake() && !app.stale());

    // Nothing to redraw under a choice, whatever the desktop turns to.
    app.set_mode("light");
    frame(&mut app);
    for heard in [Some(Mode::Dark), None, Some(Mode::Light)] {
        assert!(desktop.hear(Preference::Mode(heard)));
        assert!(!app.wake(), "{heard:?}");
        assert_eq!(app.page.mode(), Mode::Light);
    }
}

#[test]
fn a_skin_without_the_mode_asked_for_is_drawn_in_its_own() {
    let (_tmp, skins) = installed();
    light(&skins);
    let mut app = app().with_skins(Some(skins), Some("paper"));
    app.set_mode("dark");
    frame(&mut app);

    assert_eq!(error(&app), None);
    assert_eq!(app.page.mode(), Mode::Light);
    // The choice stands for the next skin that has it.
    assert_eq!(key_says(&app, "gui.mode", "value"), None, "not read yet");
    go_to_settings(&mut app, 10);
    assert_eq!(mode_row(&app).0, Some(Value::str("dark")));
    app.set_skin("default");
    frame(&mut app);
    assert_eq!(app.page.mode(), Mode::Dark);
}

#[test]
fn a_change_of_mode_closes_a_menu_and_keeps_the_page() {
    let mut app = app().with_prefs(Prefs::load(None));
    super::menus::open(&mut app, Role::Button, "More", 10);
    assert!(app.shown.popup.is_some());
    let page = app.data.location().route.clone();

    app.set_mode("light");
    frame(&mut app);

    assert!(app.shown.popup.is_none());
    assert_eq!(app.data.location().route, page);
}

#[test]
fn the_palette_chooses_a_mode() {
    let mut app = app().with_prefs(Prefs::load(None));
    frame(&mut app);
    ctrl_k(&mut app, 10);
    app.input(Input::Text("appearance: li".to_owned()), at(20));
    frame(&mut app);
    super::tests::key(&mut app, Key::Enter, 30);

    assert_eq!(app.page.mode(), Mode::Light);
    assert!(app.shown.popup.is_none());
}

/// The question on screen and its heading, if it is an offer.
fn offered(app: &App) -> Option<(String, String)> {
    match app.data.modal()? {
        gogo_gui_model::Modal::Prompt {
            spec: gogo_gui_model::PromptSpec::Offer { title, label, .. },
            ..
        } => Some(((*title).to_owned(), label.clone())),
        _ => None,
    }
}

/// The dialog's control `label`, pressed well after it came up; the next frame drawn.
fn answer(app: &mut App, label: &str, ms: u64) {
    let point = bounds(app, Role::Button, label);
    click_at(app, point, ms);
    app.draw(SIZE);
    app.show(at(ms + 3));
}

/// Reporting play sessions is app-only (design 26 §4.9): the press on its switch goes
/// to the app's own call, never through the skin's action table, and turning it on is
/// asked first in the app's own dialog.
#[test]
fn the_reporting_switch_asks_before_it_turns_it_on() {
    let mut app = app();
    frame(&mut app);
    go_to_settings(&mut app, 10);
    press(&mut app, Role::Switch, "Report play sessions to GOG", 100);
    let (title, body) = offered(&app).expect("the app's question");
    assert_eq!(title, "Report play sessions to GOG?");
    assert!(
        body.contains("Sessions played while this was off are never sent"),
        "{body}"
    );
    assert!(
        app.data.backend().app_settings.is_empty(),
        "nothing written yet"
    );
    // Cancel is the default, and writes nothing.
    answer(&mut app, "Cancel", 1000);
    assert_eq!(offered(&app), None);
    assert!(app.data.backend().app_settings.is_empty());
    // Asked again, and turned on.
    press(&mut app, Role::Switch, "Report play sessions to GOG", 2000);
    answer(&mut app, "Turn on", 3000);
    assert_eq!(error(&app), None);
    assert_eq!(
        app.data.backend().app_settings,
        [("gameplay.report_sessions".to_owned(), true)]
    );
    assert!(app.data.backend().runs.is_empty(), "no action ran");
}

#[test]
fn the_reporting_switch_turns_it_off_when_it_is_on() {
    let mut app = app();
    let fixture = app
        .data
        .backend_mut()
        .fixture
        .as_mut()
        .expect("the fixture");
    let Some(Value::List(mut rows)) = fixture.var("settings").cloned() else {
        panic!("no settings")
    };
    for row in &mut rows {
        if let Value::Map(m) = row
            && m.get("key") == Some(&Value::str("gameplay.report_sessions"))
        {
            m.insert("value".into(), Value::Bool(true));
        }
    }
    fixture.set_var("settings", Value::List(rows));
    frame(&mut app);
    go_to_settings(&mut app, 10);
    press(&mut app, Role::Switch, "Report play sessions to GOG", 100);
    assert_eq!(error(&app), None);
    assert_eq!(
        app.data.backend().app_settings,
        [("gameplay.report_sessions".to_owned(), false)]
    );
}

/// A consent switch nobody can see is not armed: here it is below the window's edge.
#[test]
fn the_reporting_switch_out_of_sight_does_nothing() {
    let mut app = app();
    go_to_settings(&mut app, 10);
    app.draw((1280.0, 240.0));
    app.show(Duration::ZERO);
    let tree = app.accessibility_tree();
    let (id, _) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == Role::Switch && n.label() == Some("Report play sessions to GOG"))
        .expect("the switch, out of sight");
    let request = gogo_ui_shell::accesskit::ActionRequest {
        action: gogo_ui_shell::accesskit::Action::Click,
        target_tree: gogo_ui_shell::accesskit::TreeId::ROOT,
        target_node: *id,
        data: None,
    };
    app.accessibility_action(request, at(100));
    assert_eq!(offered(&app), None, "nothing asked");
    assert!(app.data.backend().app_settings.is_empty());
}
