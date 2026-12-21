//! IR → boxes on hand-built trees: one test per rule of the crate docs.

use std::sync::Arc;

use gogo_ui_ir::{
    Align, Color, Dim, Kind, LayoutStyle, Node, NodeId, Paint, Position, ScrollSpec, Sides, Stroke,
    TextAlign, TextStyle, Track, Tree, VirtualList,
};
use gogo_ui_layout::{LayoutError, MIN_THUMB, Rect, Scroll, Viewport, layout};
use gogo_ui_text::FontSet;

fn lay(tree: &Tree, w: f32, h: f32) -> gogo_ui_layout::Laid {
    layout(
        tree,
        &mut FontSet::bundled(),
        Viewport::new(w, h),
        &Scroll::none(),
    )
    .expect("layout")
}

fn ls(mut base: LayoutStyle, f: impl FnOnce(&mut LayoutStyle)) -> LayoutStyle {
    f(&mut base);
    base
}

fn px(w: f32, h: f32) -> LayoutStyle {
    ls(LayoutStyle::default(), |s| {
        s.width = Dim::Px(w);
        s.height = Dim::Px(h);
    })
}

fn boxed(layout: LayoutStyle) -> Node {
    Node::container().with_layout(layout)
}

fn add(t: &mut Tree, parent: NodeId, key: &str, node: Node) -> NodeId {
    t.add_child(parent, key, node).expect("add child")
}

fn add_root(t: &mut Tree, key: &str, node: Node) -> NodeId {
    let root = t.root();
    add(t, root, key, node)
}

fn rect(l: &gogo_ui_layout::Laid, id: NodeId) -> (f64, f64, f64, f64) {
    let r = l.rect(id).expect("rect");
    (r.x0, r.y0, r.width(), r.height())
}

fn text(s: &str, size: f32) -> Node {
    Node::new(Kind::Text {
        text: s.to_string(),
        style: TextStyle {
            family: Arc::from("Noto Sans"),
            size,
            ..TextStyle::default()
        },
    })
}

fn text_with(s: &str, style: TextStyle) -> Node {
    Node::new(Kind::Text {
        text: s.to_string(),
        style,
    })
}

#[test]
fn the_root_fills_the_viewport_and_children_stack_in_a_column() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let a = add_root(&mut t, "a", boxed(px(100.0, 30.0)));
    let b = add_root(&mut t, "b", boxed(px(60.0, 20.0)));
    let l = lay(&t, 400.0, 300.0);
    assert_eq!(rect(&l, t.root()), (0.0, 0.0, 400.0, 300.0));
    assert_eq!(rect(&l, a), (0.0, 0.0, 100.0, 30.0));
    assert_eq!(rect(&l, b), (0.0, 30.0, 60.0, 20.0));
    assert_eq!(l.size(), (400.0, 300.0));
}

#[test]
fn a_row_with_gap_padding_and_grow_places_boxes_absolutely() {
    let mut t = Tree::new(
        "root",
        boxed(ls(LayoutStyle::row(), |s| {
            s.padding = Sides::all(10.0);
            s.column_gap = 8.0;
        })),
    );
    let side = add_root(&mut t, "side", boxed(px(50.0, 40.0)));
    let main = add_root(
        &mut t,
        "main",
        boxed(ls(LayoutStyle::default(), |s| {
            s.grow = 1.0;
            s.height = Dim::Px(40.0);
        })),
    );
    let inner = add(&mut t, main, "inner", boxed(px(20.0, 10.0)));
    let l = lay(&t, 400.0, 200.0);
    assert_eq!(rect(&l, side), (10.0, 10.0, 50.0, 40.0));
    assert_eq!(rect(&l, main), (68.0, 10.0, 322.0, 40.0));
    // A child's box is absolute: the parent's origin is included.
    assert_eq!(rect(&l, inner), (68.0, 10.0, 20.0, 10.0));
}

#[test]
fn a_border_takes_layout_space_inside_the_box() {
    let bordered = Node::container()
        .with_layout(ls(px(100.0, 50.0), |s| {
            s.padding = Sides::all(4.0);
        }))
        .with_paint(Paint {
            border: [Some(Stroke {
                width: 2.0,
                color: Color::WHITE,
            }); 4],
            ..Paint::default()
        });
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let b = add_root(&mut t, "b", bordered);
    let kid = add(
        &mut t,
        b,
        "kid",
        boxed(ls(LayoutStyle::default(), |s| {
            s.grow = 1.0;
        })),
    );
    let l = lay(&t, 300.0, 200.0);
    // The size stays 100x50 (border-box); the content starts 6 px in.
    assert_eq!(rect(&l, b), (0.0, 0.0, 100.0, 50.0));
    assert_eq!(l.content(b), Some(Rect::new(6.0, 6.0, 94.0, 44.0)));
    assert_eq!(rect(&l, kid), (6.0, 6.0, 88.0, 38.0));
}

#[test]
fn percent_sizes_resolve_against_the_parent() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let a = add_root(
        &mut t,
        "a",
        boxed(ls(LayoutStyle::default(), |s| {
            s.width = Dim::Pct(50.0);
            s.height = Dim::Px(10.0);
        })),
    );
    let l = lay(&t, 400.0, 100.0);
    assert_eq!(rect(&l, a), (0.0, 0.0, 200.0, 10.0));
}

#[test]
fn absolute_nodes_leave_the_flow_and_sit_at_their_insets() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let flow = add_root(&mut t, "flow", boxed(px(50.0, 50.0)));
    let abs = add_root(
        &mut t,
        "abs",
        boxed(ls(px(30.0, 20.0), |s| {
            s.position = Position::Absolute;
            s.inset = Sides {
                top: Dim::Px(5.0),
                right: Dim::Px(7.0),
                bottom: Dim::Auto,
                left: Dim::Auto,
            };
        })),
    );
    let after = add_root(&mut t, "after", boxed(px(50.0, 10.0)));
    let l = lay(&t, 200.0, 200.0);
    assert_eq!(rect(&l, abs), (163.0, 5.0, 30.0, 20.0));
    // `abs` takes no space in the column.
    assert_eq!(rect(&l, flow).1 + rect(&l, flow).3, rect(&l, after).1);
}

