//! The Instrument and Slab game pages at narrow widths (issue #922, as #879 on Default):
//! below about 900 px of pane they go to one column, cover and actions above the tabs, so
//! nothing on any tab sticks out of the pane and every control can be reached. With a long
//! title, with a transfer running or none, dark and light.

mod common;

use common::{game_scope, lay_in, page_in, sticking_out, unreadable};
use gogo_gui_testkit::{FixtureScope, GAME_ID, scenes};
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_layout::{Laid, Viewport};

const LONG_TITLE: &str = "The Elder Scrolls IV: Oblivion Game of the Year Edition Deluxe";

const SKINS: [gogo_skins::BuiltinSkin; 2] = [gogo_skins::INSTRUMENT, gogo_skins::SLAB];

const TABS: [&str; 7] = [
    "overview",
    "builds",
    "dlc",
    "saves",
    "snapshots",
    "setup",
    "files",
];

/// A window size, and whether its pane must be one column (`Some(true)`), two
/// (`Some(false)`), or is near where the page switches (about 900 px of pane), either as long as it is laid
/// out cleanly (`None`). The sizes around the switch give the main column its narrowest
/// two-column width.
fn viewports() -> [(&'static str, Viewport, Option<bool>); 11] {
    [
        ("640x800", Viewport::new(640.0, 800.0), Some(true)),
        ("700x600", Viewport::new(700.0, 600.0), Some(true)),
        (
            "big screen 1280x800",
            scenes::big_screen((1280.0, 800.0), 1.75),
            Some(true),
        ),
        ("760x600", Viewport::new(760.0, 600.0), None),
        ("800x600", Viewport::new(800.0, 600.0), None),
        ("840x600", Viewport::new(840.0, 600.0), None),
        ("880x600", Viewport::new(880.0, 600.0), None),
        ("920x600", Viewport::new(920.0, 600.0), None),
        ("960x600", Viewport::new(960.0, 600.0), None),
        ("1024x700", Viewport::new(1024.0, 700.0), Some(false)),
        ("1280x800", Viewport::new(1280.0, 800.0), Some(false)),
    ]
}

fn scope(long: bool, transfer: bool) -> FixtureScope {
    let mut scope = game_scope();
    if long {
        scope.set_in_call("game", GAME_ID, "title", Value::str(LONG_TITLE));
    }
    if !transfer {
        scope.set_field("queue.summary", "current", Value::Null);
    }
    scope
}

/// Text wider than its box anywhere on the page.
fn too_wide(bound: &Bound, laid: &Laid) -> Vec<String> {
    bound
        .tree
        .iter()
        .filter_map(|id| {
            let (t, r) = (laid.text(id)?, laid.rect(id)?);
            (t.width() > r.width() as f32 + 1.0).then(|| {
                format!(
                    "{}: text wider than its box",
                    bound.tree.key(id).unwrap_or("?")
                )
            })
        })
        .collect()
}

#[test]
fn every_tab_stays_inside_the_pane_at_every_width() {
    let mut failed = Vec::new();
    for skin in SKINS {
        for mode in [Mode::Dark, Mode::Light] {
            for long in [false, true] {
                for transfer in [true, false] {
                    let scope = scope(long, transfer);
                    for tab in TABS {
                        let bound = page_in(skin, mode, &scope, &[("tab", tab)]);
                        for (size, v, _) in viewports() {
                            let laid = lay_in(&bound, v);
                            let mut bad = sticking_out(&bound, &laid);
                            bad.extend(too_wide(&bound, &laid));
                            if !bad.is_empty() {
                                failed.push(format!(
                                    "{} {mode:?} {size} {tab} long={long} transfer={transfer}: {} nodes, first: {}",
                                    skin.name,
                                    bad.len(),
                                    bad[..bad.len().min(3)].join("; ")
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn a_narrow_pane_puts_the_cover_above_the_tabs_and_a_wide_one_beside_them() {
    for skin in SKINS {
        for mode in [Mode::Dark, Mode::Light] {
            let bound = page_in(skin, mode, &scope(true, true), &[]);
            let cover = bound.tree.by_name("cover").expect("the cover");
            let tabs = bound.tree.by_name("tabs").expect("the tabs");
            for (size, v, narrow) in viewports() {
                let laid = lay_in(&bound, v);
                let (c, t) = (
                    laid.rect(cover).expect("placed"),
                    laid.rect(tabs).expect("placed"),
                );
                let above = c.y1 <= t.y0 + 0.5;
                let beside = c.x1 <= t.x0 + 0.5 && c.y0 < t.y1;
                let ok = match narrow {
                    Some(true) => above,
                    Some(false) => beside,
                    None => above || beside,
                };
                assert!(
                    ok,
                    "{} {mode:?} {size}: the cover {c:?} and the tabs {t:?} are not laid out \
                     as {narrow:?} (one column, two, either)",
                    skin.name
                );
            }
        }
    }
}

#[test]
fn the_inline_plan_card_fits_and_reads_at_narrow_widths() {
    for skin in SKINS {
        for mode in [Mode::Dark, Mode::Light] {
            for (size, v, _) in viewports() {
                let (bound, card) =
                    scenes::plan_page(skin, mode, v).unwrap_or_else(|e| panic!("{e}"));
                let laid = lay_in(&bound, v);
                // The card alone: the table above it is the Updates page's own affair.
                let mut bad: Vec<_> = sticking_out(&bound, &laid)
                    .into_iter()
                    .filter(|line| line.starts_with(bound.tree.key(card).expect("a key")))
                    .collect();
                bad.extend(unreadable(&bound, &laid, card));
                assert!(
                    bad.is_empty(),
                    "{} {mode:?} {size}: {}",
                    skin.name,
                    bad[..bad.len().min(6)].join("; ")
                );
            }
        }
    }
}

/// The widest playtime under an hour, "59 min", fits the "Played" stat (Instrument's
/// fixed-width label row, Slab's tile) and the compact facts line, at every width.
#[test]
fn the_widest_short_playtime_fits_its_stat() {
    let mut scope = scope(false, true);
    scope.set_in_call("game", GAME_ID, "playtime", Value::Num(59.0 * 60.0));
    for (skin, stats) in [
        (gogo_skins::INSTRUMENT, "facts"),
        (gogo_skins::SLAB, "stats"),
    ] {
        for mode in [Mode::Dark, Mode::Light] {
            let bound = page_in(skin, mode, &scope, &[]);
            assert!(
                common::has_text(&bound, "59 min"),
                "{}: no \"59 min\" on the page",
                skin.name
            );
            let block = bound.tree.by_name(stats).expect("the stats");
            for (size, v, narrow) in viewports() {
                let laid = lay_in(&bound, v);
                let mut bad = sticking_out(&bound, &laid);
                bad.extend(too_wide(&bound, &laid));
                // The wide layout shows the stats; a one-column one has the facts line.
                if narrow == Some(false) {
                    bad.extend(unreadable(&bound, &laid, block));
                }
                assert!(bad.is_empty(), "{} {mode:?} {size}: {bad:?}", skin.name);
            }
        }
    }
}
