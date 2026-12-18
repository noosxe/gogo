//! IR → taffy → boxes (design 24 §2).

use gogo_ui_ir::{Dim, Direction, Display, Kind, NodeId, Role, Tree};
use gogo_ui_text::{FontSet, TextLayout};
use taffy::prelude::{AvailableSpace, Size, TaffyTree};
use taffy::{Layout as TaffyLayout, NodeId as TaffyId};

use crate::laid::{Laid, Placed, Rect, Scroll, ScrollBox};
use crate::style::style;

/// The window's size in logical px, and the margin to keep clear of its edges. Build it
/// with [`Viewport::new`]: more fields may follow.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Viewport {
    /// Width in logical px.
    pub width: f32,
    /// Height in logical px.
    pub height: f32,
    /// The safe area's margin at the left and at the right, in logical px (design 26
    /// §6.3).
    pub safe_x: f32,
    /// The safe area's margin at the top and at the bottom.
    pub safe_y: f32,
}

impl Viewport {
    /// A viewport of this size.
    pub const fn new(width: f32, height: f32) -> Viewport {
        Viewport {
            width,
            height,
            safe_x: 0.0,
            safe_y: 0.0,
        }
    }

    /// With a safe area: the root still fills the window, so its background reaches the
    /// edges, and what it lays out in flow keeps this far from them. Boxes placed
    /// absolutely go where they say.
    #[must_use]
    pub const fn with_safe_area(mut self, x: f32, y: f32) -> Viewport {
        self.safe_x = x;
        self.safe_y = y;
        self
    }
}

impl From<(f32, f32)> for Viewport {
    /// A window of this width and height, with no safe area.
    fn from((width, height): (f32, f32)) -> Viewport {
        Viewport::new(width, height)
    }
}

/// Why a layout pass was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LayoutError {
    /// The viewport is not a finite, non-negative size.
    #[error("the viewport must be finite and not negative")]
    BadViewport,
    /// A length in a node's layout or paint is NaN or infinite.
    #[error("node `{key}`: {field} is not a finite number")]
    NotFinite {
        /// The node's key.
        key: String,
        /// What is not finite, in words.
        field: &'static str,
    },
    /// The tree is nested deeper than [`MAX_DEPTH`]. taffy recurses once per level, so a
    /// deeper tree could overflow the stack.
    #[error("the tree is nested deeper than {MAX_DEPTH} levels")]
    TooDeep,
    /// taffy refused the tree or the pass; its message.
    #[error("the layout solver failed: {0}")]
    Solver(String),
}

impl From<taffy::TaffyError> for LayoutError {
    fn from(e: taffy::TaffyError) -> Self {
        LayoutError::Solver(e.to_string())
    }
}

/// No clip at all.
const EVERYWHERE: Rect = Rect::new(
    f64::NEG_INFINITY,
    f64::NEG_INFINITY,
    f64::INFINITY,
    f64::INFINITY,
);

/// The deepest nesting `layout` accepts (the root is level 1). The skin loader allows far
/// less (design 27 §8); this bounds hand-built trees, where about a thousand levels
/// overflow the stack inside taffy.
pub const MAX_DEPTH: usize = 128;

/// Slack added to a text node's final width before it is broken again, so a line that
/// measured exactly this wide never wraps on rounding.
const SLACK: f32 = 0.5;

