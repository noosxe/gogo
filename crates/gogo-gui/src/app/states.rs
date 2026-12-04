//! The window over each of the fixture's states (`--fixture-state`).

use gogo_gui_model::fixture::FixtureState;

use gogo_ui_shell::accesskit::Role;

use super::tests::{bounds, click_at, frame};
use super::*;
use crate::dialog;

/// The window in `state`, after the frames it takes to settle.
pub(super) fn in_state(state: FixtureState) -> App {
    let data = Data::fixture_in(|| {}, None, Some(state)).expect("fixture data");
    let mut app = App::new(None, data).expect("the built-in skin");
    app.pending.scale = 1.0;
    for _ in 0..3 {
        frame(&mut app);
    }
    app
}

fn heard(app: &mut App) -> String {
    format!("{:?}", app.accessibility_tree())
}

#[test]
fn every_state_opens_on_its_route() {
    for state in gogo_gui_model::fixture::STATES {
        let app = in_state(state);
        assert_eq!(app.data.location().route, state.route(), "{state:?}");
    }
}

#[test]
fn loading_waits_for_ever() {
    let mut app = in_state(FixtureState::Loading);
    for _ in 0..3 {
        frame(&mut app);
    }
    assert!(app.shown.panel.is_some());
    let said = heard(&mut app);
    assert!(said.contains("Loading…"), "{said}");
    assert!(app.problems.is_empty());
}

#[test]
fn error_says_what_failed_in_the_engines_words() {
    let app = in_state(FixtureState::Error);
    assert!(app.shown.panel.is_none(), "the screen itself draws");
    let said = app.dump();
    assert!(said.contains("The library could not be read"), "{said}");
    assert!(
        said.contains("Check the connection and try again."),
        "{said}"
    );
}

fn press(app: &mut App, label: &str, ms: u64) {
    let point = bounds(app, Role::Button, label);
    click_at(app, point, ms);
    frame(app);
}

fn ran(app: &App) -> Vec<&'static str> {
    let runs = &app.data.backend().runs;
    runs.iter().map(|r| r.call.name()).collect()
}

fn on_error(app: &App) -> bool {
    matches!(app.data.modal(), Some(Modal::Error { .. }))
}

#[test]
fn the_library_error_offers_try_again_which_reads_it_again() {
    let mut app = in_state(FixtureState::Error);
    assert!(on_error(&app));
    let focus = app.interaction.focus().map(|t| t.key.clone());
    assert_eq!(focus.as_deref(), Some(dialog::RETRY));
    bounds(&mut app, Role::Button, "Close");
    press(&mut app, "Try again", 1000);
    assert!(!on_error(&app), "closed");
    assert_eq!(ran(&app), ["library.refresh"]);
}

#[test]
fn after_close_the_library_says_its_read_failed() {
    let mut app = in_state(FixtureState::Error);
    press(&mut app, "Close", 1000);
    assert!(!on_error(&app), "closed");
    assert!(ran(&app).is_empty(), "Close runs nothing");
    let said = heard(&mut app);
    assert!(
        said.contains("The library could not be read. Try again."),
        "{said}"
    );
    assert!(!said.contains("No games yet"), "{said}");
    press(&mut app, "Try again", 2000);
    assert_eq!(ran(&app), ["library.refresh"]);
}

#[test]
fn signed_out_shows_the_sign_in_page() {
    let app = in_state(FixtureState::SignedOut);
    let said = app.dump();
    assert!(said.contains("Sign in to GOG"), "{said}");
    assert!(!said.contains("player-one"), "{said}");
}

#[test]
fn empty_and_long_draw_without_a_panel_or_dialog() {
    for state in [FixtureState::Empty, FixtureState::Long] {
        let app = in_state(state);
        assert!(app.shown.panel.is_none(), "{state:?}");
        assert!(app.shown.dialog.is_none(), "{state:?}");
        assert!(app.problems.is_empty(), "{state:?}");
    }
    let said = in_state(FixtureState::Long).dump();
    assert!(said.contains("an unusually long fictional text"), "{said}");
}

/// The states the window draws itself, loading and error, as goldens beside the
/// testkit's (`GOGO_BLESS=1` writes them).
#[test]
fn the_windows_own_states_match_their_goldens() {
    use gogo_gui_testkit::golden::{self, GOLDEN_TOLERANCE};

    let goldens =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../gogo-gui-testkit/tests/goldens");
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/golden");
    let mut failures = Vec::new();
    for (name, state) in [
        ("default-state-loading@1x", FixtureState::Loading),
        ("default-state-error@1x", FixtureState::Error),
    ] {
        let mut app = in_state(state);
        app.draw((960.0, 600.0));
        app.show(Duration::ZERO);
        let image = gogo_render_cpu::CpuRenderer::new()
            .render_to_rgba(&app.list, &app.data.images(), 1.0)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Err(e) = golden::check(&goldens, &out, name, &image, &GOLDEN_TOLERANCE) {
            failures.push(e.to_string());
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
