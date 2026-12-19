//! The checkers the layout and contrast tests share. Each is tested once, in
//! `common_checks.rs`: one case where it fires and one where it must not.

use std::cmp::Ordering;

use gogo_ui_ir::{Kind, NodeId, Tree};
use gogo_ui_layout::{Laid, Rect};

/// How far a box may poke out of the one it sits in before it counts, in px.
pub const POKE: f64 = 0.5;

/// How much wider than its box a text may be before it counts, in px.
pub const TEXT_SLACK: f32 = 1.0;

/// The tabs of the game page, in the order the pane shows them. Data with no logic, so
/// no test of its own: every user sets `tab` to each of them, and a tab the skins do not
/// have is an error there.
pub const TABS: [&str; 7] = [
    "overview",
    "builds",
    "dlc",
    "saves",
    "snapshots",
    "setup",
    "files",
];

/// The ids of a node's children.
pub type KidIds = Vec<NodeId>;

/// Whether a text `text_width` wide is wider than a box `box_width` wide. Pass the box the
/// test means: the node's border box, or a cell's content box.
pub fn text_wider(text_width: f32, box_width: f64) -> bool {
    // Written as the negation of "fits", so a width that is not a number counts as too wide.
    !matches!(
        f64::from(text_width).partial_cmp(&(box_width + f64::from(TEXT_SLACK))),
        Some(Ordering::Less | Ordering::Equal)
    )
}

/// Whether `r` is left of or right of `within`'s edges, by more than [`POKE`].
pub fn past_x(r: &Rect, within: &Rect) -> bool {
    r.x0 < within.x0 - POKE || r.x1 > within.x1 + POKE
}

/// Whether `r` is past any edge of `within`, by more than [`POKE`].
pub fn past_box(r: &Rect, within: &Rect) -> bool {
    past_x(r, within) || r.y0 < within.y0 - POKE || r.y1 > within.y1 + POKE
}

/// Whether two boxes overlap by more than [`POKE`] on both axes.
pub fn overlap(a: &Rect, b: &Rect) -> bool {
    let (dx, dy) = (
        a.x1.min(b.x1) - a.x0.max(b.x0),
        a.y1.min(b.y1) - a.y0.max(b.y0),
    );
    dx > POKE && dy > POKE
}

/// The pairs of `kids` whose boxes overlap, in order.
pub fn overlapping(laid: &Laid, kids: &[NodeId]) -> Vec<(NodeId, NodeId)> {
    let mut out = Vec::new();
    for (i, &a) in kids.iter().enumerate() {
        for &b in &kids[i + 1..] {
            let (ra, rb) = (laid.rect(a).expect("placed"), laid.rect(b).expect("placed"));
            if overlap(&ra, &rb) {
                out.push((a, b));
            }
        }
    }
    out
}

/// Every text drawn and every accessible name.
pub fn words(tree: &Tree) -> Vec<String> {
    let mut out = Vec::new();
    for node in tree.iter().filter_map(|id| tree.get(id)) {
        if let Kind::Text { text, .. } = &node.kind {
            out.push(text.to_string());
        }
        if let Some(name) = &node.a11y.name {
            out.push(name.to_string());
        }
    }
    out
}

/// The WCAG relative luminance of an sRGB colour, each channel 0..=1.
pub fn luminance([r, g, b]: [f64; 3]) -> f64 {
    let channel = |v: f64| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// The WCAG contrast ratio of two colours, each channel 0..=1.
pub fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The WCAG contrast ratio of two colours of 8-bit channels.
pub fn contrast8(a: [u8; 3], b: [u8; 3]) -> f64 {
    let f = |c: [u8; 3]| c.map(|v| f64::from(v) / 255.0);
    contrast(f(a), f(b))
}