/// Lays out `tree` in `viewport`: the root fills it, and every other box follows from the
/// nodes' [`LayoutStyle`](gogo_ui_ir::LayoutStyle). `scroll` moves the content of the
/// scroll containers it names.
///
/// # Errors
/// [`LayoutError::TooDeep`] past [`MAX_DEPTH`] levels, [`LayoutError::BadViewport`], [`LayoutError::NotFinite`] for a NaN or infinite length,
/// or [`LayoutError::Solver`] if taffy fails.
pub fn layout(
    tree: &Tree,
    fonts: &mut FontSet,
    viewport: Viewport,
    scroll: &Scroll,
) -> Result<Laid, LayoutError> {
    let ok = |v: f32| v.is_finite() && v >= 0.0;
    let sizes = [
        viewport.width,
        viewport.height,
        viewport.safe_x,
        viewport.safe_y,
    ];
    if !sizes.into_iter().all(ok) {
        return Err(LayoutError::BadViewport);
    }
    let n = tree.len();
    let ids: Vec<NodeId> = nodes_by_index(tree);
    let mut depth = vec![0usize; n];
    for &id in &ids {
        let d = tree.parent(id).map_or(1, |p| depth[p.index()] + 1);
        if d > MAX_DEPTH {
            return Err(LayoutError::TooDeep);
        }
        depth[id.index()] = d;
    }

    // Shape the text leaves once; taffy's measure breaks them at the widths it asks for.
    let mut texts: Vec<Option<TextLayout>> = (0..n).map(|_| None).collect();
    for &id in &ids {
        if let Some(node) = tree.get(id)
            && let Kind::Text { text, style } = &node.kind
        {
            texts[id.index()] = Some(fonts.layout(text, style));
        }
    }

    // A table column that asks to fit its content (design 27 §5.4) needs two passes of the
    // tree: the first, with those columns out of the way, gives the table its room and the
    // other columns their sizes; the second runs with the fit columns set. A tree without
    // one is solved once.
    let tables = if tree
        .iter()
        .any(|id| tree.get(id).is_some_and(|n| n.layout.fit_col))
    {
        fit_tables(tree)
    } else {
        Vec::new()
    };
    let mut sizes: Vec<Option<Sized>> = vec![None; n];
    if !tables.is_empty() {
        first_pass(tree, &tables, &mut sizes);
    }
    let (mut solver, mut taffy_ids) = solve(tree, &ids, &mut texts, viewport, &sizes)?;
    if !tables.is_empty() {
        sizes = vec![None; n];
        fit_columns(tree, &tables, &solver, &taffy_ids, &mut texts, &mut sizes);
        (solver, taffy_ids) = solve(tree, &ids, &mut texts, viewport, &sizes)?;
    }

    // Absolute boxes: each node sits at its parent's origin plus its own location, less the
    // parent's scroll. Parents come first, so a parent's box is final when a child needs it.
    let mut placed: Vec<Option<Placed>> = (0..n).map(|_| None).collect();
    let mut shift: Vec<(f64, f64)> = vec![(0.0, 0.0); n];
    let mut child_clip: Vec<Rect> = vec![EVERYWHERE; n];
    for &id in &ids {
        let Some(tid) = taffy_ids[id.index()] else {
            continue;
        };
        let l: &TaffyLayout = solver.layout(tid)?;
        let parent = tree.parent(id);
        let (px, py) = match parent.and_then(|p| placed[p.index()].as_ref().map(|pp| (p, pp))) {
            Some((p, pp)) => {
                let (sx, sy) = shift[p.index()];
                (pp.rect.x0 - sx, pp.rect.y0 - sy)
            }
            None => (0.0, 0.0),
        };
        let x0 = px + f64::from(l.location.x);
        let y0 = py + f64::from(l.location.y);
        let rect = Rect::new(
            x0,
            y0,
            x0 + f64::from(l.size.width),
            y0 + f64::from(l.size.height),
        );
        let content = Rect::new(
            rect.x0 + f64::from(l.padding.left + l.border.left),
            rect.y0 + f64::from(l.padding.top + l.border.top),
            (rect.x1 - f64::from(l.padding.right + l.border.right)).max(rect.x0),
            (rect.y1 - f64::from(l.padding.bottom + l.border.bottom)).max(rect.y0),
        );
        // A scroll container clips its descendants to the part of itself that is seen.
        let inherited = parent.map_or(EVERYWHERE, |p| child_clip[p.index()]);
        let visible = rect.intersect(&inherited);
        let spec = tree.get(id).and_then(|n| n.scroll.as_ref());
        let given = scroll.get(id);
        let mut clip = rect;
        let mut scroll_box = None;
        if let Some(spec) = spec {
            let gutter = f64::from(l.scrollbar_size.width);
            let x0 = rect.x0 + f64::from(l.border.left);
            let y0 = rect.y0 + f64::from(l.border.top);
            let viewport = Rect::new(
                x0,
                y0,
                (rect.x1 - f64::from(l.border.right) - gutter).max(x0),
                (rect.y1 - f64::from(l.border.bottom)).max(y0),
            );
            let made = ScrollBox::new(
                given.map_or(0.0, |(_, y)| f64::from(y)),
                f64::from(l.scroll_height()),
                viewport,
                gutter.min(f64::from(spec.width)),
            );
            shift[id.index()] = (0.0, made.offset);
            clip = viewport;
            scroll_box = Some(made);
        } else if let Some((sx, sy)) = given {
            shift[id.index()] = (f64::from(sx), f64::from(sy));
        }
        // An item of a virtualised list has a fixed height: what overflows it is cut, so
        // it never lies over the next one.
        let cut = tree.get(id).is_some_and(|n| n.item.is_some()) && l.scroll_height() > 0.5;
        let clips = spec.is_some() || given.is_some() || cut;
        child_clip[id.index()] = if clips {
            clip.intersect(&inherited)
        } else {
            inherited
        };
        let text = texts[id.index()].take().map(|mut t| {
            t.ellipsize(fonts, Some(content.width() as f32 + SLACK));
            t
        });
        placed[id.index()] = Some(Placed {
            rect,
            content,
            visible,
            text,
            clip,
            scroll: scroll_box,
            clips,
            parent,
        });
    }

    let placed: Vec<Placed> = placed
        .into_iter()
        .collect::<Option<_>>()
        .ok_or_else(|| LayoutError::Solver("a node was not placed".into()))?;
    let order: Vec<NodeId> = tree.iter().collect();
    let hits = hit_order(tree, &order);
    Ok(Laid {
        placed,
        order,
        hits,
        width: viewport.width,
        height: viewport.height,
    })
}