#[test]
fn an_inset_on_an_in_flow_node_is_ignored() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let a = add_root(
        &mut t,
        "a",
        boxed(ls(px(30.0, 20.0), |s| {
            s.position = Position::Relative;
            s.inset = Sides::all(Dim::Px(40.0));
        })),
    );
    let l = lay(&t, 200.0, 200.0);
    assert_eq!(rect(&l, a), (0.0, 0.0, 30.0, 20.0));
}

#[test]
fn a_text_leaf_is_measured_and_its_box_hugs_the_text() {
    let mut t = Tree::new(
        "root",
        boxed(ls(LayoutStyle::row(), |s| {
            s.align_items = Some(Align::Start)
        })),
    );
    let label = add_root(&mut t, "label", text("Library", 16.0));
    let l = lay(&t, 400.0, 100.0);
    let (_, _, w, h) = rect(&l, label);
    let tl = l.text(label).expect("text layout");
    assert_eq!(w, f64::from(tl.width().ceil()));
    assert_eq!(h, f64::from(tl.height().ceil()));
    assert!(w > 30.0 && h > 15.0, "{w} {h}");
    assert_eq!(l.content(label), l.rect(label));
}

#[test]
fn wrapped_text_takes_the_width_it_is_offered_and_grows_taller() {
    let long = "alpha beta gamma delta epsilon zeta eta theta iota kappa";
    let wrap = TextStyle {
        family: Arc::from("Noto Sans"),
        size: 14.0,
        wrap: true,
        ..TextStyle::default()
    };
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let narrow = add_root(&mut t, "narrow", boxed(px(120.0, 400.0)));
    let para = add(&mut t, narrow, "para", text_with(long, wrap.clone()));
    let l = lay(&t, 400.0, 400.0);
    let tl = l.text(para).expect("text");
    assert!(tl.line_count() >= 4, "{}", tl.line_count());
    let (_, _, w, h) = rect(&l, para);
    assert_eq!(w, 120.0, "a column stretches the paragraph to its width");
    assert_eq!(h, f64::from(tl.height().ceil()));

    let mut t2 = Tree::new("root", boxed(LayoutStyle::default()));
    let wide = add_root(&mut t2, "wide", boxed(px(390.0, 400.0)));
    let para2 = add(&mut t2, wide, "para", text_with(long, wrap));
    let l2 = lay(&t2, 400.0, 400.0);
    assert!(rect(&l2, para2).3 < h);
    assert_eq!(l2.text(para2).expect("text").line_count(), 1);
}

#[test]
fn max_lines_cuts_with_an_ellipsis_and_the_box_keeps_that_height() {
    let st = TextStyle {
        family: Arc::from("Noto Sans"),
        size: 14.0,
        wrap: true,
        max_lines: 2,
        ..TextStyle::default()
    };
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let col = add_root(&mut t, "col", boxed(px(100.0, 300.0)));
    let p = add(
        &mut t,
        col,
        "p",
        text_with(
            "one two three four five six seven eight nine ten eleven twelve",
            st,
        ),
    );
    let l = lay(&t, 300.0, 300.0);
    let tl = l.text(p).expect("text");
    assert_eq!(tl.line_count(), 2);
    assert!(tl.is_truncated());
    assert!(tl.text().ends_with('…'));
    assert_eq!(rect(&l, p).3, f64::from(tl.height().ceil()));
}

#[test]
fn centred_text_is_aligned_in_its_boxs_width() {
    let st = TextStyle {
        family: Arc::from("Noto Sans"),
        size: 14.0,
        align: TextAlign::Center,
        ..TextStyle::default()
    };
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let col = add_root(&mut t, "col", boxed(px(200.0, 50.0)));
    let p = add(&mut t, col, "p", text_with("Hi", st));
    let l = lay(&t, 300.0, 100.0);
    assert_eq!(rect(&l, p).2, 200.0);
    let line = &l.text(p).expect("text").lines()[0];
    assert!(line.left > 80.0 && line.left < 120.0, "{}", line.left);
}

#[test]
fn a_grid_places_cells_by_track_and_span() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let grid = add_root(
        &mut t,
        "grid",
        boxed(ls(
            LayoutStyle::grid(vec![Track::Px(100.0), Track::Fr(1.0), Track::Fr(2.0)]),
            |s| {
                s.column_gap = 10.0;
                s.width = Dim::Pct(100.0);
            },
        )),
    );
    let a = add(
        &mut t,
        grid,
        "a",
        boxed(ls(LayoutStyle::default(), |s| {
            s.height = Dim::Px(20.0);
        })),
    );
    let b = add(
        &mut t,
        grid,
        "b",
        boxed(ls(LayoutStyle::default(), |s| {
            s.height = Dim::Px(20.0);
        })),
    );
    let c = add(
        &mut t,
        grid,
        "c",
        boxed(ls(LayoutStyle::default(), |s| {
            s.height = Dim::Px(20.0);
        })),
    );
    let wide = add(
        &mut t,
        grid,
        "wide",
        boxed(ls(LayoutStyle::default(), |s| {
            s.height = Dim::Px(20.0);
            s.col_span = 3;
        })),
    );
    let l = lay(&t, 430.0, 100.0);
    // 430 - 100 - 2*10 = 310 left for 1fr + 2fr.
    let (ax, _, aw, _) = rect(&l, a);
    let (bx, _, bw, _) = rect(&l, b);
    let (cx, _, cw, _) = rect(&l, c);
    assert_eq!((ax, aw), (0.0, 100.0));
    assert_eq!(bx, 110.0);
    assert!((bw - 103.0).abs() <= 1.0, "{bw}");
    assert_eq!(cx, bx + bw + 10.0);
    assert!((cw - 207.0).abs() <= 1.0, "{cw}");
    let (wx, wy, ww, _) = rect(&l, wide);
    assert_eq!((wx, ww), (0.0, 430.0));
    assert_eq!(wy, 20.0, "the spanning node starts the next row");
}

