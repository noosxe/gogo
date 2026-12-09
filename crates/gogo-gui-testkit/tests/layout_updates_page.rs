//! The Updates page of the built-in skins (issues #1053, #1043): "Update all"
//! only with two or more updates, "All builds" and an "Actions" column, and a title that
//! never runs into the version beside it.

mod common;

use common::{buttons, has_text, page_at, with_update_state};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::expr::Scope as _;
use gogo_skin::{Bound, Mode, Value};
use gogo_skins::BuiltinSkin;
use gogo_ui_ir::{Kind, Role};
use gogo_ui_layout::Viewport;
use gogo_ui_layout::{Scroll, layout};
use gogo_ui_text::FontSet;

fn skins() -> [BuiltinSkin; 3] {
    let pick = |name: &str| {
        *gogo_skins::builtin()
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("no {name} skin"))
    };
    [pick("default"), pick("instrument"), pick("slab")]
}

fn updates(n: usize) -> FixtureScope {
    let mut scope = FixtureScope::new().on("updates", None);
    let Some(Value::List(hints)) = scope.var("updates").cloned() else {
        panic!("no updates")
    };
    let one = hints.first().cloned().expect("an update in the fixture");
    scope.set_var("updates", Value::List(vec![one; n]));
    scope
}

fn plans_apply_all(b: &Bound) -> bool {
    b.plans.iter().any(|p| {
        p.action
            .and_then(|a| b.actions.get(a))
            .is_some_and(|c| c.spec.name == "updates.apply_all")
    })
}

/// With one update the page has no "Update all"; the row's own "Update" is the app's
/// `game.update`, which opens the plan and asks (S5, S7). Two have "Update all" too.
#[test]
fn one_update_has_no_update_all_and_two_have_it() {
    for skin in skins() {
        let at = |n| page_at(skin, Mode::Light, &updates(n), Viewport::new(1280.0, 800.0));
        let one = at(1);
        assert!(buttons(&one, "Update all").is_empty(), "{}", skin.name);
        let row = buttons(&one, "Update ");
        assert_eq!(row.len(), 1, "{}: {row:?}", skin.name);
        assert_eq!(row[0].1, "game.update");
        assert_eq!(row[0].2, [GAME_ID]);
        // The inline plan card stays: it shows only once the app has a plan.
        assert!(plans_apply_all(&one), "{}", skin.name);

        let two = at(2);
        let all = buttons(&two, "Update all");
        assert_eq!(all.len(), 1, "{}: {all:?}", skin.name);
        assert_eq!(all[0].1, "updates.apply_all");
        assert!(plans_apply_all(&two), "{}", skin.name);
        let builds = buttons(&two, "All builds");
        if skin.name == "default" {
            // Default leaves "All builds" off on purpose: the row's title is the way to the
            // game page, where its builds are. The title key's name holds the title.
            assert!(
                builds.is_empty() && buttons(&one, "All builds").is_empty(),
                "{builds:?}"
            );
            let Some(Value::List(hints)) = updates(2).var("updates").cloned() else {
                panic!("no updates")
            };
            let Value::Map(hint) = &hints[0] else {
                panic!("not a record")
            };
            let Some(Value::Map(game)) = hint.get("game") else {
                panic!("no game")
            };
            let title = game["title"].display();
            assert!(!title.is_empty());
            let titles = buttons(&two, &title);
            assert_eq!(titles.len(), 2, "{titles:?}");
            assert!(titles.iter().all(|t| t.1 == "nav.go"), "{titles:?}");
            assert!(
                titles
                    .iter()
                    .all(|t| t.2.join(" ") == format!("game {GAME_ID}")),
                "{titles:?}"
            );
        } else {
            assert_eq!(builds.len(), 2, "{}: {builds:?}", skin.name);
            assert!(builds.iter().all(|b| b.1 == "nav.go"), "{builds:?}");
            assert!(
                builds
                    .iter()
                    .all(|b| b.2.join(" ").contains(&format!("game {GAME_ID}"))),
                "{builds:?}"
            );
        }
        assert!(buttons(&two, "Builds of").is_empty());
        // The last column has a header.
        assert!(has_text(&one, "Actions"), "{}", skin.name);
    }
}

/// Window widths from the smallest to the largest, with the skins' own breakpoints
/// (the sidebar skin's top bar at 800, the table's compact rule) in between.
const WIDTHS: [f32; 7] = [640.0, 720.0, 800.0, 880.0, 960.0, 1100.0, 1280.0];

