//! The window over each of the fixture's states (`--fixture-state`).

use gogo_gui_model::fixture::FixtureState;

use super::tests::frame;
use super::*;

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
