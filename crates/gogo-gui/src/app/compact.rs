//! Small windows: what `app.width` and `app.height` say, and keyboard focus across the
//! size where a skin changes its layout.

use gogo_gui_model::{GuiFlag, SourceKey};
use gogo_skin::expr::Scope as _;
use gogo_ui_interact::{Key, Modifiers};

use super::choosing::go_to_settings;
use super::tests::{app, at, click};
use super::*;

/// A frame as the shell asks for it, presented.
fn window(app: &mut App, (w, h): (f32, f32)) {
    app.frame(w, h, 1.0);
    app.show(Duration::ZERO);
}

/// `app.width` and `app.height` as the sources have them.
pub(super) fn area(app: &mut App) -> (f64, f64) {
    app.data
        .watch(SourceKey::new("app", &[]).into_iter().collect());
    let scope = app.data.scope();
    let Some(Value::Map(fields)) = scope.var("app") else {
        panic!("no app source");
    };
    match (fields.get("width"), fields.get("height")) {
        (Some(&Value::Num(w)), Some(&Value::Num(h))) => (w, h),
        other => panic!("{other:?}"),
    }
}

/// The skin's id of the focused control.
fn focused(app: &App) -> Option<&str> {
    let screen = app.shown.screen.as_ref()?;
    let node = screen.tree.by_key(&app.interaction.focus()?.key)?;
    screen.tree.get(node)?.name.as_deref()
}

fn tab(app: &mut App, ms: u64) {
    let mods = Modifiers::default();
    let down = Input::KeyDown {
        key: Key::Tab,
        mods,
        repeat: false,
    };
    app.input(down, at(ms));
    app.input(Input::KeyUp { key: Key::Tab }, at(ms + 1));
}

#[test]
fn the_page_size_follows_the_window_zoom_and_safe_area_only() {
    for (size, big, says) in [
        ((1280.0, 800.0), false, (1280.0, 800.0)),
        ((960.0, 600.0), false, (960.0, 600.0)),
        // Whole px.
        ((799.6, 499.4), false, (800.0, 499.0)),
        // A window under the smallest is scaled down to fit it: 640x400 in one
        // dimension at least, and never under it.
        ((500.0, 300.0), false, (667.0, 400.0)),
        ((320.0, 200.0), false, (640.0, 400.0)),
        ((200.0, 400.0), false, (640.0, 1280.0)),
        ((500.0, 300.0), true, (667.0, 400.0)),
        // 1280x800 less 5% at each edge, zoomed 1.75 times.
        ((1280.0, 800.0), true, (658.0, 411.0)),
        ((1920.0, 1080.0), true, (987.0, 555.0)),
    ] {
        let mut app = app();
        if big {
            app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
        }
        window(&mut app, size);
        assert_eq!(area(&mut app), says, "{size:?} big={big}");
        // The same window binds the same values, whatever the layout they led to.
        window(&mut app, size);
        assert_eq!(area(&mut app), says, "{size:?} big={big}, bound again");
    }
}

const SKINS: [&str; 3] = ["default", "instrument", "slab"];

/// The app drawing the built-in skin called `name`.
fn skinned(name: &str) -> App {
    let mut app = app();
    app.set_skin(name);
    app
}

#[test]
fn focus_stays_on_a_control_both_layouts_have() {
    const WIDE: (f32, f32) = (960.0, 600.0);
    const COMPACT: (f32, f32) = (640.0, 400.0);
    for (name, from, to) in [
        ("search", WIDE, COMPACT),
        ("search", COMPACT, WIDE),
        ("nav-library", WIDE, COMPACT),
        ("nav-queue", COMPACT, WIDE),
        ("nav-updates", WIDE, COMPACT),
        ("nav-updates", COMPACT, WIDE),
        ("account", WIDE, COMPACT),
        ("account", COMPACT, WIDE),
    ] {
        for skin in SKINS {
            let mut app = skinned(skin);
            window(&mut app, from);
            for press in 0..40 {
                if focused(&app) == Some(name) {
                    break;
                }
                tab(&mut app, 10 * press);
                window(&mut app, from);
            }
            assert_eq!(focused(&app), Some(name), "{skin}: reached at {from:?}");

            window(&mut app, to);

            assert_eq!(focused(&app), Some(name), "{skin}: {from:?} to {to:?}");
        }
    }
}