/// The widths at which each skin's `updates.kdl` brings a column back (`when` on a `col`),
/// and where default's sidebar replaces its top bar. The title's 160 px floor is exact
/// there, so each one is tried a pixel either side.
fn thresholds(skin: &str) -> &'static [f32] {
    match skin {
        "default" => &[660.0, 760.0, 800.0, 884.0, 984.0],
        "instrument" => &[631.0, 721.0, 821.0],
        "slab" => &[636.0, 736.0, 836.0],
        other => panic!("no thresholds for {other}"),
    }
}

/// Every window width in steps of 40, where the table's columns come and go.
fn every_width() -> impl Iterator<Item = f32> {
    (0..=16).map(|i| 640.0 + 40.0 * i as f32)
}

/// The least the title shows of a long title, in logical px.
const TITLE_MIN: f64 = 160.0;

/// The one update, as a worst case row: a long or short title, a long version and a
/// "Removes DLC" badge beside the two keys.
fn worst_row(title: &str, state: &str) -> FixtureScope {
    let mut scope = updates(1);
    let Some(Value::List(hints)) = scope.var("updates").cloned() else {
        panic!("no updates")
    };
    let Value::Map(mut hint) = hints[0].clone() else {
        panic!("not a record")
    };
    let Some(Value::Map(mut game)) = hint.get("game").cloned() else {
        panic!("no game")
    };
    game.insert("title".to_owned(), Value::str(title));
    hint.insert("game".to_owned(), Value::Map(game));
    hint.insert("from".to_owned(), Value::str("12.34.56.78"));
    hint.insert("to".to_owned(), Value::str("87.65.43.21"));
    hint.insert("removes_dlc".to_owned(), Value::Bool(true));
    scope.set_var("updates", Value::List(vec![Value::Map(hint)]));
    with_update_state(&scope, state)
}