#[test]
fn a_layer_stacks_every_child_in_the_one_cell() {
    let mut t = Tree::new("root", boxed(LayoutStyle::grid(vec![Track::Fr(1.0)])));
    let layer_style = |w: Dim| {
        ls(LayoutStyle::default(), |s| {
            s.width = w;
            s.height = Dim::Px(40.0);
            s.cell = Some((1, 1));
        })
    };
    let bottom = add_root(&mut t, "bottom", boxed(layer_style(Dim::Auto)));
    let top = add_root(&mut t, "top", boxed(layer_style(Dim::Px(30.0))));
    let l = lay(&t, 200.0, 100.0);
    assert_eq!(rect(&l, bottom).0, 0.0);
    assert_eq!(rect(&l, top).0, 0.0);
    assert_eq!(rect(&l, top).1, rect(&l, bottom).1);
    // The later one is on top.
    assert_eq!(l.hit(10.0, 10.0), Some(top));
    assert_eq!(l.hit(100.0, 10.0), Some(bottom));
}

#[test]
fn a_row_wraps_when_it_is_told_to() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let row = add_root(
        &mut t,
        "row",
        boxed(ls(LayoutStyle::row(), |s| {
            s.wrap = true;
            s.width = Dim::Pct(100.0);
        })),
    );
    let ids: Vec<NodeId> = (0..5)
        .map(|i| add(&mut t, row, &format!("k{i}"), boxed(px(60.0, 20.0))))
        .collect();
    let l = lay(&t, 200.0, 200.0);
    assert_eq!(rect(&l, ids[2]).1, 0.0);
    assert_eq!(rect(&l, ids[3]).1, 20.0);
    assert_eq!(
        rect(&l, row).3,
        40.0,
        "the container grows to its two lines"
    );
}

#[test]
fn hit_finds_the_topmost_node_and_nothing_outside() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let a = add_root(&mut t, "a", boxed(px(100.0, 100.0)));
    let kid = add(&mut t, a, "kid", boxed(px(20.0, 20.0)));
    let b = add_root(&mut t, "b", boxed(px(100.0, 100.0)));
    let l = lay(&t, 300.0, 300.0);
    assert_eq!(l.hit(5.0, 5.0), Some(kid), "a child is above its parent");
    assert_eq!(l.hit(50.0, 50.0), Some(a));
    assert_eq!(l.hit(50.0, 150.0), Some(b));
    assert_eq!(l.hit(200.0, 250.0), Some(t.root()));
    assert_eq!(l.hit(300.0, 10.0), None, "the right edge is outside");
    assert_eq!(l.hit(-1.0, 10.0), None);
    assert_eq!(l.hit(f64::NAN, 10.0), None);
}

#[test]
fn neighbours_never_both_claim_the_shared_edge() {
    let mut t = Tree::new("root", boxed(LayoutStyle::row()));
    let a = add_root(&mut t, "a", boxed(px(50.0, 50.0)));
    let b = add_root(&mut t, "b", boxed(px(50.0, 50.0)));
    let l = lay(&t, 200.0, 100.0);
    assert_eq!(l.hit(49.0, 10.0), Some(a));
    assert_eq!(l.hit(50.0, 10.0), Some(b));
}

#[test]
fn the_order_is_document_order_even_when_nodes_were_added_out_of_order() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let a = add_root(&mut t, "a", boxed(px(10.0, 10.0)));
    let b = add_root(&mut t, "b", boxed(px(10.0, 10.0)));
    // Added last, but it is a's child, so it comes between a and b.
    let late = add(&mut t, a, "late", boxed(px(5.0, 5.0)));
    let l = lay(&t, 100.0, 100.0);
    assert_eq!(l.order(), &[t.root(), a, late, b]);
    assert_eq!(rect(&l, late), (0.0, 0.0, 5.0, 5.0));
    assert_eq!(rect(&l, b), (0.0, 10.0, 10.0, 10.0));
}

#[test]
fn scroll_moves_descendants_and_clips_hits_to_the_container() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let list = add_root(&mut t, "list", boxed(px(100.0, 50.0)));
    let rows: Vec<NodeId> = (0..5)
        .map(|i| {
            add(
                &mut t,
                list,
                &format!("row{i}"),
                boxed(ls(px(100.0, 30.0), |s| s.shrink = 0.0)),
            )
        })
        .collect();
    let below = add_root(&mut t, "below", boxed(px(100.0, 100.0)));
    let mut fonts = FontSet::bundled();
    let still =
        layout(&t, &mut fonts, Viewport::new(200.0, 300.0), &Scroll::none()).expect("layout");
    assert_eq!(still.hit(10.0, 40.0), Some(rows[1]));

    let sc = Scroll::none().with(list, 0.0, 40.0);
    let l = layout(&t, &mut fonts, Viewport::new(200.0, 300.0), &sc).expect("layout");
    assert_eq!(
        rect(&l, list),
        (0.0, 0.0, 100.0, 50.0),
        "the container stays"
    );
    assert_eq!(rect(&l, rows[0]).1, -40.0);
    assert_eq!(rect(&l, rows[2]).1, 20.0);
    assert_eq!(l.hit(10.0, 10.0), Some(rows[1]));
    // Rows that overflow the container are not hit below it; what is there is `below`.
    assert_eq!(l.hit(10.0, 60.0), Some(below));
    // The overflowing row is still placed, just not visible there.
    let r4 = l.get(rows[4]).expect("placed");
    assert_eq!(r4.rect.y0, 80.0);
    assert_eq!(r4.visible.height(), 0.0);
}

#[test]
fn scroll_offsets_nest() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let outer = add_root(&mut t, "outer", boxed(px(100.0, 100.0)));
    let inner = add(&mut t, outer, "inner", boxed(px(100.0, 100.0)));
    let leaf = add(&mut t, inner, "leaf", boxed(px(10.0, 10.0)));
    let sc = Scroll::none().with(outer, 0.0, 10.0).with(inner, 5.0, 20.0);
    let l = layout(
        &t,
        &mut FontSet::bundled(),
        Viewport::new(200.0, 200.0),
        &sc,
    )
    .expect("layout");
    assert_eq!(rect(&l, inner), (0.0, -10.0, 100.0, 100.0));
    assert_eq!(rect(&l, leaf), (-5.0, -30.0, 10.0, 10.0));
}

#[test]
fn a_non_finite_scroll_offset_counts_as_zero() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let list = add_root(&mut t, "list", boxed(px(100.0, 50.0)));
    let row = add(&mut t, list, "row", boxed(px(100.0, 30.0)));
    let sc = Scroll::none().with(list, f32::NAN, f32::INFINITY);
    let l = layout(
        &t,
        &mut FontSet::bundled(),
        Viewport::new(200.0, 300.0),
        &sc,
    )
    .expect("layout");
    assert_eq!(rect(&l, row), (0.0, 0.0, 100.0, 30.0));
}