/// `order` with the lifted subtrees (`AppPart::lifted`) last, as the scene draws them
/// (design 28 §1): a press goes to what is drawn on top.
fn hit_order(tree: &Tree, order: &[NodeId]) -> Vec<NodeId> {
    let mut lifted = vec![false; order.iter().map(|id| id.index() + 1).max().unwrap_or(0)];
    let (mut page, mut over) = (Vec::with_capacity(order.len()), Vec::new());
    for &id in order {
        let own = tree
            .get(id)
            .is_some_and(|n| matches!(n.drawn_by, gogo_ui_ir::DrawnBy::App(p) if p.lifted));
        let above = tree.parent(id).is_some_and(|p| lifted[p.index()]);
        lifted[id.index()] = own || above;
        if lifted[id.index()] {
            over.push(id);
        } else {
            page.push(id);
        }
    }
    page.extend(over);
    page
}

/// The tree's nodes in insertion order (parents before children).
fn nodes_by_index(tree: &Tree) -> Vec<NodeId> {
    let mut v: Vec<NodeId> = tree.iter().collect();
    v.sort_by_key(|id| id.index());
    v
}

/// One taffy pass over the tree: its solver and the taffy node of every node. `sizes`
/// overrides a node's width where it is `Some` (the passes of a fit column).
fn solve(
    tree: &Tree,
    ids: &[NodeId],
    texts: &mut [Option<TextLayout>],
    viewport: Viewport,
    sizes: &[Option<Sized>],
) -> Result<(TaffyTree<usize>, Vec<Option<TaffyId>>), LayoutError> {
    let n = tree.len();
    // Children are created before their parents: the arena keeps parents before children
    // in insertion order, so walking it backwards visits every child first. A taffy node
    // is made once with its children and never re-parented (`add_child` on an attached
    // node panics later).
    let mut solver: TaffyTree<usize> = TaffyTree::with_capacity(n);
    let mut taffy_ids: Vec<Option<TaffyId>> = vec![None; n];
    for &id in ids.iter().rev() {
        let Some(node) = tree.get(id) else {
            return Err(LayoutError::Solver("a node vanished from its tree".into()));
        };
        let key = tree.key(id).unwrap_or_default();
        let mut st = style(key, node)?;
        match sizes[id.index()] {
            Some(Sized::Px(w)) => {
                st.size.width = taffy::Dimension::length(w);
                st.flex_grow = 0.0;
                st.flex_shrink = 0.0;
            }
            Some(Sized::Content) => {
                st.size.width = taffy::Dimension::auto();
                st.flex_grow = 0.0;
                st.flex_shrink = 0.0;
            }
            None => {}
        }
        if id == tree.root() {
            // The root is the window: it fills the viewport whatever its own style says.
            st.size = Size {
                width: taffy::Dimension::length(viewport.width),
                height: taffy::Dimension::length(viewport.height),
            };
            st.margin = taffy::Rect::zero();
            let pad = |own: f32, safe: f32| taffy::LengthPercentage::length(own + safe);
            let own = node.layout.padding;
            st.padding = taffy::Rect {
                left: pad(own.left, viewport.safe_x),
                right: pad(own.right, viewport.safe_x),
                top: pad(own.top, viewport.safe_y),
                bottom: pad(own.bottom, viewport.safe_y),
            };
            st.position = taffy::Position::Relative;
        }
        // What a column scrolls keeps its height: squeezing it to fit would leave
        // nothing to scroll to.
        if tree.parent(id).and_then(|p| tree.get(p)).is_some_and(|p| {
            p.scroll.is_some()
                && p.layout.display == Display::Flex
                && p.layout.direction == Direction::Column
        }) {
            st.flex_shrink = 0.0;
        }
        let made = if texts[id.index()].is_some() {
            solver.new_leaf_with_context(st, id.index())?
        } else {
            let kids: Vec<TaffyId> = tree
                .children(id)
                .iter()
                .filter_map(|c| taffy_ids[c.index()])
                .collect();
            if kids.len() != tree.children(id).len() {
                return Err(LayoutError::Solver(
                    "a child was built after its parent".into(),
                ));
            }
            solver.new_with_children(st, &kids)?
        };
        taffy_ids[id.index()] = Some(made);
    }
    let root = taffy_ids[tree.root().index()]
        .ok_or_else(|| LayoutError::Solver("the tree has no root".into()))?;

    solver.compute_layout_with_measure(
        root,
        Size {
            width: AvailableSpace::Definite(viewport.width),
            height: AvailableSpace::Definite(viewport.height),
        },
        |inputs, _id, ctx, st| {
            let Some(&mut ti) = ctx else {
                return taffy::compute_leaf_layout(inputs, st, |_, _| 0.0, |_, _| Size::ZERO);
            };
            let text = texts.get_mut(ti).and_then(Option::as_mut);
            taffy::compute_leaf_layout(
                inputs,
                st,
                |_, _| 0.0,
                |known, avail| {
                    let Some(t) = text else { return Size::ZERO };
                    let max = match (known.width, avail.width) {
                        (Some(w), _) => Some(w),
                        (None, AvailableSpace::Definite(w)) => Some(w),
                        (None, AvailableSpace::MinContent) => Some(0.0),
                        (None, AvailableSpace::MaxContent) => None,
                    };
                    t.break_lines(max);
                    let (w, h) = t.size();
                    Size {
                        width: known.width.unwrap_or(w.ceil()),
                        height: known.height.unwrap_or(h.ceil()),
                    }
                },
            )
        },
    )?;
    Ok((solver, taffy_ids))
}