/// The focused control's tree key and accessible name.
fn focus_of(app: &App) -> Option<(String, String)> {
    let screen = app.shown.screen.as_ref()?;
    let target = app.interaction.focus()?;
    let node = screen.tree.get(screen.tree.by_key(&target.key)?)?;
    Some((target.key.to_string(), node.a11y.name.clone()?))
}

const SIZES: [(f32, f32); 2] = [(960.0, 600.0), (640.0, 400.0)];

#[test]
fn focus_stays_on_a_page_control_that_has_no_id() {
    for [from, to] in [SIZES, [SIZES[1], SIZES[0]]] {
        for (page, name) in [("settings", "Reduced motion"), ("game", "Overview")] {
            let mut app = app();
            if page == "settings" {
                go_to_settings(&mut app, 10);
            }
            window(&mut app, from);
            for press in 0..60 {
                if focus_of(&app).is_some_and(|(_, n)| n == name) {
                    break;
                }
                tab(&mut app, 100 + 10 * press);
                window(&mut app, from);
            }
            let before = focus_of(&app).expect("focus");
            assert_eq!(before.1, name, "reached at {from:?}");
            assert_eq!(focused(&app), None, "{name} has no id to go by");

            window(&mut app, to);

            assert_eq!(focus_of(&app), Some(before), "{from:?} to {to:?}");
        }
    }
}

/// How far the page is scrolled.
fn scrolled(app: &App) -> f64 {
    let screen = app.shown.screen.as_ref().expect("a screen");
    let main = screen.tree.by_name("main").expect("the route's container");
    screen.laid.scroll_box(main).expect("a scroll box").offset
}

#[test]
fn the_page_stays_scrolled_across_the_threshold() {
    for [from, to] in [SIZES, [SIZES[1], SIZES[0]]] {
        for skin in SKINS {
            let mut app = skinned(skin);
            click(&mut app, "nav-library", 1_000);
            window(&mut app, from);
            let (x, y) = (500.0, 300.0);
            app.input(Input::Wheel { x, y, dy: 150.0 }, at(2_000));
            window(&mut app, from);
            assert_eq!(scrolled(&app), 150.0, "{skin} {from:?}");

            window(&mut app, to);
            assert_eq!(scrolled(&app), 150.0, "{skin} {from:?} to {to:?}");
        }
    }
}

#[test]
fn focus_reaches_a_control_outside_a_cropped_window_and_nothing_pans() {
    // Under 160x100 the frame is cropped (design 25 section 9): a control outside the
    // window takes focus, and the view stays where it is. This pins that limit.
    let size = (100.0, 50.0);
    let mut app = app();
    window(&mut app, size);
    let before = scrolled(&app);
    let mut outside = None;
    for press in 0..60 {
        tab(&mut app, 100 + 10 * press);
        window(&mut app, size);
        let Some(rect) = focus_rect(&app) else {
            continue;
        };
        let zoom = f64::from(LEAST_ZOOM);
        if rect.x0 >= f64::from(size.0) / zoom || rect.y0 >= f64::from(size.1) / zoom {
            outside = Some(rect);
            break;
        }
    }
    assert!(
        outside.is_some(),
        "focus reaches a control outside the window"
    );
    assert_eq!(scrolled(&app), before, "nothing pans");
}

/// The focused control's box in the page's logical px.
fn focus_rect(app: &App) -> Option<gogo_ui_layout::Rect> {
    let screen = app.shown.screen.as_ref()?;
    let node = screen.tree.by_key(&app.interaction.focus()?.key)?;
    screen.laid.rect(node)
}