#[test]
fn a_visual_offset_never_moves_a_box_or_its_hit_area() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let key = add_root(
        &mut t,
        "key",
        boxed(px(40.0, 40.0)).with_paint(Paint {
            offset: (20.0, 20.0),
            ..Paint::default()
        }),
    );
    let l = lay(&t, 200.0, 200.0);
    assert_eq!(rect(&l, key), (0.0, 0.0, 40.0, 40.0));
    assert_eq!(l.hit(5.0, 5.0), Some(key));
}

#[test]
fn layout_is_deterministic_and_the_font_set_is_reusable() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    for i in 0..20 {
        add_root(
            &mut t,
            &format!("t{i}"),
            text(&format!("Game number {i}"), 14.0),
        );
    }
    let mut fonts = FontSet::bundled();
    let a = layout(&t, &mut fonts, Viewport::new(300.0, 600.0), &Scroll::none()).expect("a");
    let b = layout(&t, &mut fonts, Viewport::new(300.0, 600.0), &Scroll::none()).expect("b");
    for id in t.iter() {
        assert_eq!(a.rect(id), b.rect(id));
    }
}

#[test]
fn a_big_flat_tree_lays_out() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    for i in 0..20_000 {
        add_root(&mut t, &format!("n{i}"), boxed(px(10.0, 2.0)));
    }
    let l = lay(&t, 100.0, 100.0);
    assert_eq!(l.order().len(), 20_001);
}

#[test]
fn a_lone_root_lays_out() {
    let t = Tree::new("root", Node::container());
    let l = lay(&t, 10.0, 10.0);
    assert_eq!(l.order(), &[t.root()]);
    assert_eq!(rect(&l, t.root()), (0.0, 0.0, 10.0, 10.0));
}

#[test]
fn an_id_from_another_tree_is_not_placed() {
    let mut big = Tree::new("root", Node::container());
    let far = add_root(&mut big, "x", Node::container());
    let small = Tree::new("root", Node::container());
    let l = lay(&small, 10.0, 10.0);
    assert!(l.rect(far).is_none());
    assert!(l.text(far).is_none());
}

#[test]
fn bad_input_is_an_error_not_a_panic() {
    let mut fonts = FontSet::bundled();
    let t = Tree::new("root", Node::container());
    for (w, h) in [(f32::NAN, 10.0), (10.0, f32::INFINITY), (-1.0, 10.0)] {
        let e = layout(&t, &mut fonts, Viewport::new(w, h), &Scroll::none());
        assert_eq!(e.err(), Some(LayoutError::BadViewport), "{w} {h}");
    }
    let mut t = Tree::new("root", Node::container());
    add_root(
        &mut t,
        "bad",
        boxed(ls(LayoutStyle::default(), |s| {
            s.width = Dim::Px(f32::NAN);
        })),
    );
    let e = layout(&t, &mut fonts, Viewport::new(10.0, 10.0), &Scroll::none()).err();
    assert_eq!(
        e,
        Some(LayoutError::NotFinite {
            key: "bad".into(),
            field: "width"
        })
    );
    let mut t = Tree::new("root", Node::container());
    add_root(
        &mut t,
        "gap",
        boxed(ls(LayoutStyle::default(), |s| {
            s.row_gap = f32::INFINITY;
        })),
    );
    assert!(layout(&t, &mut fonts, Viewport::new(10.0, 10.0), &Scroll::none()).is_err());
}

#[test]
fn huge_and_zero_sizes_do_not_panic() {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    add_root(&mut t, "huge", boxed(px(1.0e30, 1.0e30)));
    add_root(&mut t, "zero", boxed(px(0.0, 0.0)));
    add_root(&mut t, "t", text("zero width text", 14.0));
    let l = lay(&t, 0.0, 0.0);
    assert_eq!(l.size(), (0.0, 0.0));
    let l = lay(&t, 100.0, 100.0);
    assert_eq!(l.order().len(), 4);
}

#[test]
fn nesting_up_to_the_cap_lays_out_and_deeper_is_an_error() {
    let build = |depth: usize| {
        let mut t = Tree::new("root", Node::container());
        let mut parent = t.root();
        for i in 1..depth {
            parent = add(&mut t, parent, &format!("d{i}"), Node::container());
        }
        add(&mut t, parent, "leaf", text("deep", 12.0));
        t
    };
    // The leaf is one level below the last container.
    let ok = build(gogo_ui_layout::MAX_DEPTH - 1);
    let l = layout(
        &ok,
        &mut FontSet::bundled(),
        Viewport::new(100.0, 100.0),
        &Scroll::none(),
    )
    .expect("at the cap");
    assert_eq!(l.order().len(), gogo_ui_layout::MAX_DEPTH);
    let deep = build(gogo_ui_layout::MAX_DEPTH + 1);
    let e = layout(
        &deep,
        &mut FontSet::bundled(),
        Viewport::new(100.0, 100.0),
        &Scroll::none(),
    );
    assert_eq!(e.err(), Some(LayoutError::TooDeep));
}

#[test]
fn many_text_leaves_in_nested_rows_lay_out() {
    let mut t = Tree::new("root", Node::container());
    for i in 0..300 {
        let row = add_root(&mut t, &format!("row{i}"), boxed(LayoutStyle::row()));
        let inner = add(
            &mut t,
            row,
            &format!("in{i}"),
            boxed(LayoutStyle::default()),
        );
        add(
            &mut t,
            inner,
            &format!("t{i}"),
            text(&format!("Game {i}"), 13.0),
        );
    }
    let l = lay(&t, 400.0, 600.0);
    assert_eq!(l.order().len(), 901);
}

