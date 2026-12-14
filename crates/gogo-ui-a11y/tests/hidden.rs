//! `a11y-hidden` (design 26 S14): a node the skin hides is left out only when a screen
//! reader loses nothing by it.

use accesskit_consumer::{NodeRef, Tree};
use gogo_ui_a11y::A11yTree;
use gogo_ui_interact::{Config, Frame, Interaction, Layer, LayerId, LayerKind};
use gogo_ui_ir::{A11y, ActionRef, Dim, LayoutStyle, Node, Role, Tree as IrTree};
use gogo_ui_layout::{Scroll, Viewport, layout};
use gogo_ui_text::FontSet;

fn sized(mut node: Node) -> Node {
    let mut style = LayoutStyle::default();
    style.width = Dim::Px(100.0);
    style.height = Dim::Px(20.0);
    node.layout = style;
    node
}

fn control(name: &str) -> Node {
    sized(Node::container())
        .with_a11y(A11y::control(Role::Button, name))
        .with_action(ActionRef::new(0))
}

/// A badge as the binder makes one: a named label, hidden.
fn badge(text: &str) -> Node {
    sized(Node::container()).with_a11y(A11y {
        role: Role::Label,
        name: Some(text.to_owned()),
        hidden: true,
        ..A11y::default()
    })
}

/// Every name and value a screen reader reads in a page of `nodes`, the `n`-th of which
/// is under the node `parents[n]` says (`None`: the page).
fn read(nodes: Vec<(Option<usize>, Node)>) -> Vec<String> {
    let mut tree = IrTree::new("root", sized(Node::container()));
    let mut ids = Vec::new();
    for (i, (parent, node)) in nodes.into_iter().enumerate() {
        let parent = parent.map_or(tree.root(), |p| ids[p]);
        ids.push(
            tree.add_child(parent, format!("n{i}"), node)
                .expect("added"),
        );
    }
    let laid = layout(
        &tree,
        &mut FontSet::bundled(),
        Viewport::new(800.0, 600.0),
        &Scroll::none(),
    )
    .expect("layout");
    let layers = [Layer::new(LayerId(1), LayerKind::Page, &tree, &laid).identity(&[1])];
    let frame = Frame { layers: &layers };
    let input = Interaction::new(Config::default());
    let update = A11yTree::new("window").update(&frame, &input, 1.0);
    let read = Tree::new(update, true);
    fn walk(node: NodeRef<'_>, out: &mut Vec<String>) {
        out.extend(node.label().or_else(|| node.value()));
        for child in node.children() {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(read.state().root(), &mut out);
    out
}

fn has(words: &[String], word: &str) -> bool {
    words.iter().any(|w| w == word)
}

#[test]
fn what_the_control_beside_says_is_hidden() {
    let menu = "More pages, Doctor warnings in 1 game";
    for text in ["1", "Doctor warnings", "(1)", "more PAGES"] {
        let before = read(vec![(None, control(menu)), (None, badge(text))]);
        assert!(!has(&before, text), "{before:?}");
        assert!(has(&before, menu), "{before:?}");
        let after = read(vec![(None, badge(text)), (None, control(menu))]);
        assert!(!has(&after, text), "{after:?}");
    }
    // The sibling may hold the one control, as a lamp over a key does.
    let held = read(vec![
        (None, sized(Node::container())),
        (Some(0), control(menu)),
        (None, badge("1")),
    ]);
    assert!(!has(&held, "1"), "{held:?}");
}

#[test]
fn what_no_control_beside_says_is_still_read() {
    for (text, name) in [
        ("2", "Doctor warnings in 1 game"),
        // Whole words only.
        ("1", "Doctor warnings in 12 games"),
        ("warning", "Doctor warnings"),
        ("50%", "50 games"),
        // Punctuation alone is never taken as said.
        ("!", "Attention !"),
    ] {
        let words = read(vec![(None, control(name)), (None, badge(text))]);
        assert!(has(&words, text), "{name}: {words:?}");
    }
    // Not beside: something stands between.
    let apart = read(vec![
        (None, control("Updates 1")),
        (None, sized(Node::text("and"))),
        (None, badge("1")),
    ]);
    assert!(has(&apart, "1"), "{apart:?}");
    // Two controls in the sibling: which one it goes with is unknown.
    let two = read(vec![
        (None, sized(Node::container())),
        (Some(0), control("Updates 1")),
        (Some(0), control("Queue")),
        (None, badge("1")),
    ]);
    assert!(has(&two, "1"), "{two:?}");
    // Text beside is no control.
    let text = read(vec![(None, sized(Node::text("1"))), (None, badge("1"))]);
    assert_eq!(text.iter().filter(|w| *w == "1").count(), 2, "{text:?}");
}

#[test]
fn a_picture_with_no_name_is_hidden_and_a_named_one_only_when_said() {
    let picture = |name: Option<&str>| {
        sized(Node::container()).with_a11y(A11y {
            role: Role::Image,
            name: name.map(str::to_owned),
            hidden: true,
            ..A11y::default()
        })
    };
    let words = read(vec![
        (None, control("Play")),
        (None, picture(None)),
        (None, picture(Some("Play"))),
    ]);
    // The named one is not beside the key, so it stays.
    assert_eq!(
        words.iter().filter(|w| *w == "Play").count(),
        2,
        "{words:?}"
    );
    let words = read(vec![(None, control("Play")), (None, picture(Some("Play")))]);
    assert_eq!(
        words.iter().filter(|w| *w == "Play").count(),
        1,
        "{words:?}"
    );
}