/// How a pass sizes a table cell, where it is not as its own style says.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sized {
    /// This wide, and it does not shrink.
    Px(f32),
    /// As wide as its content, and no wider: how the first pass measures a column that
    /// cannot cut its content.
    Content,
}

/// What a column does to its table's width.
#[derive(Debug, Clone, Copy)]
enum ColKind {
    /// `fit`: as wide as its widest cell, as far as the room allows.
    Fit,
    /// A width in px.
    Fixed(f32),
    /// Shares what is left.
    Share,
}

struct Col {
    kind: ColKind,
    /// The column's cell in each row, the header's first.
    cells: Vec<NodeId>,
}

/// A table with a fit column: its header row and its columns.
struct FitTable {
    head: NodeId,
    cols: Vec<Col>,
}

#[cfg(test)]
thread_local! {
    /// Children read to find the cells of a table, for the test that holds the work to
    /// the size of the table.
    static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The `Cell` children of a row.
fn row_cells(tree: &Tree, row: NodeId) -> Vec<NodeId> {
    #[cfg(test)]
    READS.with(|r| r.set(r.get() + tree.children(row).len()));
    tree.children(row)
        .iter()
        .copied()
        .filter(|&c| tree.get(c).is_some_and(|n| n.a11y.role == Role::Cell))
        .collect()
}

/// The rows of a table: its `Row` children, and the ones inside a body box that holds the
/// drawn window of a virtualised table (two levels, never deeper).
fn table_rows(tree: &Tree, table: NodeId) -> Vec<NodeId> {
    let is = |id: NodeId, role: Role| tree.get(id).is_some_and(|n| n.a11y.role == role);
    let mut rows = Vec::new();
    for &c in tree.children(table) {
        if is(c, Role::Row) {
            rows.push(c);
        } else {
            rows.extend(
                tree.children(c)
                    .iter()
                    .copied()
                    .filter(|&g| is(g, Role::Row)),
            );
        }
    }
    rows
}

/// The tables that have a fit column, each read once: the cells are gathered by column, so
/// everything after is linear in the cells the tree holds.
fn fit_tables(tree: &Tree) -> Vec<FitTable> {
    let mut out = Vec::new();
    for table in tree.iter() {
        if tree.get(table).is_none_or(|n| n.a11y.role != Role::Table) {
            continue;
        }
        let rows = table_rows(tree, table);
        let Some((&head, _)) = rows.split_first() else {
            continue;
        };
        let head_cells = row_cells(tree, head);
        let mut cols: Vec<Col> = head_cells
            .iter()
            .map(|&c| {
                let l = tree.get(c).map(|n| &n.layout);
                let kind = match l {
                    Some(l) if l.fit_col => ColKind::Fit,
                    Some(l) if l.grow <= 0.0 && matches!(l.width, Dim::Px(w) if w.is_finite()) => {
                        let Dim::Px(w) = l.width else { unreachable!() };
                        ColKind::Fixed(w.max(0.0))
                    }
                    _ => ColKind::Share,
                };
                Col {
                    kind,
                    cells: vec![c],
                }
            })
            .collect();
        if !cols.iter().any(|c| matches!(c.kind, ColKind::Fit)) {
            continue;
        }
        for &row in &rows[1..] {
            for (col, c) in cols.iter_mut().zip(row_cells(tree, row)) {
                col.cells.push(c);
            }
        }
        out.push(FitTable { head, cols });
    }
    out
}

/// A cell whose content ends in an ellipsis when it has no room: only text with a line
/// limit. Anything else is drawn whole, over its neighbour if need be.
fn cuttable(tree: &Tree, cell: NodeId) -> bool {
    let kids = tree.children(cell);
    !kids.is_empty()
        && kids.iter().all(|&k| {
            matches!(
                tree.get(k).map(|n| &n.kind),
                Some(Kind::Text { style, .. }) if style.max_lines > 0
            )
        })
}

/// What the first pass changes: a fit column takes no room, so a table whose width comes
/// from its content is not made wider by it, and a column that shares the rest and cannot
/// cut its content is as wide as it (all of it, descendants included), which is what the
/// second pass must leave it.
fn first_pass(tree: &Tree, tables: &[FitTable], sizes: &mut [Option<Sized>]) {
    for t in tables {
        for col in &t.cols {
            for &c in &col.cells {
                match col.kind {
                    ColKind::Fit => sizes[c.index()] = Some(Sized::Px(0.0)),
                    ColKind::Share if !cuttable(tree, c) => {
                        sizes[c.index()] = Some(Sized::Content);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Sets the width of the cells of the fit columns, from the first pass.
///
/// A fit column's need is its widest cell: the text measured whole, plus the cell's
/// padding and border. The table's room is its header row's width in the first pass. The
/// fixed columns, the gaps and what the sharing columns must keep (their title, and the
/// whole of any cell that cannot be cut) come first. When what is left holds every need,
/// each fit column gets its own; otherwise the fit columns give up what is over their
/// header's width, in proportion, and below that shrink together. Their text, header
/// included, is cut with an ellipsis at what they get. Work: the cells of the tables, a
/// few times over. A table nested in a cell takes its room from the first pass, so it
/// can be wider than the cell it ends up in, if that cell shrank.
fn fit_columns(
    tree: &Tree,
    tables: &[FitTable],
    solver: &TaffyTree<usize>,
    taffy_ids: &[Option<TaffyId>],
    texts: &mut [Option<TextLayout>],
    sizes: &mut [Option<Sized>],
) {
    let placed =
        |id: NodeId| -> Option<&TaffyLayout> { solver.layout(taffy_ids[id.index()]?).ok() };
    // A cell's whole width: its text as one line, other content as the first pass sized it.
    let whole = |cell: NodeId, texts: &mut [Option<TextLayout>]| -> f32 {
        let Some(l) = placed(cell) else { return 0.0 };
        let gap = tree.get(cell).map_or(0.0, |n| n.layout.column_gap);
        let kids = tree.children(cell);
        let mut w = l.padding.left + l.padding.right + l.border.left + l.border.right;
        for (i, &k) in kids.iter().enumerate() {
            w += match texts[k.index()].as_mut() {
                Some(t) => {
                    t.break_lines(None);
                    t.size().0.ceil()
                }
                None => placed(k).map_or(0.0, |kl| kl.size.width),
            };
            if i > 0 {
                w += gap;
            }
        }
        w
    };
    for t in tables {
        let Some(hl) = placed(t.head) else { continue };
        let gap = tree.get(t.head).map_or(0.0, |n| n.layout.column_gap);
        let room =
            hl.size.width - hl.padding.left - hl.padding.right - hl.border.left - hl.border.right;
        let mut fixed = 0.0f32;
        let mut need = vec![0.0f32; t.cols.len()];
        let mut floor = vec![0.0f32; t.cols.len()];
        for (j, col) in t.cols.iter().enumerate() {
            match col.kind {
                ColKind::Fit => {
                    for (r, &c) in col.cells.iter().enumerate() {
                        let w = whole(c, texts);
                        need[j] = need[j].max(w);
                        if r == 0 {
                            floor[j] = w;
                        }
                    }
                    floor[j] = floor[j].min(need[j]);
                }
                ColKind::Fixed(w) => fixed += w,
                ColKind::Share => {
                    // As wide as the first pass made what cannot be cut; a cell that
                    // can be cut keeps its padding and border, the least a box has.
                    let keep = col
                        .cells
                        .iter()
                        .filter_map(|&c| {
                            let l = placed(c)?;
                            Some(if cuttable(tree, c) {
                                l.padding.left + l.padding.right + l.border.left + l.border.right
                            } else {
                                l.size.width
                            })
                        })
                        .fold(0.0f32, f32::max);
                    fixed += keep;
                }
            }
        }
        let avail = (room - gap * (t.cols.len() as f32 - 1.0).max(0.0) - fixed).max(0.0);
        let total: f32 = need.iter().sum();
        let floors: f32 = floor.iter().sum();
        let given: Vec<f32> = if total <= avail {
            need
        } else if floors <= avail {
            let (excess, spare) = (total - avail, total - floors);
            need.iter()
                .zip(&floor)
                .map(|(&n, &f)| (n - excess * (n - f) / spare).floor().max(f))
                .collect()
        } else {
            floor
                .iter()
                .map(|&f| (f * avail / floors).floor().max(0.0))
                .collect()
        };
        for (col, &w) in t.cols.iter().zip(&given) {
            if matches!(col.kind, ColKind::Fit) {
                for &c in &col.cells {
                    sizes[c.index()] = Some(Sized::Px(w));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogo_ui_ir::{LayoutStyle, Node};

    /// The work to read a table's cells follows its size, not its columns squared: a skin
    /// is untrusted, and thousands of `col` lines fit in its size limit.
    #[test]
    fn reading_a_wide_table_is_linear_in_its_cells() {
        let (cols, rows) = (4000usize, 3usize);
        let mut t = Tree::new("root", Node::container());
        let mut table = Node::container();
        table.a11y.role = Role::Table;
        let root = t.root();
        let table = t.add_child(root, "table", table).expect("table");
        for r in 0..rows {
            let mut row = Node::container().with_layout(LayoutStyle::row());
            row.a11y.role = Role::Row;
            let row = t.add_child(table, format!("r{r}"), row).expect("row");
            for c in 0..cols {
                let mut st = LayoutStyle::row();
                st.fit_col = c % 2 == 0;
                let mut cell = Node::container().with_layout(st);
                cell.a11y.role = Role::Cell;
                t.add_child(row, format!("r{r}c{c}"), cell).expect("cell");
            }
        }
        READS.with(|r| r.set(0));
        let tables = fit_tables(&t);
        let reads = READS.with(std::cell::Cell::get);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].cols.len(), cols);
        assert!(
            reads <= rows * cols,
            "{reads} children read for {} cells",
            rows * cols
        );
        // The whole layout, the second pass included, finishes.
        let started = std::time::Instant::now();
        layout(
            &t,
            &mut FontSet::bundled(),
            Viewport::new(800.0, 600.0),
            &Scroll::none(),
        )
        .expect("layout");
        assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
    }
}