/// A column of `n` rows 30 px high in a scroll container that gets what the root has left
/// under a 40 px header.
fn scrolling(n: usize, spec: ScrollSpec) -> (Tree, NodeId, Vec<NodeId>) {
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    add_root(
        &mut t,
        "head",
        boxed(ls(px(100.0, 40.0), |s| s.shrink = 0.0)),
    );
    let mut list = boxed(ls(LayoutStyle::default(), |s| s.grow = 1.0));
    list.scroll = Some(spec);
    let list = add_root(&mut t, "list", list);
    let rows = (0..n)
        .map(|i| {
            let row = ls(LayoutStyle::default(), |s| {
                s.height = Dim::Px(30.0);
                s.shrink = 0.0;
            });
            add(&mut t, list, &format!("row{i}"), boxed(row))
        })
        .collect();
    (t, list, rows)
}

#[test]
fn a_scroll_container_keeps_its_room_and_reports_its_content() {
    let (t, list, rows) = scrolling(10, ScrollSpec::default());
    let l = lay(&t, 200.0, 140.0);
    assert_eq!(rect(&l, list), (0.0, 40.0, 200.0, 100.0));
    let b = *l.scroll_box(list).expect("a scroll box");
    assert_eq!((b.offset, b.max), (0.0, 200.0));
    // The gutter is on the right, and the content is laid out and seen beside it.
    assert_eq!(b.viewport, Rect::new(0.0, 40.0, 192.0, 140.0));
    assert_eq!(b.track, Rect::new(192.0, 40.0, 200.0, 140.0));
    assert_eq!(rect(&l, rows[0]), (0.0, 40.0, 192.0, 30.0));
    // A third of the content shows, so the thumb is a third of the track.
    assert_eq!(b.thumb.y0, 40.0);
    assert!((b.thumb.height() - 100.0 / 3.0).abs() < 0.01);
    // The gutter belongs to the container, never to what scrolls under it.
    assert_eq!(l.hit(196.0, 60.0), Some(list));
}

#[test]
fn a_scroll_offset_is_clamped_to_the_content() {
    let (t, list, rows) = scrolling(10, ScrollSpec::default());
    let mut fonts = FontSet::bundled();
    let mut at = |y: f32| {
        let sc = Scroll::none().with(list, 30.0, y);
        layout(&t, &mut fonts, Viewport::new(200.0, 140.0), &sc).expect("layout")
    };
    let end = at(10_000.0);
    let b = *end.scroll_box(list).expect("a scroll box");
    assert_eq!(b.offset, 200.0);
    assert_eq!(b.thumb.y1, b.track.y1);
    assert_eq!(
        rect(&end, rows[9]),
        (0.0, 110.0, 192.0, 30.0),
        "x is ignored"
    );
    assert_eq!(at(-50.0).scroll_box(list).expect("a box").offset, 0.0);
    // A row scrolled out above the container is not seen under the header.
    assert_eq!(end.get(rows[0]).expect("placed").visible.height(), 0.0);
}

#[test]
fn what_a_column_scrolls_is_not_squeezed_to_fit() {
    let (mut t, list, rows) = scrolling(10, ScrollSpec::default());
    for &row in &rows {
        t.node_mut(row).expect("a row").layout.shrink = 1.0;
    }
    let l = lay(&t, 200.0, 140.0);
    assert_eq!(rect(&l, rows[9]).3, 30.0);
    assert_eq!(l.scroll_box(list).expect("a box").max, 200.0);
}

#[test]
fn a_list_says_which_rows_are_seen() {
    // 100 rows of 30 px, then a list of 200 items in two columns: rows of 20 px, 10
    // apart.
    let (mut t, scroller, _) = scrolling(100, ScrollSpec::default());
    let mut body = boxed(ls(LayoutStyle::default(), |s| {
        s.height = Dim::Px(3_000.0);
        s.shrink = 0.0;
    }));
    body.list = Some(VirtualList {
        count: 200,
        columns: 2,
        item_h: 20.0,
        gap: 10.0,
        window: 0..4,
    });
    let body = add(&mut t, scroller, "body", body);
    let mut fonts = FontSet::bundled();
    let mut need = |y: f32| {
        let sc = Scroll::none().with(scroller, 0.0, y);
        let l = layout(&t, &mut fonts, Viewport::new(200.0, 140.0), &sc).expect("layout");
        l.rows_needed(&t, body).expect("a list")
    };
    // The list starts 3000 px down.
    assert!(need(0.0).is_empty(), "out of sight");
    assert_eq!(need(3_000.0), 0..4);
    assert_eq!(need(3_045.0), 1..5);
    assert_eq!(need(10_000.0), 96..100, "clamped to the end");
}

#[test]
fn content_that_fits_does_not_scroll() {
    let (t, list, _) = scrolling(2, ScrollSpec::default());
    let sc = Scroll::none().with(list, 0.0, 40.0);
    let l = layout(
        &t,
        &mut FontSet::bundled(),
        Viewport::new(200.0, 140.0),
        &sc,
    )
    .expect("layout");
    let b = *l.scroll_box(list).expect("a scroll box");
    assert_eq!((b.offset, b.max), (0.0, 0.0));
    assert_eq!(b.thumb.height(), 0.0);
}

#[test]
fn a_long_list_has_a_thumb_of_the_smallest_length() {
    let (t, list, _) = scrolling(1000, ScrollSpec::default());
    let l = lay(&t, 200.0, 140.0);
    assert_eq!(l.scroll_box(list).expect("a box").thumb.height(), MIN_THUMB);
}

#[test]
fn a_scroll_container_clips_inside_its_border() {
    let (mut t, list, rows) = scrolling(10, ScrollSpec::default());
    let line = Some(Stroke {
        color: Color::rgb(1, 1, 1),
        width: 2.0,
    });
    t.node_mut(list).expect("the list").paint.border = [line; 4];
    let l = lay(&t, 200.0, 140.0);
    let b = *l.scroll_box(list).expect("a scroll box");
    assert_eq!(b.viewport, Rect::new(2.0, 42.0, 190.0, 138.0));
    assert_eq!(b.max, 204.0);
    assert_eq!(l.get(rows[0]).expect("placed").visible.y0, 42.0);
    assert_eq!(l.hit(10.0, 41.0), Some(list), "the border is not a row");
}