/// The title keeps room to be told apart at every width, in both modes and all skins, and
/// the row's keys and badge stay inside the Actions column and the window. Rows have a
/// fixed height, so the table drops columns (the skins' `when` on a `col`) rather than
/// wrap; the Installed one goes in a compact window, below 800 px wide or 500 px high
/// (`let compact` in each skin's `updates.kdl`).
fn sweep(skin: BuiltinSkin, state: &str) {
    // A stopped update's key reads "Continue update" or "Finish update", longer than "Update":
    // the same rows at the usual widths and the thresholds, in the light mode.
    let full = state == "none";
    let long = "A Very Long Game Title That Keeps Going On And On Forever";
    let mut fonts = FontSet::bundled();
    let mut report = String::new();
    let mut fails: Vec<String> = Vec::new();
    macro_rules! ok {
        ($c:expr, $($m:tt)+) => {
            if $c {
            } else {
                fails.push(format!($($m)+));
            }
        };
    }
    {
        for mode in [Mode::Light, Mode::Dark] {
            // Both modes at the usual sizes; the light one at every width in between.
            let sizes: Vec<(f32, f32)> = if mode == Mode::Light {
                if full {
                    every_width().collect()
                } else {
                    WIDTHS.to_vec()
                }
                .into_iter()
                .chain(
                    thresholds(skin.name)
                        .iter()
                        .flat_map(|t| [t - 1.0, *t, t + 1.0]),
                )
                // 640 is the smallest window the app opens.
                .filter(|w| *w >= 640.0)
                .map(|w| (w, 600.0))
                .collect()
            } else if full {
                WIDTHS.iter().map(|&w| (w, 600.0)).collect()
            } else {
                Vec::new()
            };
            for (w, h) in sizes.into_iter().chain(
                [(640.0, 400.0)]
                    .into_iter()
                    .filter(|_| mode == Mode::Light || full),
            ) {
                // A short title only at the usual sizes; the long one is the hard case.
                let usual = WIDTHS.contains(&w) || h < 500.0;
                for title in ["Example Quest", long]
                    .into_iter()
                    .skip(usize::from(!usual))
                {
                    let scope = worst_row(title, state);
                    let viewport = Viewport::new(w, h);
                    let b = page_at(skin, mode, &scope, viewport);
                    let laid = layout(&b.tree, &mut fonts, viewport, &Scroll::none())
                        .unwrap_or_else(|e| panic!("{e}"));
                    let texts = |word: &str| -> Vec<_> {
                        b.tree
                            .iter()
                            .filter(|&id| {
                                matches!(&b.tree.get(id).map(|n| &n.kind),
                                    Some(Kind::Text { text, .. }) if text.eq_ignore_ascii_case(word))
                            })
                            .filter_map(|id| laid.rect(id))
                            .collect()
                    };
                    let what = format!("{} {mode:?} {w}x{h} {title:.8}", skin.name);
                    let one = |word: &str| {
                        let r = texts(word);
                        assert_eq!(r.len(), 1, "{what}: `{word}` {r:?}");
                        r[0]
                    };
                    let (game, actions) = (one("GAME"), one("ACTIONS"));
                    // The title is the first text under the header, at the column's start.
                    let (title_id, shown) = b
                        .tree
                        .iter()
                        .filter_map(|id| match &b.tree.get(id)?.kind {
                            Kind::Text { text, .. } => Some((id, text.clone())),
                            _ => None,
                        })
                        .find(|(id, _)| {
                            laid.rect(*id).is_some_and(|r| {
                                (game.x0..game.x0 + 16.0).contains(&r.x0) && r.y0 > game.y1
                            })
                        })
                        .unwrap_or_else(|| panic!("{what}: no title"));
                    let t = laid.rect(title_id).expect("a placed title");
                    let installed = !texts("12.34.56.78").is_empty();
                    let download = !texts("DOWNLOAD").is_empty();
                    report += &format!(
                        "{what}: title {:.0} px `{shown}`, installed {installed}, download {download}\n",
                        t.x1 - t.x0
                    );
                    if title == long {
                        ok!(t.x1 - t.x0 >= TITLE_MIN, "{what}: title {t:?} `{shown}`");
                    } else {
                        ok!(
                            shown == title && t.x1 - t.x0 >= 90.0,
                            "{what}: a short title is cut: `{shown}` {t:?}"
                        );
                    }
                    // The title ends before the next cell starts (the badge, when every column is dropped).
                    let next = [
                        texts("12.34.56.78"),
                        texts("87.65.43.21"),
                        texts("Removes DLC"),
                    ]
                    .into_iter()
                    .find_map(|r| r.first().copied())
                    .expect("a cell after the title");
                    ok!(t.x1 <= next.x0 + 0.5, "{what}: {t:?} vs {next:?}");
                    // The version is not cut into the cell after it, where both show.
                    if let (Some(from), Some(to)) =
                        (texts("12.34.56.78").first(), texts("87.65.43.21").first())
                    {
                        ok!(from.x1 <= to.x0 + 0.5, "{what}: {from:?} vs {to:?}");
                    }
                    // The badge and both keys sit inside the Actions column and the window.
                    let keys: Vec<_> = b
                        .tree
                        .iter()
                        .filter(|&id| {
                            b.tree.get(id).is_some_and(|n| {
                                n.a11y.role == Role::Button
                                    && n.a11y.name.as_deref().is_some_and(|n| {
                                        n.starts_with("Update ")
                                            || n.starts_with("Continue update")
                                            || n.starts_with("Finish update")
                                            || n.starts_with("All builds of")
                                    })
                            })
                        })
                        .filter_map(|id| laid.rect(id))
                        .collect();
                    // Default's row has Update and its title is the way on; the others add "All builds".
                    let expected = if skin.name == "default" { 1 } else { 2 };
                    assert_eq!(keys.len(), expected, "{what}: the row's keys {keys:?}");
                    let mut inside = keys;
                    // A stopped update has no badge: its plan card says what goes.
                    if full {
                        inside.push(one("Removes DLC"));
                    } else {
                        assert!(texts("Removes DLC").is_empty(), "{what}: a badge");
                    }
                    for r in inside {
                        ok!(
                            r.x0 >= actions.x0 - 0.5
                                && r.x1 <= actions.x1 + 0.5
                                && r.x1 <= f64::from(w),
                            "{what}: {r:?} outside Actions {actions:?} or the window"
                        );
                    }
                }
            }
        }
    }
    if std::env::var("GOGO_REPORT").is_ok() {
        eprintln!("{report}");
    }
    fails.sort();
    fails.dedup();
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

// One test per skin, so the runner lays them out side by side.
macro_rules! sweeps {
    ($($test:ident: $skin:literal $state:literal,)+) => {$(
        #[test]
        fn $test() {
            sweep(skins().into_iter().find(|s| s.name == $skin).expect("a built-in skin"), $state);
        }
    )+};
}

sweeps! {
    the_default_title_keeps_room_and_the_row_stays_inside_its_column: "default" "none",
    the_instrument_title_keeps_room_and_the_row_stays_inside_its_column: "instrument" "none",
    the_slab_title_keeps_room_and_the_row_stays_inside_its_column: "slab" "none",
    the_default_row_of_a_stopped_download_fits: "default" "download_stopped",
    the_instrument_row_of_a_stopped_download_fits: "instrument" "download_stopped",
    the_slab_row_of_a_stopped_download_fits: "slab" "download_stopped",
    the_default_row_of_a_half_laid_update_fits: "default" "half_laid",
    the_instrument_row_of_a_half_laid_update_fits: "instrument" "half_laid",
    the_slab_row_of_a_half_laid_update_fits: "slab" "half_laid",
}
