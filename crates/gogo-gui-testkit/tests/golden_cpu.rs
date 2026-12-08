//! Golden images of the test scenes on vello_cpu at 1x and 2x (design 28 §7, 08 §7). One
//! set of goldens serves every platform. Bless a deliberate change with `GOGO_BLESS=1`.

use std::path::Path;

use gogo_gui_testkit::golden::{self, GOLDEN_TOLERANCE};
use gogo_gui_testkit::scenes::{self, Scene};
use gogo_render_cpu::CpuRenderer;

fn check(scene: Scene) {
    check_at(scene, &[1, 2]);
}

/// Some pages are kept at 1x only, to keep the goldens small.
fn check_at(scene: Scene, scales: &[u8]) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens");
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden");
    let mut renderer = CpuRenderer::new();
    let mut failures = Vec::new();
    for &scale in scales {
        let name = format!("{}@{scale}x", scene.name);
        let image = renderer
            .render_to_rgba(&scene.list, &scene.images, f64::from(scale))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        match golden::check(&dir, &out, &name, &image, &GOLDEN_TOLERANCE) {
            Ok(diff) => println!("{name}: {diff}"),
            Err(e) => failures.push(e.to_string()),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_effects_sheet_matches() {
    check(scenes::effects_sheet().unwrap_or_else(|e| panic!("{e}")));
}

#[test]
fn the_default_game_route_matches() {
    check(scenes::default_route("default-game", "game").unwrap_or_else(|e| panic!("{e}")));
}

#[test]
fn the_default_shell_route_matches() {
    check(scenes::default_route("default-shell", "shell").unwrap_or_else(|e| panic!("{e}")));
}

#[test]
fn the_default_library_matches() {
    check(
        scenes::library_scene("default-library", 200, "grid", 0.0)
            .unwrap_or_else(|e| panic!("{e}")),
    );
}

#[test]
fn the_default_library_scrolled_matches() {
    check(
        scenes::library_scene("default-library-scrolled", 200, "grid", 5000.0)
            .unwrap_or_else(|e| panic!("{e}")),
    );
}

#[test]
fn the_default_light_shell_route_matches() {
    check_at(
        scenes::default_light_shell().unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

// Instrument's grain makes its images large, so only its shell is kept at 2x.
#[test]
fn the_instrument_game_route_matches() {
    check_at(
        scenes::instrument_game().unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn the_instrument_shell_route_matches() {
    check(
        scenes::built_in_route(gogo_skins::INSTRUMENT, "instrument-shell", "shell")
            .unwrap_or_else(|e| panic!("{e}")),
    );
}

#[test]
fn the_instrument_dark_shell_route_matches() {
    check_at(
        scenes::instrument_dark_shell().unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn the_instrument_library_matches() {
    check_at(
        scenes::built_in_library(gogo_skins::INSTRUMENT, "instrument-library", 200)
            .unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn the_instrument_queue_matches() {
    check_at(
        scenes::built_in_page(gogo_skins::INSTRUMENT, "instrument-queue", "queue")
            .unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn the_slab_game_route_matches() {
    check(
        scenes::built_in_route(gogo_skins::SLAB, "slab-game", "game")
            .unwrap_or_else(|e| panic!("{e}")),
    );
}

#[test]
fn the_slab_shell_route_matches() {
    check(
        scenes::built_in_route(gogo_skins::SLAB, "slab-shell", "shell")
            .unwrap_or_else(|e| panic!("{e}")),
    );
}

#[test]
fn the_slab_dark_shell_route_matches() {
    check_at(
        scenes::slab_dark_shell().unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn the_slab_dark_game_route_matches() {
    check_at(
        scenes::slab_dark_game().unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn the_slab_library_matches() {
    check_at(
        scenes::built_in_library(gogo_skins::SLAB, "slab-library", 200)
            .unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn the_slab_queue_matches() {
    check_at(
        scenes::built_in_page(gogo_skins::SLAB, "slab-queue", "queue")
            .unwrap_or_else(|e| panic!("{e}")),
        &[1],
    );
}

#[test]
fn a_second_frame_of_one_renderer_is_the_same_as_the_first() {
    let scene = scenes::effects_sheet().unwrap_or_else(|e| panic!("{e}"));
    let mut renderer = CpuRenderer::new();
    let mut draw = || {
        renderer
            .render_to_rgba(&scene.list, &scene.images, 1.0)
            .unwrap_or_else(|e| panic!("{e}"))
    };
    assert_eq!(draw(), draw());
}

#[test]
fn every_built_in_skins_env_table_matches_in_both_modes() {
    use gogo_skin::Mode;
    for (skin, mode, name) in [
        (gogo_skins::default(), Mode::Dark, "default-env-table"),
        (
            gogo_skins::default(),
            Mode::Light,
            "default-light-env-table",
        ),
        (gogo_skins::INSTRUMENT, Mode::Light, "instrument-env-table"),
        (
            gogo_skins::INSTRUMENT,
            Mode::Dark,
            "instrument-dark-env-table",
        ),
        (gogo_skins::SLAB, Mode::Light, "slab-env-table"),
        (gogo_skins::SLAB, Mode::Dark, "slab-dark-env-table"),
    ] {
        check_at(
            scenes::env_table(skin, name, mode).unwrap_or_else(|e| panic!("{e}")),
            &[1],
        );
    }
}

#[test]
fn every_built_in_skins_inline_plan_card_matches() {
    use gogo_skin::Mode;
    for (skin, name) in [
        (gogo_skins::default(), "default-plan-card"),
        (gogo_skins::INSTRUMENT, "instrument-plan-card"),
        (gogo_skins::SLAB, "slab-plan-card"),
    ] {
        check_at(
            scenes::plan_card(skin, name, Mode::Dark).unwrap_or_else(|e| panic!("{e}")),
            &[1],
        );
    }
}

#[test]
fn the_default_game_overview_matches_at_narrow_widths() {
    use gogo_skin::Mode;
    for (mode, mode_name) in [(Mode::Dark, "dark"), (Mode::Light, "light")] {
        for (width, name) in [
            (1280.0, "1280"),
            (960.0, "960"),
            (700.0, "700"),
            (640.0, "640"),
        ] {
            let name: &'static str =
                Box::leak(format!("default-{mode_name}-overview-{name}").into_boxed_str());
            let scene = scenes::game_page(gogo_skins::default(), name, mode, (width, 800.0));
            check_at(scene.unwrap_or_else(|e| panic!("{e}")), &[1]);
        }
    }
}

#[test]
fn the_default_inline_plan_card_matches_at_narrow_widths() {
    use gogo_skin::Mode;
    for (mode, mode_name) in [(Mode::Dark, "dark"), (Mode::Light, "light")] {
        for width in [700.0, 640.0] {
            let name: &'static str =
                Box::leak(format!("default-{mode_name}-plan-{width:.0}").into_boxed_str());
            let scene =
                scenes::updates_page_with_plan(gogo_skins::default(), name, mode, (width, 1400.0));
            check_at(scene.unwrap_or_else(|e| panic!("{e}")), &[1]);
        }
    }
}

#[test]
fn the_instrument_and_slab_top_bars_match_in_big_screen() {
    use gogo_skin::Mode;
    for (skin, skin_name) in [
        (gogo_skins::INSTRUMENT, "instrument"),
        (gogo_skins::SLAB, "slab"),
    ] {
        for (mode, mode_name) in [(Mode::Dark, "dark"), (Mode::Light, "light")] {
            let name: &'static str =
                Box::leak(format!("{skin_name}-{mode_name}-big-screen-bar").into_boxed_str());
            let scene = scenes::big_screen_game_page(skin, name, mode);
            check_at(scene.unwrap_or_else(|e| panic!("{e}")), &[1]);
        }
    }
}

#[test]
fn the_default_pages_match_in_big_screen() {
    use gogo_skin::Mode;
    // Light, as the review saw it; the library also at 2x, as at output scale 2.
    for (route, scales) in [
        ("game", &[1][..]),
        ("library", &[1, 2][..]),
        ("settings", &[1][..]),
    ] {
        let name: &'static str =
            Box::leak(format!("default-light-big-screen-{route}").into_boxed_str());
        let scene = scenes::big_screen_page(gogo_skins::default(), name, Mode::Light, route);
        check_at(scene.unwrap_or_else(|e| panic!("{e}")), scales);
    }
}

/// The fixture's states the skin draws (`--fixture-state`), on the Default skin. The
/// window's own, loading and error, are the app's goldens.
#[test]
fn the_default_fixture_states_match() {
    use gogo_gui_model::fixture::FixtureState;
    for (name, state, route) in [
        ("default-state-empty", FixtureState::Empty, None),
        (
            "default-state-empty-queue",
            FixtureState::Empty,
            Some("queue"),
        ),
        ("default-state-signed-out", FixtureState::SignedOut, None),
        ("default-state-long", FixtureState::Long, None),
        (
            "default-state-long-queue",
            FixtureState::Long,
            Some("queue"),
        ),
    ] {
        check_at(
            scenes::default_state(name, state, route).unwrap_or_else(|e| panic!("{e}")),
            &[1],
        );
    }
}