#[test]
fn a_safe_area_insets_the_flow_while_the_root_fills_the_window() {
    let mut root = boxed(ls(LayoutStyle::default(), |s| s.padding = Sides::all(10.0)));
    root.layout.align_items = Some(Align::Stretch);
    let mut tree = Tree::new("root", root);
    let mut grow = boxed(LayoutStyle::default());
    grow.layout.grow = 1.0;
    let flow = add_root(&mut tree, "flow", grow);
    let absolute = ls(px(5.0, 5.0), |s| {
        s.position = Position::Absolute;
        s.inset = Sides {
            top: Dim::Px(0.0),
            right: Dim::Auto,
            bottom: Dim::Auto,
            left: Dim::Px(0.0),
        };
    });
    let placed = add_root(&mut tree, "absolute", boxed(absolute));
    let view = Viewport::new(200.0, 100.0).with_safe_area(20.0, 8.0);
    let laid = layout(&tree, &mut FontSet::bundled(), view, &Scroll::none()).expect("layout");

    assert_eq!(rect(&laid, tree.root()), (0.0, 0.0, 200.0, 100.0));
    // Its own padding and the margin.
    assert_eq!(rect(&laid, flow), (30.0, 18.0, 140.0, 64.0));
    // Placed where it says.
    assert_eq!(rect(&laid, placed), (0.0, 0.0, 5.0, 5.0));
}

#[test]
fn a_lifted_subtree_is_hit_before_the_page_drawn_after_it() {
    use gogo_ui_ir::{AppPart, DrawnBy, WidgetId};
    let mut t = Tree::new("root", boxed(LayoutStyle::default()));
    let control = add_root(
        &mut t,
        "control",
        boxed(px(50.0, 50.0)).drawn_by(DrawnBy::App(AppPart {
            widget: WidgetId::new(0),
            part: None,
            lifted: true,
        })),
    );
    let label = add(&mut t, control, "label", boxed(px(10.0, 10.0)));
    // Pulled up over the control, as a negative margin would.
    let mut over = px(50.0, 50.0);
    over.margin.top = -50.0;
    let over = add_root(&mut t, "over", boxed(over));
    let l = lay(&t, 100.0, 100.0);
    assert_eq!(l.order(), &[t.root(), control, label, over]);
    assert_eq!(l.hit(5.0, 5.0), Some(label));
    assert_eq!(l.hit(30.0, 30.0), Some(control));
}

// --- fit columns (design 27 §5.4) ---

fn fit_cell(t: &mut Tree, row: NodeId, key: &str, s: &str, fit: bool) -> (NodeId, NodeId) {
    let mut st = LayoutStyle::row();
    st.padding = Sides::symmetric(0.0, 4.0);
    st.shrink = 0.0;
    st.fit_col = fit;
    let mut cell = boxed(st);
    cell.a11y.role = gogo_ui_ir::Role::Cell;
    let cell = add(t, row, key, cell);
    let mut leaf = text(s, 14.0);
    if let Kind::Text { style, .. } = &mut leaf.kind {
        style.wrap = false;
        style.max_lines = 1;
    }
    leaf.layout.min_width = Dim::Px(0.0);
    let leaf = add(t, cell, &format!("{key}/text"), leaf);
    (cell, leaf)
}

/// A table `room` px wide: a fit column, a column that shares the rest, a fixed one of 50.
/// Returns the cells of the fit column and of the grow column, header first.
fn fit_table(room: f32, names: &[&str]) -> (Tree, Vec<NodeId>, Vec<NodeId>) {
    let mut root = LayoutStyle::column();
    root.align_items = Some(Align::Start);
    let mut t = Tree::new("root", boxed(root));
    let mut st = LayoutStyle::column();
    st.width = Dim::Px(room);
    let mut table = boxed(st);
    table.a11y.role = gogo_ui_ir::Role::Table;
    let table = add_root(&mut t, "table", table);
    let (mut fits, mut grows) = (vec![], vec![]);
    for (i, name) in std::iter::once(&"Build").chain(names.iter()).enumerate() {
        let mut st = LayoutStyle::row();
        st.column_gap = 0.0;
        let mut row = boxed(st);
        row.a11y.role = gogo_ui_ir::Role::Row;
        let row = add(&mut t, table, &format!("row{i}"), row);
        let (f, _) = fit_cell(&mut t, row, &format!("row{i}/a"), name, true);
        fits.push(f);
        let (g, gl) = fit_cell(&mut t, row, &format!("row{i}/b"), "Title of the row", false);
        t.node_mut(g).expect("cell").layout.shrink = 1.0;
        t.node_mut(g).expect("cell").layout.grow = 1.0;
        t.node_mut(g).expect("cell").layout.width = Dim::Px(0.0);
        grows.push(g);
        let _ = gl;
        let mut fixed = LayoutStyle::row();
        fixed.width = Dim::Px(50.0);
        fixed.shrink = 0.0;
        let mut c = boxed(fixed);
        c.a11y.role = gogo_ui_ir::Role::Cell;
        add(&mut t, row, &format!("row{i}/c"), c);
    }
    (t, fits, grows)
}

#[test]
fn a_fit_column_is_as_wide_as_its_widest_cell_in_every_row() {
    let (t, fits, grows) = fit_table(600.0, &["2.51", "2.5_RedModFix"]);
    let l = lay(&t, 800.0, 400.0);
    let widths: Vec<f64> = fits.iter().map(|&c| rect(&l, c).2).collect();
    assert!(widths.windows(2).all(|w| w[0] == w[1]), "{widths:?}");
    // The widest name decides, not the header or the short name.
    let wide = rect(&l, fits[2]).2;
    assert!(wide > 60.0, "{wide}");
    // The cells of the next column start in one place, and the grow column takes the rest.
    let xs: Vec<f64> = grows.iter().map(|&c| rect(&l, c).0).collect();
    assert!(xs.windows(2).all(|w| w[0] == w[1]), "{xs:?}");
    assert!((rect(&l, grows[0]).0 - wide).abs() < 1.0);
    for &g in &grows {
        assert!(!l.text(t.children(g)[0]).expect("text").is_truncated());
    }
}

