//! The top bars of the Instrument and Slab skins at the sizes the window gets, big screen
//! included (issues #880 and #921): nothing in the bar overlaps, sticks out of it or is
//! cut, with a transfer running and with none. A long game or user name is cut with an
//! ellipsis inside its box, never drawn over the figures beside it. In the compact bars
//! Slab's readout is the percent alone.

mod common;

use common::{game_scope, lay_in, page_at};
use gogo_gui_testkit::FixtureScope;
use gogo_skin::expr::Scope;
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::NodeId;
use gogo_ui_layout::{Laid, Viewport};

/// Big screen (`gui.big_screen`) in a window: zoomed by `zoom` inside a 5 % safe area, in
/// the zoomed frame's logical px.
fn big_screen(window: (f32, f32), zoom: f32) -> Viewport {
    Viewport::new(window.0 / zoom, window.1 / zoom)
        .with_safe_area(window.0 * 0.05 / zoom, window.1 * 0.05 / zoom)
}

/// The viewports to check: big screen at the review's window and at the smallest one that
/// still zooms (1.35), the normal window and the smallest one.
fn viewports() -> [(&'static str, Viewport); 4] {
    [
        ("big screen 1280x800", big_screen((1280.0, 800.0), 1.75)),
        ("big screen 960x600", big_screen((960.0, 600.0), 1.35)),
        ("1280x800", Viewport::new(1280.0, 800.0)),
        ("640x400", Viewport::new(640.0, 400.0)),
    ]
}

/// What the transfer readout shows.
#[derive(Clone, Copy, PartialEq)]
enum Transfer {
    Running,
    LongTitle,
    None,
}

const LONG_TITLE: &str = "The Elder Scrolls IV: Oblivion Game of the Year Edition Deluxe";
const LONG_USER: &str = "player-one-with-a-very-long-account-name-that-keeps-on-going-on";

fn scope_of(transfer: Transfer) -> FixtureScope {
    let mut scope = game_scope();
    match transfer {
        Transfer::Running => {}
        Transfer::None => scope.set_field("queue.summary", "current", Value::Null),
        Transfer::LongTitle => {
            let Some(Value::Map(summary)) = scope.var("queue.summary") else {
                panic!("no queue summary")
            };
            let Some(Value::Map(mut job)) = summary.get("current").cloned() else {
                panic!("no current job")
            };
            let Some(Value::Map(mut game)) = job.get("game").cloned() else {
                panic!("no game")
            };
            game.insert("title".to_owned(), Value::str(LONG_TITLE));
            job.insert("game".to_owned(), Value::Map(game));
            scope.set_field("queue.summary", "current", Value::Map(job));
        }
    }
    scope
}

/// The texts of the bar that may be cut with an ellipsis: the game name in the transfer
/// readout and the user name on the account button.
fn names(bound: &Bound, laid: &Laid) -> Vec<NodeId> {
    let mut out = Vec::new();
    if let Some(t) = bound.tree.by_name("transfer") {
        out.push(bound.tree.children(t)[0]);
    }
    if let Some(a) = bound.tree.by_name("account") {
        out.extend(bound.tree.children(a).iter().copied().filter(|&k| {
            laid.text(k)
                .is_some_and(|t| t.text().to_lowercase().starts_with(&LONG_USER[..10]))
        }));
    }
    out
}

/// Whether the skin's readout is the percent without a name at this size.
fn percent_only(skin: gogo_skins::BuiltinSkin, viewport: Viewport) -> bool {
    let (w, h) = (
        viewport.width - 2.0 * viewport.safe_x,
        viewport.height - 2.0 * viewport.safe_y,
    );
    skin.name == "slab" && (w.round() < 800.0 || h.round() < 500.0)
}

/// What is wrong with the bar: boxes of siblings that overlap, nodes past the bar's
/// content box, text wider than its box, and text that is cut, except a long name.
fn problems(bound: &Bound, laid: &Laid, transfer: Transfer) -> Vec<String> {
    let key = |id: NodeId| bound.tree.key(id).unwrap_or("?").to_owned();
    let nav = bound.tree.by_name("nav").expect("the bar");
    let content = laid.get(nav).expect("placed").content;
    // A long name is cut with an ellipsis; everything else is shown whole.
    let cut = if transfer == Transfer::LongTitle {
        names(bound, laid)
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    let mut nodes = vec![nav];
    while let Some(id) = nodes.pop() {
        let kids = bound.tree.children(id);
        nodes.extend_from_slice(kids);
        let rect = laid.rect(id).expect("placed");
        if id != nav
            && rect.width() > 0.0
            && (rect.x1 > content.x1 + 0.5 || rect.x0 < content.x0 - 0.5)
        {
            out.push(format!(
                "{}: {:.0}..{:.0} is past the bar",
                key(id),
                rect.x0,
                rect.x1
            ));
        }
        if let Some(text) = laid.text(id) {
            if text.is_truncated() && !cut.contains(&id) {
                out.push(format!("{}: text is cut", key(id)));
            }
            if text.width() > rect.width() as f32 + 1.0 {
                out.push(format!(
                    "{}: text {:.0} wide in a {:.0} box",
                    key(id),
                    text.width(),
                    rect.width()
                ));
            }
        }
        for &kid in kids {
            let r = laid.rect(kid).expect("placed");
            if r.width() > 0.0 && (r.x1 > rect.x1 + 0.5 || r.x0 < rect.x0 - 0.5) {
                out.push(format!("{} sticks out of {}", key(kid), key(id)));
            }
        }
        for (i, &a) in kids.iter().enumerate() {
            for &b in &kids[i + 1..] {
                let (ra, rb) = (laid.rect(a).expect("placed"), laid.rect(b).expect("placed"));
                let (dx, dy) = (
                    ra.x1.min(rb.x1) - ra.x0.max(rb.x0),
                    ra.y1.min(rb.y1) - ra.y0.max(rb.y0),
                );
                if dx > 0.5 && dy > 0.5 {
                    out.push(format!("{} overlaps {}", key(a), key(b)));
                }
            }
        }
    }
    out
}

fn check(transfer: Transfer) {
    let mut failed = Vec::new();
    for skin in [gogo_skins::INSTRUMENT, gogo_skins::SLAB] {
        for mode in [Mode::Dark, Mode::Light] {
            let mut scope = scope_of(transfer);
            if transfer == Transfer::LongTitle {
                scope.set_field("account", "username", Value::str(LONG_USER));
            }
            for (size, viewport) in viewports() {
                let bound = page_at(skin, mode, &scope, viewport);
                let bad = problems(&bound, &lay_in(&bound, viewport), transfer);
                if !bad.is_empty() {
                    let first = bad[..bad.len().min(4)].join("; ");
                    failed.push(format!("{} {mode:?} {size}: {first}", skin.name));
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn the_top_bars_do_not_overlap_in_big_screen_with_a_transfer_running() {
    check(Transfer::Running);
}

#[test]
fn the_top_bars_do_not_overlap_in_big_screen_with_no_transfer() {
    check(Transfer::None);
}

#[test]
fn a_long_game_name_is_cut_and_the_rest_of_the_readout_stays_in_the_bar() {
    check(Transfer::LongTitle);
}

#[test]
fn a_long_game_name_is_whole_or_ends_in_an_ellipsis_before_the_figures() {
    for skin in [gogo_skins::INSTRUMENT, gogo_skins::SLAB] {
        for mode in [Mode::Dark, Mode::Light] {
            for (size, viewport) in viewports() {
                if percent_only(skin, viewport) {
                    continue;
                }
                let bound = page_at(skin, mode, &scope_of(Transfer::LongTitle), viewport);
                let pill = bound.tree.by_name("transfer").expect("the readout");
                let kids = bound.tree.children(pill);
                let laid = lay_in(&bound, viewport);
                let title = laid.text(kids[0]).expect("the name");
                // Whole where there is room, else cut with an ellipsis.
                let whole = !title.is_truncated() && title.text() == LONG_TITLE;
                assert!(
                    whole || title.is_truncated() && title.text().ends_with('…'),
                    "{} {mode:?} {size}: {:?}",
                    skin.name,
                    title.text()
                );
                let r = laid.rect(kids[0]).expect("placed");
                let ends = r.x0 + f64::from(title.width());
                for &figure in &kids[1..] {
                    let f = laid.rect(figure).expect("placed");
                    let shown = laid.text(figure).is_some_and(|t| !t.text().is_empty());
                    assert!(
                        !shown || f.width() == 0.0 || ends <= f.x0 + 0.5,
                        "{} {mode:?} {size}: the name ends at {ends:.0}, a figure starts at {:.0}",
                        skin.name,
                        f.x0
                    );
                }
            }
        }
    }
}

#[test]
fn the_transfer_readout_keeps_its_game_name_in_big_screen() {
    let viewport = big_screen((1280.0, 800.0), 1.75);
    let bound = page_at(gogo_skins::INSTRUMENT, Mode::Dark, &game_scope(), viewport);
    let laid = lay_in(&bound, viewport);
    let pill = bound.tree.by_name("transfer").expect("the readout");
    let title = bound.tree.children(pill)[0];
    let r = laid.rect(title).expect("placed");
    assert!(r.width() >= 60.0, "the name is {:.0} px wide", r.width());
}

/// The bar and what sits in it, as boxes: a transfer starting or ending must not move any.
fn places(bound: &Bound, laid: &Laid) -> Vec<(String, [f64; 4])> {
    let nav = bound.tree.by_name("nav").expect("the bar");
    let mut nodes = vec![nav];
    nodes.extend(["search", "account"].map(|n| bound.tree.by_name(n).expect(n)));
    nodes.push(bound.tree.children(nav)[1]);
    nodes
        .into_iter()
        .map(|id| {
            let r = laid.rect(id).expect("placed");
            (
                bound.tree.key(id).unwrap_or("?").to_owned(),
                [r.x0, r.y0, r.x1, r.y1],
            )
        })
        .collect()
}

#[test]
fn the_bar_does_not_move_when_a_transfer_starts_or_ends() {
    for skin in [gogo_skins::INSTRUMENT, gogo_skins::SLAB] {
        for transfer in [Transfer::Running, Transfer::LongTitle] {
            for (size, viewport) in viewports() {
                let idle = page_at(skin, Mode::Dark, &scope_of(Transfer::None), viewport);
                let busy = page_at(skin, Mode::Dark, &scope_of(transfer), viewport);
                assert_eq!(
                    places(&idle, &lay_in(&idle, viewport)),
                    places(&busy, &lay_in(&busy, viewport)),
                    "{} {size}",
                    skin.name
                );
            }
        }
    }
}
