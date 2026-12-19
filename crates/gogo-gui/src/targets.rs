//! The controls of the presented frame by name, for `scripts/gui-headless.sh` (fixture
//! builds only).
//!
//! With `--fixture` and `GOGO_GUI_TARGETS=<file>`, every presented frame that changed
//! what a screen reader would get rewrites `<file>`. A scenario then clicks a control by
//! its role and name instead of a pixel position read off one skin's screenshot.
//!
//! The lines come from the same [`A11yTree`] build the screen reader gets (a second
//! instance, so the real tree's ids are not touched): what a scenario finds is what is
//! announced. Each line holds only the layer kind, the role, the name, the visible box
//! and state flags: never a field's value.
//!
//! ```text
//! # gogo-gui targets 7
//! page<TAB>Button<TAB>Library<TAB>8<TAB>120<TAB>208<TAB>40<TAB>selected
//! ```
//!
//! Boxes are in window logical px (what `swaymsg seat - cursor set` takes): the layout
//! box times the big screen zoom, cut to what its scrolling ancestors show. A node
//! scrolled out of sight is left out. (Not the window's box: that is the page's, and the
//! inspector lays out beside it.)

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::PathBuf;

use gogo_ui_a11y::A11yTree;
use gogo_ui_interact::{Frame, Interaction, LayerKind};
use gogo_ui_shell::accesskit::{Node, NodeId, Rect, Role, Toggled, TreeUpdate};

/// The variable that names the file.
pub(crate) const ENV: &str = "GOGO_GUI_TARGETS";

/// Where to write, if anywhere: only with `--fixture`, never for a real account.
pub(crate) fn wanted(fixture: bool, var: Option<OsString>) -> Option<PathBuf> {
    var.filter(|v| fixture && !v.is_empty()).map(PathBuf::from)
}

/// The file and what was last written to it.
pub(crate) struct Targets {
    path: PathBuf,
    a11y: A11yTree,
    last: String,
    serial: u64,
}

impl Targets {
    pub(crate) fn at(path: PathBuf) -> Targets {
        Targets {
            path,
            a11y: A11yTree::new("targets"),
            last: String::new(),
            serial: 0,
        }
    }

    /// Rewrites the file for `frame` if what it lists changed. `zoom` is the big screen
    /// zoom, window logical px per layout px.
    pub(crate) fn write(&mut self, frame: &Frame<'_>, input: &Interaction, zoom: f64) {
        let update = self.a11y.update(frame, input, 1.0);
        let kinds: HashMap<_, _> = frame.layers.iter().map(|l| (l.id, l.kind)).collect();
        let body = lines(
            &update,
            |id| self.a11y.layer_of(id).and_then(|l| kinds.get(&l).copied()),
            zoom,
        );
        if body == self.last {
            return;
        }
        self.serial += 1;
        let text = format!("# gogo-gui targets {}\n{body}", self.serial);
        // Renamed into place, so a reader never sees half a file.
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let written = std::fs::File::create(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .and_then(|()| std::fs::rename(&tmp, &self.path));
        match written {
            Ok(()) => self.last = body,
            Err(e) => tracing::warn!(
                "could not write the targets file: {}",
                crate::core::log_line(&e.to_string())
            ),
        }
    }
}

fn layer_name(kind: LayerKind) -> &'static str {
    match kind {
        LayerKind::Page => "page",
        LayerKind::Overlay => "overlay",
        LayerKind::Dialog => "dialog",
        LayerKind::Alert => "alert",
        LayerKind::Popup => "popup",
        _ => "other",
    }
}

/// One line per named node with something showing, in reading order.
fn lines(update: &TreeUpdate, layer: impl Fn(NodeId) -> Option<LayerKind>, zoom: f64) -> String {
    let nodes: HashMap<NodeId, &Node> = update.nodes.iter().map(|(id, n)| (*id, n)).collect();
    let Some(root) = update.tree.as_ref().and_then(|t| nodes.get(&t.root)) else {
        return String::new();
    };
    let mut out = String::new();
    let mut walk = Walk {
        nodes: &nodes,
        layer: &layer,
        focus: update.focus,
        zoom,
        out: &mut out,
    };
    for &child in root.children() {
        walk.node(child, None);
    }
    out
}

struct Walk<'a, F> {
    nodes: &'a HashMap<NodeId, &'a Node>,
    layer: &'a F,
    focus: NodeId,
    zoom: f64,
    out: &'a mut String,
}