#[test]
fn a_fit_column_gives_way_in_a_narrow_table_and_cuts_its_text() {
    let (t, fits, grows) = fit_table(220.0, &["2.51", "2.5_RedModFix_and_a_much_longer_name"]);
    let l = lay(&t, 800.0, 400.0);
    for &c in &fits {
        let r = rect(&l, c);
        let next = rect(&l, grows[0]);
        assert!(r.0 + r.2 <= next.0 + 0.5, "{r:?} {next:?}");
    }
    // Row, fixed 50: nothing sticks out of the table.
    for &g in &grows {
        let r = rect(&l, g);
        assert!(r.0 + r.2 + 50.0 <= 220.5, "{r:?}");
    }
    let long = t.children(fits[2])[0];
    assert!(l.text(long).expect("text").is_truncated());
    // The string itself is whole.
    let Kind::Text { text, .. } = &t.get(long).expect("node").kind else {
        panic!("text")
    };
    assert_eq!(text, "2.5_RedModFix_and_a_much_longer_name");
}

#[test]
fn a_table_without_a_fit_column_lays_out_as_before() {
    let (mut t, fits, grows) = fit_table(600.0, &["2.51"]);
    for &c in &fits {
        let n = t.node_mut(c).expect("cell");
        n.layout.fit_col = false;
        n.layout.width = Dim::Px(100.0);
    }
    let l = lay(&t, 800.0, 400.0);
    assert!(fits.iter().all(|&c| rect(&l, c).2 == 100.0));
    // The next column starts right after the fixed one: nothing is fitted or shifted.
    assert!(grows.iter().all(|&g| rect(&l, g).0 == 100.0));
}

// --- fit columns: more shapes of table ---

#[derive(Clone, Copy)]
enum C {
    /// `w=fit`.
    Fit,
    /// Shares the rest; its text ends in an ellipsis.
    Cut,
    /// Shares the rest; its text wraps and is never cut.
    Wrap,
    /// A fixed width.
    Fixed(f32),
    /// Shares the rest; holds a box of 60 px, not text.
    Badge,
}

struct Tab {
    tree: Tree,
    /// Cells by row (the header first) and column.
    cells: Vec<Vec<NodeId>>,
    table: NodeId,
}

fn tab(parent_start: bool, room: Option<f32>, body: bool, cols: &[C], rows: &[&[&str]]) -> Tab {
    let mut root = LayoutStyle::column();
    if parent_start {
        root.align_items = Some(Align::Start);
    }
    let mut t = Tree::new("root", boxed(root));
    let mut st = LayoutStyle::column();
    if let Some(w) = room {
        st.width = Dim::Px(w);
    }
    let mut table = boxed(st);
    table.a11y.role = gogo_ui_ir::Role::Table;
    let table = add_root(&mut t, "table", table);
    let holder = if body && rows.len() > 1 {
        // The header, then a box that holds the drawn rows, as a virtualised table does.
        None
    } else {
        Some(table)
    };
    let mut cells = Vec::new();
    let mut body_id = None;
    for (i, texts) in rows.iter().enumerate() {
        let mut st = LayoutStyle::row();
        st.column_gap = 4.0;
        let mut row = boxed(st);
        row.a11y.role = gogo_ui_ir::Role::Row;
        let parent = match holder {
            Some(p) => p,
            None if i == 0 => table,
            None => *body_id
                .get_or_insert_with(|| add(&mut t, table, "body", boxed(LayoutStyle::column()))),
        };
        let row = add(&mut t, parent, &format!("row{i}"), row);
        let mut line = Vec::new();
        for (j, c) in cols.iter().enumerate() {
            let s = texts.get(j).copied().unwrap_or("");
            let key = format!("row{i}/{j}");
            let mut st = LayoutStyle::row();
            st.padding = Sides::symmetric(0.0, 4.0);
            let cell = |t: &mut Tree, st: LayoutStyle, fit: bool| {
                let mut st = st;
                st.fit_col = fit;
                let mut n = boxed(st);
                n.a11y.role = gogo_ui_ir::Role::Cell;
                add(t, row, &key, n)
            };
            let leaf = |wrap: bool, cut: bool| {
                let mut leaf = text(s, 14.0);
                if let Kind::Text { style, .. } = &mut leaf.kind {
                    style.wrap = wrap;
                    style.max_lines = u16::from(cut);
                }
                leaf.layout.min_width = Dim::Px(0.0);
                leaf
            };
            let id = match c {
                C::Fit => {
                    st.shrink = 0.0;
                    let id = cell(&mut t, st, true);
                    add(&mut t, id, &format!("{key}/t"), leaf(false, true));
                    id
                }
                C::Cut | C::Wrap => {
                    st.grow = 1.0;
                    st.width = Dim::Px(0.0);
                    let id = cell(&mut t, st, false);
                    add(
                        &mut t,
                        id,
                        &format!("{key}/t"),
                        leaf(matches!(c, C::Wrap), matches!(c, C::Cut)),
                    );
                    id
                }
                C::Fixed(w) => {
                    st.width = Dim::Px(*w);
                    st.shrink = 0.0;
                    let id = cell(&mut t, st, false);
                    add(&mut t, id, &format!("{key}/t"), leaf(false, true));
                    id
                }
                C::Badge => {
                    st.grow = 1.0;
                    st.width = Dim::Px(0.0);
                    let id = cell(&mut t, st, false);
                    if i > 0 {
                        add(&mut t, id, &format!("{key}/b"), boxed(px(60.0, 16.0)));
                    }
                    id
                }
            };
            line.push(id);
        }
        cells.push(line);
    }
    Tab {
        tree: t,
        cells,
        table,
    }
}

fn xs(l: &gogo_ui_layout::Laid, cells: &[Vec<NodeId>], col: usize) -> Vec<(f64, f64)> {
    cells
        .iter()
        .map(|r| (rect(l, r[col]).0, rect(l, r[col]).2))
        .collect()
}

fn same(v: &[(f64, f64)]) -> bool {
    v.windows(2).all(|w| w[0] == w[1])
}

const NAMES: [&[&str]; 3] = [
    &["Build", "Date"],
    &["2.51", "now"],
    &["2.5_RedModFix", "then"],
];

