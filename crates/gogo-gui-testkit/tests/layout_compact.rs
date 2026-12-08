//! Small windows and big screen (issues #881, #975): each built-in skin's navigation
//! becomes a short top bar with a More menu, the library shows its first games' titles and
//! the game page its actions on the first screen, and the Slab library header keeps its
//! buttons on screen.

use gogo_gui_testkit::scenes::{LibraryFrame, big_screen, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::{Mode, Value};
use gogo_ui_ir::{NodeId, Role};
use gogo_ui_layout::Viewport;

/// Each skin with how high its compact bar may be.
const SKINS: [(gogo_skins::BuiltinSkin, f64); 3] = [
    (gogo_skins::DEFAULT, 52.0),
    (gogo_skins::INSTRUMENT, 102.0),
    (gogo_skins::SLAB, 100.0),
];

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

/// The nodes with `role` that are called `name`.
fn named(f: &LibraryFrame, role: Role, name: &str) -> Vec<NodeId> {
    f.tree
        .iter()
        .filter(|&id| {
            f.tree
                .get(id)
                .is_some_and(|n| n.a11y.role == role && n.a11y.name.as_deref() == Some(name))
        })
        .collect()
}

fn menu(f: &LibraryFrame) -> (String, Option<bool>) {
    let id = f.tree.by_name("nav-more").expect("the More menu");
    let node = f.tree.get(id).expect("a node");
    (node.a11y.name.clone().expect("a name"), node.a11y.selected)
}

#[test]
fn each_compact_bar_is_short_and_inside_the_window() {
    for ((skin, height), (size, viewport)) in SKINS
        .into_iter()
        .flat_map(|skin| small().map(|size| (skin, size)))
    {
        for route in ROUTES {
            for rate_limit in [false, true] {
                let what = format!("{} {size} {route} rate_limit={rate_limit}", skin.name);
                let f = frame(skin, &scope_on(route, rate_limit), viewport);
                let bar = f.tree.by_name("nav").expect("the navigation");
                let r = f.laid.rect(bar).expect("placed");
                assert!(r.height() <= height, "{what}: {} px high", r.height());
                let right = f64::from(viewport.width - viewport.safe_x);
                let below = f.tree.iter().filter(|&id| {
                    std::iter::successors(f.tree.parent(id), |&i| f.tree.parent(i))
                        .any(|i| i == bar)
                });
                for kid in below {
                    let k = f.laid.rect(kid).expect("placed");
                    assert!(
                        k.x1 <= right + 0.5,
                        "{what}: {} ends at {}",
                        f.tree.key(kid).unwrap_or("?"),
                        k.x1
                    );
                }
                assert!(f.tree.by_name("search").is_some(), "{what}: no Search");
                assert!(f.tree.by_name("keys").is_none(), "{what}: a bottom bar");
            }
        }
    }
}

#[test]
fn the_rate_limit_marker_is_there_only_while_a_limit_is_set() {
    let viewport = Viewport::new(640.0, 400.0);
    for ((skin, _), rate_limit) in SKINS.into_iter().flat_map(|s| [(s, false), (s, true)]) {
        let f = frame(skin, &scope_on("library", rate_limit), viewport);
        let marker = f.tree.by_name("header-rate-limit").is_some();
        assert_eq!(marker, rate_limit, "{}", skin.name);
    }
}

#[test]
fn the_more_menu_says_what_it_holds_and_which_of_it_is_on_screen() {
    let viewport = Viewport::new(640.0, 400.0);
    // What is seen on the button, the count beside it, what is read, and `on=`.
    let at = |skin, scope: &FixtureScope| {
        let f = frame(skin, scope, viewport);
        let button = f.tree.by_name("nav-more").expect("the More menu");
        let count = f.tree.by_name("more-count").map(|id| text_of(&f, id));
        let (name, on) = menu(&f);
        // Instrument and Slab set their keys in capitals.
        let shown = text_of(&f, button).to_lowercase();
        (shown, count, name, on)
    };
    let says = |seen: &str, count: Option<&str>, read: &str, on| {
        (
            seen.to_lowercase(),
            count.map(str::to_owned),
            read.to_owned(),
            Some(on),
        )
    };
    for (skin, _) in SKINS {
        // The fixture's Doctor has one game with warnings.
        assert_eq!(
            at(skin, &scope_on("library", false)),
            says(
                "More (1)",
                None,
                "More pages, Doctor warnings in 1 game",
                false
            )
        );
        assert_eq!(
            at(skin, &scope_on("settings", false)),
            says(
                "Settings",
                Some("1"),
                "Settings, more pages, Doctor warnings in 1 game",
                true
            )
        );
        let mut quiet = scope_on("library", false);
        quiet.set_var("doctor.all", Value::List(Vec::new()));
        assert_eq!(
            at(skin, &quiet),
            says(
                "More",
                None,
                "More pages: Cloud saves, Installed apps, Runtimes, Doctor, Settings",
                false
            )
        );
    }
}

#[test]
fn each_skin_turns_compact_under_800_by_500() {
    for (w, h, compact) in [
        (800.0, 500.0, false),
        (799.0, 500.0, true),
        (800.0, 499.0, true),
        (960.0, 600.0, false),
    ] {
        for (skin, _) in SKINS {
            let f = frame(skin, &scope_on("library", false), Viewport::new(w, h));
            let more = f.tree.by_name("nav-more").is_some();
            assert_eq!(more, compact, "{} {w}x{h}", skin.name);
        }
    }
}

#[test]
fn the_compact_readouts_keep_what_there_is_room_for() {
    let viewport = Viewport::new(640.0, 400.0);
    let scope = scope_on("library", false);
    let f = frame(gogo_skins::INSTRUMENT, &scope, viewport);
    let readout = f.tree.by_name("transfer").expect("the readout");
    assert_eq!(
        f.tree.children(readout).len(),
        2,
        "the name and the percent"
    );

    let f = frame(gogo_skins::SLAB, &scope, viewport);
    let chip = f.tree.by_name("transfer").expect("the chip");
    let percent = text_of(&f, chip);
    assert!(percent.ends_with('%'), "{percent}");
    let name = f.tree.get(chip).expect("a node").a11y.name.clone();
    let name = name.expect("a name");
    assert!(
        name.starts_with("Downloading ") && name.ends_with(&format!(", {percent}")),
        "{name}"
    );
    let mut idle = scope;
    idle.set_field("queue.summary", "current", Value::Null);
    let f = frame(gogo_skins::SLAB, &idle, viewport);
    assert!(f.tree.by_name("transfer").is_none());
}

#[test]
fn slab_page_titles_are_smaller_in_a_small_window() {
    for (route, title) in [("library", "LIBRARY"), ("settings", "SETTINGS")] {
        for (viewport, size) in [
            (Viewport::new(640.0, 400.0), 36.0),
            (Viewport::new(960.0, 600.0), 64.0),
        ] {
            let f = frame(gogo_skins::SLAB, &scope_on(route, false), viewport);
            // The largest of the texts that read so: a nav key says the same.
            let found = f
                .tree
                .iter()
                .filter_map(|id| match &f.tree.get(id)?.kind {
                    gogo_ui_ir::Kind::Text { text, style } if text == title => Some(style.size),
                    _ => None,
                })
                .reduce(f32::max);
            assert_eq!(found, Some(size), "{route}");
        }
    }
}

#[test]
fn the_slab_library_header_keeps_search_and_refresh_on_screen() {
    for (size, viewport) in small() {
        let f = frame(gogo_skins::SLAB, &scope_on("library", false), viewport);
        let main = f.tree.by_name("main").expect("the route's container");
        let pane = f.laid.content(main).expect("placed");
        for name in ["Search the library", "Refresh the library"] {
            let found = named(&f, Role::Button, name);
            assert_eq!(found.len(), 1, "{size}: {name}");
            let r = f.laid.rect(found[0]).expect("placed");
            assert!(
                r.x0 >= pane.x0 - 0.5 && r.x1 <= pane.x1 + 0.5,
                "{size}: {name} at {}..{}, the pane is {}..{}",
                r.x0,
                r.x1,
                pane.x0,
                pane.x1
            );
        }
    }
}

/// Where the first screen ends.
fn fold(viewport: Viewport) -> f64 {
    f64::from(viewport.height - viewport.safe_y)
}

/// The node is wholly on the first screen, left to right and top to bottom.
fn on_screen(f: &LibraryFrame, id: NodeId, viewport: Viewport, what: &str) {
    let r = f.laid.rect(id).expect("placed");
    let right = f64::from(viewport.width - viewport.safe_x);
    assert!(
        r.width() > 0.0 && r.x1 <= right + 0.5 && r.y1 <= fold(viewport) + 0.5,
        "{what}: {:.0},{:.0}..{:.0},{:.0} in {right:.0}x{:.0}",
        r.x0,
        r.y0,
        r.x1,
        r.y1,
        fold(viewport)
    );
}

/// The side column the skin's wide `route` has and its compact one leaves out. Default
/// has none.
fn side_column(skin: gogo_skins::BuiltinSkin, route: &str) -> Option<&'static str> {
    match (skin.name, route) {
        (n, "library") if n == gogo_skins::INSTRUMENT.name => Some("panel"),
        (n, "library") if n == gogo_skins::SLAB.name => Some("now"),
        (n, "game") if n != gogo_skins::DEFAULT.name => Some("side"),
        _ => None,
    }
}

