//! Small windows and big screen (issue #881): the default skin's sidebar becomes a
//! one-row top bar with a More menu.

use gogo_gui_testkit::scenes::{LibraryFrame, big_screen, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::{Mode, Value};
use gogo_ui_layout::Viewport;

const ROUTES: [&str; 7] = [
    "library", "game", "settings", "saves", "apps", "runtimes", "doctor",
];

fn small() -> [(&'static str, Viewport); 2] {
    [
        ("640x400", Viewport::new(640.0, 400.0)),
        ("big screen 1280x800", big_screen((1280.0, 800.0), 1.75)),
    ]
}

/// The text drawn inside the node.
fn text_of(f: &LibraryFrame, top: gogo_ui_ir::NodeId) -> String {
    f.tree
        .iter()
        .filter(|&id| std::iter::successors(Some(id), |&i| f.tree.parent(i)).any(|i| i == top))
        .filter_map(|id| match &f.tree.get(id)?.kind {
            gogo_ui_ir::Kind::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn scope_on(route: &str, rate_limit: bool) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    if rate_limit {
        scope.set_field("queue.summary", "rate_limit", Value::Num(5e6));
    }
    scope
}

fn frame(skin: gogo_skins::BuiltinSkin, scope: &FixtureScope, viewport: Viewport) -> LibraryFrame {
    settled_page(skin, Mode::Light, scope, viewport).unwrap_or_else(|e| panic!("{e}"))
}

fn menu(f: &LibraryFrame) -> (String, Option<bool>) {
    let id = f.tree.by_name("nav-more").expect("the More menu");
    let node = f.tree.get(id).expect("a node");
    (node.a11y.name.clone().expect("a name"), node.a11y.selected)
}

#[test]
fn the_default_top_bar_is_one_row_inside_the_window() {
    for (size, viewport) in small() {
        for route in ROUTES {
            for rate_limit in [false, true] {
                let what = format!("{size} {route} rate_limit={rate_limit}");
                let f = frame(
                    gogo_skins::default(),
                    &scope_on(route, rate_limit),
                    viewport,
                );
                let bar = f.tree.by_name("nav").expect("the navigation");
                let r = f.laid.rect(bar).expect("placed");
                assert!(r.height() <= 52.0, "{what}: {} px high", r.height());
                let right = f64::from(viewport.width - viewport.safe_x);
                for &kid in f.tree.children(bar) {
                    let k = f.laid.rect(kid).expect("placed");
                    assert!(
                        k.x1 <= right + 0.5,
                        "{what}: {} ends at {}",
                        f.tree.key(kid).unwrap_or("?"),
                        k.x1
                    );
                }
                assert!(f.tree.by_name("search").is_some(), "{what}: no Search");
            }
        }
    }
}

#[test]
fn the_rate_limit_marker_is_there_only_while_a_limit_is_set() {
    let viewport = Viewport::new(640.0, 400.0);
    for rate_limit in [false, true] {
        let f = frame(
            gogo_skins::default(),
            &scope_on("library", rate_limit),
            viewport,
        );
        let marker = f.tree.by_name("rate-limit").is_some();
        assert_eq!(marker, rate_limit);
    }
}

#[test]
fn the_more_menu_says_what_it_holds_and_which_of_it_is_on_screen() {
    let viewport = Viewport::new(640.0, 400.0);
    // What is seen on the button, the count beside it, what is read, and `on=`.
    let at = |scope: &FixtureScope| {
        let f = frame(gogo_skins::default(), scope, viewport);
        let button = f.tree.by_name("nav-more").expect("the More menu");
        let count = f.tree.by_name("more-count").map(|id| text_of(&f, id));
        let (name, on) = menu(&f);
        (text_of(&f, button), count, name, on)
    };
    let says = |seen: &str, count: Option<&str>, read: &str, on| {
        (
            seen.to_owned(),
            count.map(str::to_owned),
            read.to_owned(),
            Some(on),
        )
    };
    // The fixture's Doctor has one game with warnings.
    assert_eq!(
        at(&scope_on("library", false)),
        says("More (1)", None, "More pages, Doctor has 1", false)
    );
    assert_eq!(
        at(&scope_on("settings", false)),
        says(
            "Settings",
            Some("1"),
            "Settings, more pages, Doctor has 1",
            true
        )
    );
    let mut quiet = scope_on("library", false);
    quiet.set_var("doctor.all", Value::List(Vec::new()));
    assert_eq!(
        at(&quiet),
        says(
            "More",
            None,
            "More pages: Cloud saves, Installed apps, Runtimes, Doctor, Settings",
            false
        )
    );
}

#[test]
fn the_default_sidebar_gives_way_under_800_by_500() {
    for (w, h, compact) in [
        (800.0, 500.0, false),
        (799.0, 500.0, true),
        (800.0, 499.0, true),
        (960.0, 600.0, false),
    ] {
        let f = frame(
            gogo_skins::default(),
            &scope_on("library", false),
            Viewport::new(w, h),
        );
        assert_eq!(f.tree.by_name("nav-more").is_some(), compact, "{w}x{h}");
    }
}
