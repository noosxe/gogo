//! The app's own error panel (design 25 §8): why the skin on screen is not the one on
//! disk, or why a route does not draw. It is drawn over the skin and uses nothing of it.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use gogo_ui_interact::{Layer, LayerId, LayerKind};
use gogo_ui_ir::{
    Color, Dim, Kind, LayoutStyle, Node, Paint, Position, Sides, TextStyle, Tree, TreeError,
};
use gogo_ui_layout::{Laid, LayoutError, Scroll, Viewport, layout};
use gogo_ui_scene::{DisplayList, SceneState, build};
use gogo_ui_text::FontSet;

use crate::colors::Colors;

/// The most lines shown; the rest are counted.
const LINES: usize = 8;

/// Why the panel could not be drawn.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PanelError {
    #[error(transparent)]
    Tree(#[from] TreeError),
    #[error(transparent)]
    Layout(#[from] LayoutError),
}

fn text(line: &str, size: f32, color: Color) -> Node {
    let style = TextStyle {
        size,
        color,
        wrap: true,
        max_lines: 2,
        ..TextStyle::default()
    };
    Node::new(Kind::Text {
        text: line.to_owned(),
        style,
    })
}

/// The panel, laid out over a window: drawn over the skin, and while it is up the only
/// layer that takes input (an alert, so a screen reader hears it).
pub(crate) struct Panel {
    tree: Tree,
    laid: Laid,
    /// A different set of errors is a different screen.
    id: LayerId,
}

impl Panel {
    /// The panel along the bottom of a window of `width` by `height` logical px.
    pub(crate) fn new(
        fonts: &mut FontSet,
        size: impl Into<Viewport>,
        heading: &str,
        lines: &[String],
        colors: &Colors,
    ) -> Result<Panel, PanelError> {
        Panel::styled(
            fonts,
            size.into(),
            (heading, colors.panel_heading),
            (colors.panel, colors.text),
            lines,
        )
    }

    /// The app's "Loading" screen and its like: while it is up nothing under it
    /// takes input.
    pub(crate) fn waiting(
        fonts: &mut FontSet,
        size: impl Into<Viewport>,
        heading: &str,
        colors: &Colors,
    ) -> Result<Panel, PanelError> {
        Panel::styled(
            fonts,
            size.into(),
            (heading, colors.text),
            (colors.quiet, colors.text),
            &[],
        )
    }

    /// A layer that draws nothing and holds no text to lay out, for when no panel can
    /// be built: it only takes the input, and tells assistive technology `heading`.
    pub(crate) fn bare(fonts: &mut FontSet, heading: &str) -> Result<Panel, PanelError> {
        let mut root = Node::new(Kind::Box);
        root.a11y.name = Some(heading.to_owned());
        let tree = Tree::new("panel", root);
        let laid = layout(&tree, fonts, Viewport::new(1.0, 1.0), &Scroll::none())?;
        let mut hasher = DefaultHasher::new();
        ("bare panel", heading).hash(&mut hasher);
        Ok(Panel {
            tree,
            laid,
            id: LayerId(hasher.finish()),
        })
    }

    fn styled(
        fonts: &mut FontSet,
        view: Viewport,
        (heading, colour): (&str, Color),
        (background, body): (Color, Color),
        lines: &[String],
    ) -> Result<Panel, PanelError> {
        let mut root = Node::new(Kind::Box);
        root.layout.width = Dim::Px(view.width);
        root.layout.height = Dim::Px(view.height);
        root.a11y.name = Some(heading.to_owned());
        let mut tree = Tree::new("panel", root);

        let mut style = LayoutStyle::default();
        style.position = Position::Absolute;
        style.inset = Sides {
            top: Dim::Auto,
            right: Dim::Px(view.safe_x),
            bottom: Dim::Px(view.safe_y),
            left: Dim::Px(view.safe_x),
        };
        style.row_gap = 6.0;
        style.padding = Sides {
            top: 14.0,
            right: 18.0,
            bottom: 14.0,
            left: 18.0,
        };
        let mut panel = Node::new(Kind::Box);
        panel.layout = style;
        panel.paint = Paint::solid(background);
        let root = tree.root();
        let panel = tree.add_child(root, "panel/box", panel)?;

        tree.add_child(panel, "panel/heading", text(heading, 15.0, colour))?;
        for (i, line) in lines.iter().take(LINES).enumerate() {
            tree.add_child(panel, format!("panel/{i}"), text(line, 13.0, body))?;
        }
        if lines.len() > LINES {
            let more = format!("and {} more", lines.len() - LINES);
            tree.add_child(panel, "panel/more", text(&more, 13.0, body))?;
        }

        let laid = layout(&tree, fonts, view, &Scroll::none())?;
        let mut hasher = DefaultHasher::new();
        ("panel", heading, lines).hash(&mut hasher);
        Ok(Panel {
            tree,
            laid,
            id: LayerId(hasher.finish()),
        })
    }

    pub(crate) fn layer(&self) -> Layer<'_> {
        Layer::new(self.id, LayerKind::Alert, &self.tree, &self.laid)
    }

    /// The tree, for tests.
    #[cfg(test)]
    pub(crate) fn tree(&self) -> &Tree {
        &self.tree
    }

    /// Adds the panel's drawing to `list`.
    pub(crate) fn draw(&self, list: &mut DisplayList) {
        // The root paints nothing, so building adds the panel's ops alone.
        list.ops
            .extend(build(&self.tree, &self.laid, &SceneState::new()).ops);
    }
}

#[cfg(test)]
impl PanelError {
    /// Any failure to build, for the test that needs one.
    pub(crate) fn broken() -> PanelError {
        let mut tree = Tree::new("broken", Node::new(Kind::Box));
        let root = tree.root();
        let _ = tree.add_child(root, "twice", Node::new(Kind::Box));
        match tree.add_child(root, "twice", Node::new(Kind::Box)) {
            Err(e) => e.into(),
            Ok(_) => panic!("a repeated key was taken"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogo_ui_scene::Op;

    #[test]
    fn the_panel_is_added_over_what_is_there() {
        let tree = Tree::new("empty", Node::new(Kind::Box));
        let mut fonts = FontSet::bundled();
        let laid = layout(
            &tree,
            &mut fonts,
            Viewport::new(400.0, 300.0),
            &Scroll::none(),
        )
        .expect("lays out");
        let mut list = build(&tree, &laid, &SceneState::new());
        let before = list.ops.len();
        let lines: Vec<String> = (0..12).map(|i| format!("finding {i}")).collect();
        Panel::new(
            &mut fonts,
            (400.0, 300.0),
            "Broken",
            &lines,
            &crate::colors::DARK,
        )
        .expect("lays out")
        .draw(&mut list);
        assert!(list.ops.len() > before);
        let drawn = &list.ops[before..];
        assert!(
            matches!(drawn.first(), Some(Op::Fill { .. })),
            "background first"
        );
        // Heading, the lines that fit and the "and 4 more" line.
        let runs = drawn
            .iter()
            .filter(|op| matches!(op, Op::Glyphs { .. }))
            .count();
        assert!(runs >= 10, "{runs}");
        // The panel has no images, so no image ids can clash.
        assert!(list.images.is_empty());
    }
}
