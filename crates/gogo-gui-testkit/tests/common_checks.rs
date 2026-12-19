//! The checkers in `common/checks.rs`, each tried once on a case it must catch and once on
//! a case it must pass. A checker that went blind would let every test using it pass
//! without looking.

mod common;

use common::{
    POKE, contrast, contrast8, overlap, overlapping, past_box, past_x, text_wider, words,
};
use gogo_ui_ir::{Dim, Direction, Kind, LayoutStyle, Node, Tree};
use gogo_ui_layout::{Rect, Scroll, Viewport, layout};
use gogo_ui_text::FontSet;

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Rect {
    Rect { x0, y0, x1, y1 }
}

#[test]
fn text_wider_fires_past_the_slack_and_not_within_it() {
    assert!(text_wider(102.0, 100.0));
    assert!(!text_wider(101.0, 100.0));
    assert!(!text_wider(60.0, 100.0));
    // A width that is not a number is not a fit.
    assert!(text_wider(f32::NAN, 100.0));
}

#[test]
fn past_x_fires_on_either_side_and_not_inside() {
    let within = rect(10.0, 0.0, 110.0, 50.0);
    assert!(past_x(&rect(10.0, 0.0, 110.0 + POKE + 0.1, 50.0), &within));
    assert!(past_x(&rect(10.0 - POKE - 0.1, 0.0, 100.0, 50.0), &within));
    assert!(!past_x(
        &rect(10.0 - POKE, 0.0, 110.0 + POKE, 50.0),
        &within
    ));
    // Only the sides: a box taller than `within` is not past it here.
    assert!(!past_x(&rect(20.0, -90.0, 30.0, 90.0), &within));
}

#[test]
fn past_box_fires_on_any_edge_and_not_inside() {
    let within = rect(0.0, 0.0, 100.0, 100.0);
    assert!(past_box(&rect(0.0, 0.0, 100.0, 101.0), &within));
    assert!(past_box(&rect(0.0, -1.0, 100.0, 100.0), &within));
    assert!(past_box(&rect(-1.0, 0.0, 100.0, 100.0), &within));
    assert!(past_box(&rect(0.0, 0.0, 101.0, 100.0), &within));
    assert!(!past_box(&rect(0.0, 0.0, 100.0, 100.0), &within));
    assert!(!past_box(&rect(0.2, 0.2, 100.4, 100.4), &within));
}

#[test]
fn overlap_needs_both_axes_to_cross() {
    let a = rect(0.0, 0.0, 10.0, 10.0);
    assert!(overlap(&a, &rect(5.0, 5.0, 15.0, 15.0)));
    // Side by side, touching, or a hair across.
    assert!(!overlap(&a, &rect(10.0, 0.0, 20.0, 10.0)));
    assert!(!overlap(&a, &rect(10.3, 0.0, 20.0, 10.0)));
    assert!(!overlap(&a, &rect(0.0, 10.0, 10.0, 20.0)));
    assert!(!overlap(&a, &rect(9.7, 9.7, 20.0, 20.0)));
}

/// A row of two 40x20 boxes; the second has `margin_left`.
fn row_of_two(margin_left: f32) -> (Tree, common::KidIds) {
    let mut across = LayoutStyle::default();
    across.direction = Direction::Row;
    let mut tree = Tree::new("root", Node::container().with_layout(across));
    let root = tree.root();
    let boxed = |margin: f32| {
        let mut style = LayoutStyle::default();
        style.width = Dim::Px(40.0);
        style.height = Dim::Px(20.0);
        style.shrink = 0.0;
        style.margin.left = margin;
        Node::container().with_layout(style)
    };
    let a = tree.add_child(root, "a", boxed(0.0)).expect("a");
    let b = tree.add_child(root, "b", boxed(margin_left)).expect("b");
    (tree, vec![a, b])
}

#[test]
fn overlapping_names_the_pair_that_overlaps_and_not_a_clean_row() {
    for (margin, expect_overlap) in [(-10.0, true), (0.0, false), (8.0, false)] {
        let (tree, kids) = row_of_two(margin);
        let laid = layout(
            &tree,
            &mut FontSet::bundled(),
            Viewport::new(300.0, 100.0),
            &Scroll::none(),
        )
        .expect("layout");
        let found = overlapping(&laid, &kids);
        if expect_overlap {
            assert_eq!(found, [(kids[0], kids[1])], "margin {margin}");
        } else {
            assert!(found.is_empty(), "margin {margin}: {found:?}");
        }
    }
}

#[test]
fn words_lists_each_text_and_each_accessible_name() {
    let mut tree = Tree::new("root", Node::container());
    let root = tree.root();
    let mut named = Node::container();
    named.a11y.name = Some("The name".into());
    tree.add_child(root, "n", named).expect("n");
    tree.add_child(
        root,
        "t",
        Node::new(Kind::Text {
            text: "The text".to_owned(),
            style: gogo_ui_ir::TextStyle::default(),
        }),
    )
    .expect("t");
    let got = words(&tree);
    assert!(got.iter().any(|w| w == "The name"), "{got:?}");
    assert!(got.iter().any(|w| w == "The text"), "{got:?}");
    // A tree of boxes alone says nothing.
    assert!(words(&Tree::new("root", Node::container())).is_empty());
}

#[test]
fn contrast_is_21_for_black_on_white_1_for_equal_and_the_same_either_way_round() {
    assert!((contrast8([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 1e-9);
    assert!((contrast8([118, 118, 118], [118, 118, 118]) - 1.0).abs() < 1e-9);
    // #767676 on white is the classic 4.54:1.
    let grey = contrast8([118, 118, 118], [255, 255, 255]);
    assert!((4.5..4.6).contains(&grey), "{grey}");
    assert_eq!(grey, contrast8([255, 255, 255], [118, 118, 118]));
    assert_eq!(
        contrast([0.0; 3], [1.0; 3]),
        contrast8([0, 0, 0], [255, 255, 255])
    );
}