impl<F: Fn(NodeId) -> Option<LayerKind>> Walk<'_, F> {
    fn node(&mut self, id: NodeId, clip: Option<Rect>) {
        let Some(node) = self.nodes.get(&id).copied() else {
            return;
        };
        let shown = node.bounds().map(|b| clip.map_or(b, |c| b.intersect(c)));
        if let (Some(rect), Some(name), Some(kind)) = (shown, name(node), (self.layer)(id))
            && rect.width() > 0.0
            && rect.height() > 0.0
        {
            let z = self.zoom;
            let r = |v: f64| (v * z * 10.0).round() / 10.0;
            let mut line = format!(
                "{}\t{:?}\t{}\t{}\t{}\t{}\t{}\t",
                layer_name(kind),
                node.role(),
                clean(name),
                r(rect.x0),
                r(rect.y0),
                r(rect.width()),
                r(rect.height()),
            );
            let flags = [
                ("disabled", node.is_disabled()),
                ("toggled", node.toggled() == Some(Toggled::True)),
                ("selected", node.is_selected() == Some(true)),
                ("focused", id == self.focus),
                ("modal", node.is_modal()),
            ];
            let set: Vec<&str> = flags.iter().filter(|f| f.1).map(|f| f.0).collect();
            line.push_str(&set.join(","));
            line.push('\n');
            self.out.push_str(&line);
        }
        let inner = match (node.clips_children(), node.bounds()) {
            (true, Some(b)) => Some(clip.map_or(b, |c| b.intersect(c))),
            _ => clip,
        };
        for &child in node.children() {
            self.node(child, inner);
        }
    }
}

/// A control's name, or static text's text. Never a field's value.
fn name(node: &Node) -> Option<&str> {
    match node.role() {
        Role::Label => node.value(),
        Role::TextRun => None,
        _ => node.label(),
    }
    .filter(|n| !n.is_empty())
}

/// One line, one field: tabs and line breaks become spaces, the Unicode line and
/// paragraph separators too (they are not control characters, and a reader's
/// `splitlines` would split on them).
fn clean(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fixture_run_writes_targets() {
        let file = Some(OsString::from("/out/targets.tsv"));
        assert_eq!(wanted(false, file.clone()), None);
        assert_eq!(wanted(true, None), None);
        assert_eq!(wanted(true, Some(OsString::new())), None);
        assert_eq!(wanted(true, file), Some(PathBuf::from("/out/targets.tsv")));
    }

    fn node(role: Role, bounds: (f64, f64, f64, f64)) -> Node {
        let mut n = Node::new(role);
        n.set_bounds(Rect::new(bounds.0, bounds.1, bounds.2, bounds.3));
        n
    }

    #[test]
    fn lines_are_zoomed_cut_by_scrolling_and_hold_no_values() {
        let mut root = node(Role::Window, (0.0, 0.0, 100.0, 100.0));
        root.set_children(vec![NodeId(1), NodeId(5)]);
        let mut list = node(Role::ScrollView, (0.0, 0.0, 100.0, 50.0));
        list.set_label("List");
        list.set_clips_children();
        list.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);
        let mut shown = node(Role::Button, (10.0, 10.0, 30.0, 20.0));
        shown.set_label("Shown");
        shown.set_selected(true);
        let mut half = node(Role::Button, (10.0, 40.0, 30.0, 60.0));
        half.set_label("Half");
        half.set_disabled();
        let mut gone = node(Role::Button, (10.0, 70.0, 30.0, 80.0));
        gone.set_label("Gone");
        // Beside the page's box, as the inspector's panel is.
        let mut field = node(Role::TextInput, (120.0, 0.0, 160.0, 10.0));
        field.set_label("Token");
        field.set_value("secret-value");
        let update = TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), list),
                (NodeId(2), shown),
                (NodeId(3), half),
                (NodeId(4), gone),
                (NodeId(5), field),
            ],
            tree: Some(gogo_ui_shell::accesskit::TreeInfo::new(NodeId(0))),
            tree_id: gogo_ui_shell::accesskit::TreeId::ROOT,
            focus: NodeId(5),
        };
        let layer = |id: NodeId| {
            Some(if id == NodeId(5) {
                LayerKind::Dialog
            } else {
                LayerKind::Page
            })
        };
        assert_eq!(
            lines(&update, layer, 2.0),
            "page\tScrollView\tList\t0\t0\t200\t100\t\n\
             page\tButton\tShown\t20\t20\t40\t20\tselected\n\
             page\tButton\tHalf\t20\t80\t40\t20\tdisabled\n\
             dialog\tTextInput\tToken\t240\t0\t80\t20\tfocused\n"
        );
    }

    #[test]
    fn names_are_one_field() {
        assert_eq!(clean("Two\tlines\nhere"), "Two lines here");
        assert_eq!(clean("a\u{2028}b\u{2029}c\u{85}d"), "a b c d");
    }
}