#[test]
fn a_wide_window_has_the_side_columns() {
    for (skin, _) in SKINS {
        for route in ["library", "game"] {
            if let Some(side) = side_column(skin, route) {
                let f = frame(skin, &scope_on(route, false), Viewport::new(960.0, 600.0));
                assert!(f.tree.by_name(side).is_some(), "{} {route}", skin.name);
            }
        }
    }
}

#[test]
fn the_first_screen_of_the_library_has_the_first_games_titles() {
    for ((skin, _), (size, viewport)) in SKINS.into_iter().flat_map(|s| small().map(|v| (s, v))) {
        let what = format!("{} {size}", skin.name);
        let f = frame(skin, &scope_on("library", false), viewport);
        if let Some(side) = side_column(skin, "library") {
            assert!(f.tree.by_name(side).is_none(), "{what}: the side column");
        }
        for title in ["Example Quest", "Sample Racer"] {
            // The first node that draws it in the grid: a readout in the header says one too.
            let grid = f.tree.by_name("grid").expect("the grid");
            let text = f
                .tree
                .iter()
                .find(|&id| {
                    std::iter::successors(f.tree.parent(id), |&i| f.tree.parent(i))
                        .any(|i| i == grid)
                        && matches!(&f.tree.get(id).expect("a node").kind,
                            gogo_ui_ir::Kind::Text { text, .. } if text == title)
                })
                .unwrap_or_else(|| panic!("{what}: no {title}"));
            on_screen(&f, text, viewport, &format!("{what}: {title}"));
        }
    }
}

