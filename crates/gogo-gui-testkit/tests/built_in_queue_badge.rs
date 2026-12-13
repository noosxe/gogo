//! The shell's Queue badge (issue #1025): every built-in skin shows how many jobs are
//! unfinished, waiting and paused ones included, not only how many run.

mod common;

use common::page_at;
use gogo_gui_testkit::FixtureScope;
use gogo_skin::{Bound, Mode, Value};
use gogo_ui_ir::{Kind, Role};
use gogo_ui_layout::Viewport;

/// The texts drawn inside the Queue button.
fn in_the_queue_button(b: &Bound) -> Vec<String> {
    b.tree
        .iter()
        .filter_map(|id| match &b.tree.get(id)?.kind {
            Kind::Text { text, .. } => {
                std::iter::successors(b.tree.parent(id), |&i| b.tree.parent(i))
                    .filter_map(|i| b.tree.get(i))
                    .any(|n| n.a11y.role == Role::Button && n.a11y.name.as_deref() == Some("Queue"))
                    .then(|| text.to_string())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn the_queue_badge_counts_the_unfinished_jobs() {
    for size in [Viewport::new(1280.0, 800.0), Viewport::new(640.0, 400.0)] {
        for skin in gogo_skins::builtin() {
            for mode in [Mode::Light, Mode::Dark] {
                let mut scope = FixtureScope::new().on("library", None);
                // Nothing runs; what waits or is paused still shows.
                scope.set_field("queue.summary", "active", Value::Num(0.0));
                scope.set_field("queue.summary", "current", Value::Null);
                scope.set_field("queue.summary", "unfinished", Value::Num(7.0));
                let b = page_at(*skin, mode, &scope, size);
                let shown = in_the_queue_button(&b);
                assert!(
                    shown.iter().any(|t| t == "7"),
                    "{} {mode:?} {}: {shown:?}",
                    skin.name,
                    size.width
                );
            }
        }
    }
}
