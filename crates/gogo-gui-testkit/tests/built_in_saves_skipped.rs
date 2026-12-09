//! Save locations that can't be synced (issue #1040): the Cloud saves page and the game
//! page's Cloud saves tab name each one with its reason, three at most and then how many
//! more, under "Can't sync" in words (S18). In a small window each stays one line.

mod common;

use common::{has_text, lay, page_at, page_in};
use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::expr::Scope as _;
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::{Kind, Role};
use gogo_ui_layout::Viewport;

/// `n` made-up skipped locations, each with a reason of its own.
fn skipped(n: usize, reason: &str) -> Vec<(String, String)> {
    (0..n)
        .map(|i| (format!("location-{i}"), format!("{reason} {i}")))
        .collect()
}

/// `scope` with the fixture game's `game.saves.skipped` set to `locations`, and every
/// other game on the Cloud saves page with none.
fn with_skipped(mut scope: FixtureScope, locations: &[(String, String)]) -> FixtureScope {
    let Some(Value::List(installed)) = scope.var("apps").cloned() else {
        panic!("no installed apps")
    };
    for app in &installed {
        let id = match app {
            Value::Map(a) => match a.get("game") {
                Some(Value::Map(g)) => g.get("id").cloned(),
                _ => None,
            },
            _ => None,
        };
        let Some(Value::Str(id)) = id else {
            panic!("an installed game without an id: {app:?}")
        };
        scope.set_in_call("game.saves", &id, "skipped", Value::List(Vec::new()));
    }
    let list = locations
        .iter()
        .map(|(name, reason)| {
            Value::Map(
                [
                    ("name".to_owned(), Value::str(name)),
                    ("reason".to_owned(), Value::str(reason)),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    scope.set_in_call("game.saves", GAME_ID, "skipped", Value::List(list));
    let saves = scope.call("game.saves", &[&Value::str(GAME_ID)]);
    assert!(
        matches!(&saves, Some(Ok(Value::Map(m))) if m.contains_key("skipped")),
        "the fixture game has a saves answer: {saves:?}"
    );
    scope
}

/// The two places, bound for a window of `viewport`.
fn surfaces(
    skin: gogo_skins::BuiltinSkin,
    mode: Mode,
    locations: &[(String, String)],
    viewport: Viewport,
) -> [(&'static str, Bound); 2] {
    let saves = with_skipped(FixtureScope::new().on("saves", None), locations);
    let mut game = FixtureScope::new().on("game", Some(GAME_ID));
    game.set_area(viewport);
    let game = with_skipped(game, locations);
    [
        ("saves page", page_at(skin, mode, &saves, viewport)),
        ("game tab", page_in(skin, mode, &game, &[("tab", "saves")])),
    ]
}

/// The text nodes equal to `text`, each with the name of the nearest named group around
/// it: what a screen reader says it belongs to.
fn texts<'a>(b: &'a Bound, text: &str) -> Vec<(gogo_ui_ir::NodeId, Option<&'a str>)> {
    b.tree
        .iter()
        .filter_map(|id| {
            let node = b.tree.get(id)?;
            match &node.kind {
                Kind::Text { text: t, .. } if &**t == text => {
                    let group = std::iter::successors(b.tree.parent(id), |&i| b.tree.parent(i))
                        .filter_map(|i| b.tree.get(i))
                        .find(|n| n.a11y.role == Role::Group)
                        .and_then(|n| n.a11y.name.as_deref());
                    Some((id, group))
                }
                _ => None,
            }
        })
        .collect()
}

#[test]
fn each_skipped_location_is_named_with_its_reason_three_at_most() {
    let wide = Viewport::new(1280.0, 800.0);
    for skin in gogo_skins::builtin() {
        for mode in [Mode::Light, Mode::Dark] {
            for (place, b) in surfaces(*skin, mode, &[], wide) {
                assert!(
                    !has_text(&b, "Can't sync"),
                    "{} {mode:?} {place}: nothing skipped, nothing said",
                    skin.name
                );
            }
            for n in [1, 3, 5] {
                let all = skipped(n, "Some reason");
                for (place, b) in surfaces(*skin, mode, &all, wide) {
                    let what = format!("{} {mode:?} {place} {n}", skin.name);
                    // In words, not by the badge's colour alone.
                    assert!(has_text(&b, "Can't sync"), "{what}");
                    for (i, (name, reason)) in all.iter().enumerate() {
                        let shown = format!("{name}: {reason}");
                        let found = texts(&b, &shown);
                        if i < 3 {
                            assert_eq!(found.len(), 1, "{what}: {shown}");
                            assert_eq!(found[0].1, Some("Can't sync"), "{what}: its group");
                        } else {
                            assert!(found.is_empty(), "{what}: {shown} past three");
                        }
                    }
                    let more = format!("and {} more", n.saturating_sub(3));
                    assert_eq!(has_text(&b, &more), n > 3, "{what}: {more}");
                    let count = format!("{n} save location{}", if n == 1 { "" } else { "s" });
                    assert!(has_text(&b, &count), "{what}: {count}");
                }
            }
        }
    }
}

/// In the smallest window, light and dark, three long reasons are each cut on their
/// one line, never wrapped, and the count of the rest stays one line too.
#[test]
fn long_reasons_stay_on_one_line_in_a_small_window() {
    let small = Viewport::new(640.0, 400.0);
    let long = "A reason long enough that it cannot fit on one line of a small window, \
                however the skin lays the card out";
    let all = skipped(5, long);
    for skin in gogo_skins::builtin() {
        for mode in [Mode::Light, Mode::Dark] {
            for (place, b) in surfaces(*skin, mode, &all, small) {
                let what = format!("{} {mode:?} {place}", skin.name);
                let laid = lay(&b, 640.0, 400.0);
                let one = |text: &str| {
                    let [(id, _)] = texts(&b, text)[..] else {
                        panic!("{what}: one `{text}`");
                    };
                    let Some(t) = laid.text(id) else {
                        panic!("{what}: `{text}` laid out");
                    };
                    (t.size().1, t.is_truncated())
                };
                let (line, _) = one("5 save locations");
                for (name, reason) in &all[..3] {
                    let (h, cut) = one(&format!("{name}: {reason}"));
                    assert!(cut, "{what}: {name}'s reason is cut");
                    assert!(h <= line + 0.5, "{what}: {name} one line, {h} vs {line}");
                }
                let (h, _) = one("and 2 more");
                assert!(h <= line + 0.5, "{what}: the rest one line, {h} vs {line}");
            }
        }
    }
}