#[test]
fn the_first_screen_of_a_game_has_its_primary_action() {
    for ((skin, _), (size, viewport)) in SKINS.into_iter().flat_map(|s| small().map(|v| (s, v))) {
        for installed in [true, false] {
            let what = format!("{} {size} installed={installed}", skin.name);
            let mut scope = scope_on("game", false);
            if !installed {
                scope.set_in_call("game", GAME_ID, "status", Value::str("not_installed"));
            }
            let f = frame(skin, &scope, viewport);
            let primary = if installed { "play" } else { "install" };
            let id = f
                .tree
                .by_name(primary)
                .unwrap_or_else(|| panic!("{what}: no {primary}"));
            on_screen(&f, id, viewport, &what);
            if let Some(side) = side_column(skin, "game") {
                assert!(f.tree.by_name(side).is_none(), "{what}: the cover column");
            }
        }
    }
}

#[test]
fn each_control_of_both_layouts_has_an_id_of_its_own() {
    let library = [
        "view-grid",
        "view-list",
        "library-search",
        "library-refresh",
    ];
    let game = ["install", "play", "verify", "files", "more", "tabs"];
    for ((skin, _), viewport) in SKINS
        .into_iter()
        .flat_map(|s| [Viewport::new(640.0, 400.0), Viewport::new(960.0, 600.0)].map(|v| (s, v)))
    {
        for (route, ids) in [("library", &library[..]), ("game", &game[..])] {
            let mut scope = scope_on(route, false);
            if route == "game" {
                scope.set_in_call("game", GAME_ID, "status", Value::str("not_installed"));
            }
            let f = frame(skin, &scope, viewport);
            for &name in ids {
                let found = f
                    .tree
                    .iter()
                    .filter(|&id| {
                        f.tree
                            .get(id)
                            .is_some_and(|n| n.name.as_deref() == Some(name))
                    })
                    .count();
                assert_eq!(found, 1, "{} {} {route}: {name}", skin.name, viewport.width);
            }
        }
    }
}