#[test]
fn two_fit_columns_both_fit_and_both_give_way() {
    let rows: &[&[&str]] = &[
        &["A", "B", "T"],
        &["x", "yy", "t"],
        &["a_much_longer_value", "another_long_value", "t"],
    ];
    let cols = [C::Fit, C::Fit, C::Cut];
    let wide = tab(false, Some(700.0), false, &cols, rows);
    let l = lay(&wide.tree, 800.0, 400.0);
    for j in 0..2 {
        assert!(same(&xs(&l, &wide.cells, j)), "column {j} lines up");
    }
    assert!(
        !l.text(wide.tree.children(wide.cells[2][0])[0])
            .expect("text")
            .is_truncated()
    );
    let narrow = tab(false, Some(200.0), false, &cols, rows);
    let l = lay(&narrow.tree, 800.0, 400.0);
    let right = |c: NodeId| rect(&l, c).0 + rect(&l, c).2;
    for r in &narrow.cells {
        assert!(
            right(r[1]) <= rect(&l, r[2]).0 + 0.5,
            "{:?}",
            xs(&l, &narrow.cells, 1)
        );
        assert!(right(r[2]) <= 200.5);
    }
    assert!(
        l.text(narrow.tree.children(narrow.cells[2][1])[0])
            .expect("text")
            .is_truncated()
    );
}

#[test]
fn a_table_with_only_a_header_or_no_rows_lays_out() {
    let head = tab(
        false,
        Some(300.0),
        false,
        &[C::Fit, C::Cut],
        &[&["Build", "Date"]],
    );
    let l = lay(&head.tree, 800.0, 400.0);
    assert!(rect(&l, head.cells[0][0]).2 > 20.0);
    let empty = tab(false, Some(300.0), false, &[C::Fit, C::Cut], &[]);
    let l = lay(&empty.tree, 800.0, 400.0);
    assert!(rect(&l, empty.table).2 > 0.0);
}

#[test]
fn a_table_narrower_than_its_titles_shrinks_the_fit_columns_together() {
    let cols = [C::Fit, C::Fit, C::Fixed(50.0)];
    let rows: &[&[&str]] = &[
        &["Build title", "Date title", "S"],
        &["2.5_RedModFix", "2023-11-13", "1"],
    ];
    let t = tab(false, Some(90.0), false, &cols, rows);
    let l = lay(&t.tree, 800.0, 400.0);
    for r in &t.cells {
        let end = rect(&l, r[2]).0 + rect(&l, r[2]).2;
        assert!(end <= 90.5, "{end}");
        assert!(rect(&l, r[0]).2 >= 0.0 && rect(&l, r[1]).2 >= 0.0);
        assert!(rect(&l, r[0]).0 + rect(&l, r[0]).2 <= rect(&l, r[1]).0 + 0.5);
    }
    // The header is cut like the rest.
    assert!(
        l.text(t.tree.children(t.cells[0][0])[0])
            .expect("text")
            .is_truncated()
    );
}

#[test]
fn a_fit_cell_that_grows_keeps_the_width_it_was_given() {
    let cols = [C::Fit, C::Cut];
    let rows: &[&[&str]] = &[&["Build", "Date"], &["2.51", "now"]];
    let plain = tab(false, Some(400.0), false, &cols, rows);
    let want = rect(&lay(&plain.tree, 800.0, 400.0), plain.cells[1][0]).2;
    let mut grown = tab(false, Some(400.0), false, &cols, rows);
    for r in &grown.cells.clone() {
        grown.tree.node_mut(r[0]).expect("cell").layout.grow = 1.0;
    }
    let l = lay(&grown.tree, 800.0, 400.0);
    for r in &grown.cells {
        assert_eq!(rect(&l, r[0]).2, want);
    }
}

#[test]
fn rows_in_a_body_box_line_up_like_rows_of_the_table() {
    let cols = [C::Fit, C::Cut];
    let t = tab(false, Some(400.0), true, &cols, &NAMES);
    let l = lay(&t.tree, 800.0, 400.0);
    assert!(same(&xs(&l, &t.cells, 0)), "{:?}", xs(&l, &t.cells, 0));
    assert!(rect(&l, t.cells[2][0]).2 > rect(&l, t.cells[1][0]).2 - 0.5);
}

#[test]
fn a_badge_column_keeps_its_content_and_nothing_sticks_out_of_the_table() {
    let cols = [C::Fit, C::Badge];
    let rows: &[&[&str]] = &[
        &["Build", ""],
        &["2.5_RedModFix_and_a_name_that_is_far_too_long", ""],
    ];
    let t = tab(false, Some(180.0), false, &cols, rows);
    let l = lay(&t.tree, 800.0, 400.0);
    for r in &t.cells[1..] {
        let b = t.tree.children(r[1])[0];
        let (cell, boxed) = (rect(&l, r[1]), rect(&l, b));
        assert!(boxed.0 + boxed.2 <= 180.5, "{boxed:?}");
        assert!(
            boxed.0 + boxed.2 <= cell.0 + cell.2 + 0.5,
            "{boxed:?} in {cell:?}"
        );
        assert!(boxed.2 >= 59.5);
    }
}

#[test]
fn a_sharing_column_with_wrapping_text_keeps_its_whole_text() {
    let cols = [C::Fit, C::Wrap];
    let rows: &[&[&str]] = &[
        &["Build", "Note"],
        &[
            "2.5_RedModFix_and_a_name_that_is_far_too_long",
            "short note",
        ],
    ];
    let t = tab(false, Some(260.0), false, &cols, rows);
    let l = lay(&t.tree, 800.0, 400.0);
    let note = t.tree.children(t.cells[1][1])[0];
    let tl = l.text(note).expect("text");
    assert!(!tl.is_truncated());
    assert!(
        f64::from(tl.width()) <= rect(&l, t.cells[1][1]).2,
        "the note fits its cell"
    );
    assert!(
        l.text(t.tree.children(t.cells[1][0])[0])
            .expect("text")
            .is_truncated()
    );
}

#[test]
fn a_table_in_a_shrink_to_fit_parent_is_not_made_wider_by_a_fit_column() {
    let cols = [C::Fit, C::Fixed(80.0)];
    let rows: &[&[&str]] = &[
        &["Build", "Size"],
        &["2.5_RedModFix_and_a_name_that_is_far_too_long", "1 GB"],
    ];
    let t = tab(true, None, false, &cols, rows);
    let l = lay(&t.tree, 800.0, 400.0);
    assert!(rect(&l, t.table).2 < 200.0, "{:?}", rect(&l, t.table));
    for r in &t.cells {
        assert!(rect(&l, r[0]).0 + rect(&l, r[0]).2 <= rect(&l, r[1]).0 + 0.5);
    }
}
