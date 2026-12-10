//! The app's popups (design 25 §4): the menus and select lists a skin's controls open,
//! drawn from the binder's [`PopupSlot`]s as a popup layer by the control, the app's own
//! account menu, and the parts the command palette ([`crate::palette`]) is drawn with.
//!
//! A popup is built again for every frame from the screen under it, and what it holds is
//! what was shown: choosing an entry runs that call, through the same
//! [`Model::invoke`](gogo_gui_model::Model::invoke) as a skin button.
//!
//! Nothing scrolls yet: a list that does not fit shows a window of rows, which follows
//! focus, with a button at an end that has more.
//!
//! A skin's menu or select takes the skin's look (#1021); the account menu and the palette
//! keep the app's fixed colours, as its dialogs have (#640).

use std::hash::{DefaultHasher, Hasher as _};

use gogo_contract::actions;
use gogo_gui_model::Invocation;
use gogo_skin::{ActionCall, PopupContent, PopupLook, PopupSlot, Value};
use gogo_ui_interact::{Layer, LayerId, LayerKind, Placement, place};
use gogo_ui_ir::{
    A11y, ActionRef, Align, AppPart, Color, Dim, Direction, DrawnBy, Kind, Node, NodeId, Paint,
    Position, Role, Sides, Stroke, TextStyle, Tree, WidgetId,
};
use gogo_ui_layout::{Laid, Rect, Scroll, Viewport, layout};
use gogo_ui_scene::{DisplayList, SceneState, build};
use gogo_ui_text::FontSet;

use crate::colors::Colors;
use crate::dialog::FieldAt;
use crate::page::Screen;
use crate::palette;
use crate::panel::PanelError;
use crate::plain;

/// Followed by an entry's index in the whole list.
pub(crate) const ITEM: &str = "popup/item/";
/// Shows the entries before the first shown.
pub(crate) const EARLIER: &str = "popup/earlier";
/// Shows the entries after the last shown.
pub(crate) const LATER: &str = "popup/later";

/// The widget id of these controls: not a skin's, and not the dialogs'.
const WIDGET: WidgetId = WidgetId::new(u32::MAX - 1);

pub(crate) const ROW: f32 = 36.0;
pub(crate) const PADDING: f32 = 6.0;
const NARROWEST: f64 = 220.0;
/// A row's inset from the box's side, and the gap between its parts.
pub(crate) const ROW_INSET: f32 = 10.0;
pub(crate) const ROW_GAP: f32 = 8.0;
const WIDEST: f64 = 360.0;
/// The account menu's least width: its longest entry in one line.
const ACCOUNT_WIDTH: f64 = 280.0;
/// The most of an account's name the menu shows, in characters.
const NAME: usize = 40;
/// Between the control and its popup.
const GAP: f64 = 4.0;
/// Left free at the window's edges.
const MARGIN: f64 = 8.0;

/// What a popup lists, and the control it hangs from.
#[derive(Debug, Clone)]
pub(crate) enum Hangs {
    /// The menu or select of the control with this tree key.
    Control(String),
    /// The app's account menu, by the control that asked for it; with none, at the
    /// window's top right.
    Account(Option<String>),
}

/// A popup that is open: which control of which screen it hangs from.
#[derive(Debug, Clone)]
pub(crate) struct Open {
    /// The page layer it was opened over.
    pub(crate) page: LayerId,
    pub(crate) hangs: Hangs,
    /// The window it was opened in: a popup does not follow a resize.
    pub(crate) size: Viewport,
    /// What it listed when it opened; one that came to list something else closes.
    listed: Option<u64>,
    /// The first entry shown.
    first: usize,
    /// How many entries the last build showed.
    rows: usize,
}

impl Open {
    pub(crate) fn new(page: LayerId, hangs: Hangs, size: Viewport) -> Open {
        Open {
            page,
            hangs,
            size,
            listed: None,
            first: 0,
            rows: 0,
        }
    }

    /// The button at an end of the window was pressed.
    pub(crate) fn turn(&mut self, key: &str) {
        let step = self.rows.max(1);
        if key == EARLIER {
            self.first = self.first.saturating_sub(step);
        } else {
            // The build keeps it inside the list.
            self.first += step;
        }
    }
}

/// What choosing a row does.
#[derive(Debug, Clone)]
pub(crate) enum Choice {
    /// A skin's call, of a menu item or a select.
    Call {
        call: Box<ActionCall>,
        /// `{value}`, for a select.
        value: Option<Value>,
    },
    /// One of the app's own, from the palette.
    Command(Invocation),
    /// The app's own: import a skin. No action of the contract does it.
    ImportSkin,
}

/// One entry of the list.
struct Entry {
    label: String,
    name: String,
    icon: Option<String>,
    hint: Option<String>,
    /// Marked as the select's value.
    current: Option<bool>,
    /// Deletes something: in the danger colour, with a line above it.
    danger: bool,
    choice: Option<Choice>,
}

/// What the control of `slot` lists.
fn entries(screen: &Screen, slot: &PopupSlot) -> Vec<Entry> {
    let call = |action: Option<ActionRef>| action.and_then(|a| screen.actions.get(a)).cloned();
    match &slot.content {
        PopupContent::Menu(items) => items
            .iter()
            .map(|item| Entry {
                label: item.label.clone(),
                name: item.name.clone(),
                icon: item.icon.clone(),
                hint: item.key.clone(),
                current: None,
                danger: false,
                choice: call(item.action).map(|call| Choice::Call {
                    call: Box::new(call),
                    value: None,
                }),
            })
            .collect(),
        PopupContent::Select(options) => {
            let own = screen.tree.get(slot.node).and_then(|n| n.action);
            let own = call(own);
            options
                .iter()
                .map(|option| Entry {
                    label: option.label.clone(),
                    name: option.label.clone(),
                    icon: None,
                    hint: None,
                    current: Some(option.current),
                    danger: false,
                    choice: own.clone().map(|call| Choice::Call {
                        call: Box::new(call),
                        value: Some(option.value.clone()),
                    }),
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// What the account menu lists for the `account` source's value, and whether that is
/// the account as read.
fn account_entries(account: Option<&Value>) -> (Vec<Entry>, bool) {
    let entry = |label: String, choice: Option<Invocation>| Entry {
        name: label.clone(),
        label,
        icon: None,
        hint: None,
        current: None,
        danger: false,
        choice: choice.map(Choice::Command),
    };
    let call = |name, purge: Option<bool>| {
        let invocation = Invocation::new(actions::action(name)?);
        Some(match purge {
            Some(purge) => invocation.arg("purge_state", Value::Bool(purge)),
            None => invocation,
        })
    };
    let Some(Value::Map(fields)) = account else {
        return (
            vec![entry("Reading the account\u{2026}".to_owned(), None)],
            false,
        );
    };
    if fields.get("signed_in") != Some(&Value::Bool(true)) {
        let sign_in = entry("Sign in".to_owned(), call("account.sign_in", None));
        return (vec![sign_in], true);
    }
    let name = match fields.get("username") {
        Some(Value::Str(name)) => plain::name(name, NAME),
        _ => String::new(),
    };
    let who = if name.is_empty() {
        "Signed in".to_owned()
    } else {
        format!("Signed in as {name}")
    };
    let entries = vec![
        entry(who, None),
        entry(
            "Sign out\u{2026}".to_owned(),
            call("account.sign_out", Some(false)),
        ),
        Entry {
            danger: true,
            ..entry(
                "Sign out and delete local data\u{2026}".to_owned(),
                call("account.sign_out", Some(true)),
            )
        },
    ];
    (entries, true)
}

/// Where a menu no control asked for hangs: the window's top right.
fn top_right(view: Viewport) -> Rect {
    let x = f64::from(view.width - view.safe_x) - MARGIN;
    let y = f64::from(view.safe_y) + MARGIN - GAP;
    Rect::new(x, y, x, y)
}

pub(crate) fn hash(value: impl std::hash::Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// What a row does, as a value that changes when it would do something else.
fn identity(entry: &Entry) -> u64 {
    let does = entry.choice.as_ref().map(|c| match c {
        Choice::Call { call, value } => {
            format!("{} {:?} {value:?}", call.spec.name, call.args)
        }
        Choice::Command(invocation) => format!("{invocation:?}"),
        Choice::ImportSkin => "import a skin".to_owned(),
    });
    hash((&entry.name, does))
}

/// A popup laid out for one frame.
pub(crate) struct Drawn {
    tree: Tree,
    laid: Laid,
    pub(crate) id: LayerId,
    identity: Vec<u64>,
    initial: Option<String>,
    /// What Enter in the palette's field activates.
    submit: Option<String>,
    /// What each row of the list does, by its index.
    choices: Vec<Option<Choice>>,
    /// The palette's [`revision`](crate::palette::Open::revision) it shows; 0 for the
    /// others.
    pub(crate) revision: u64,
}

/// The box being filled.
pub(crate) struct Builder {
    view: Viewport,
    tree: Tree,
    identity: Vec<u64>,
    id: LayerId,
    pub(crate) colors: &'static Colors,
}

impl Builder {
    /// A popup under the id `id`, in a window of `size`.
    pub(crate) fn new(
        id: LayerId,
        view: impl Into<Viewport>,
        mut root: Node,
        colors: &'static Colors,
    ) -> Builder {
        let view = view.into();
        root.layout.width = Dim::Px(view.width);
        root.layout.height = Dim::Px(view.height);
        Builder {
            view,
            tree: Tree::new("popup", root),
            identity: Vec::new(),
            id,
            colors,
        }
    }

    pub(crate) fn root(&self) -> NodeId {
        self.tree.root()
    }

    /// The tree and what each of its controls does, for a layer that is not a popup.
    pub(crate) fn into_parts(self) -> (Tree, Vec<u64>) {
        (self.tree, self.identity)
    }

    /// Lays it out.
    pub(crate) fn finish(
        self,
        fonts: &mut FontSet,
        (initial, submit): (Option<String>, Option<String>),
        choices: Vec<Option<Choice>>,
        revision: u64,
    ) -> Result<Drawn, PanelError> {
        let laid = layout(&self.tree, fonts, self.view, &Scroll::none())?;
        Ok(Drawn {
            tree: self.tree,
            laid,
            id: self.id,
            identity: self.identity,
            initial,
            submit,
            choices,
            revision,
        })
    }

    /// A button at an end of a window of rows.
    pub(crate) fn end(
        &mut self,
        parent: NodeId,
        key: &str,
        label: &str,
        look: Option<&PopupLook>,
    ) -> Result<(), PanelError> {
        let mut node = row(self.colors, self.colors.card);
        if let Some(look) = look {
            skinned(&mut node, look, false);
        }
        node.a11y = A11y::control(Role::Button, label);
        self.control(&mut node, hash(key));
        let id = self.add(parent, key, node)?;
        match look {
            Some(look) => {
                let mut style = look.item.clone();
                style.color = look.dim;
                self.text_styled(id, &format!("{key}/text"), label, style, 1.0)
            }
            None => self.text(id, &format!("{key}/text"), label, self.colors.dim, 1.0),
        }
    }

    /// Makes `node` a control the app drew, which does `what`.
    pub(crate) fn control(&mut self, node: &mut Node, what: u64) {
        let index = u32::try_from(self.identity.len()).unwrap_or(u32::MAX);
        self.identity.push(hash((self.id.0, what)));
        node.action = Some(ActionRef::new(index));
        node.drawn_by = DrawnBy::App(AppPart {
            widget: WIDGET,
            part: None,
            lifted: false,
        });
    }

    pub(crate) fn add(
        &mut self,
        parent: NodeId,
        key: &str,
        node: Node,
    ) -> Result<NodeId, PanelError> {
        Ok(self.tree.add_child(parent, key, node)?)
    }

    pub(crate) fn text(
        &mut self,
        parent: NodeId,
        key: &str,
        text: &str,
        color: Color,
        grow: f32,
    ) -> Result<(), PanelError> {
        let style = TextStyle {
            size: 14.0,
            color,
            max_lines: 1,
            ..TextStyle::default()
        };
        self.text_styled(parent, key, text, style, grow)
    }

    /// `text` in `style`.
    pub(crate) fn text_styled(
        &mut self,
        parent: NodeId,
        key: &str,
        text: &str,
        style: TextStyle,
        grow: f32,
    ) -> Result<(), PanelError> {
        let mut node = Node::new(Kind::Text {
            text: text.to_owned(),
            style,
        });
        node.layout.grow = grow;
        self.add(parent, key, node)?;
        Ok(())
    }
}

/// The colour of a row's text. The chosen fill is drawn under the chosen row, whether or
/// not it can be chosen, so its text is the chosen text, never the fainter one.
fn row_color(
    look: Option<&PopupLook>,
    colors: &Colors,
    enabled: bool,
    chosen: bool,
    danger: bool,
) -> Color {
    match (look, enabled, danger) {
        (Some(look), _, _) if chosen => look.chosen_text.color,
        (Some(look), true, _) => look.item.color,
        (Some(look), false, _) => look.dim,
        (None, false, _) => colors.dim,
        (None, true, true) => colors.bad,
        (None, true, false) => colors.text,
    }
}

/// A skin's look on a row of the list: the row's own fill, and the focus ring.
fn skinned(node: &mut Node, look: &PopupLook, chosen: bool) {
    let ground = match &look.frame.fill {
        Some(fill) => Paint {
            fill: Some(fill.clone()),
            ..Paint::default()
        },
        None => Paint::default(),
    };
    let mut paint = if chosen { look.chosen.clone() } else { ground };
    paint.radius = [6.0; 4];
    node.paint = paint.clone();
    paint.ring = Some(Stroke {
        width: 2.0,
        color: look.ring,
    });
    node.focus_paint = Some(paint);
}

/// A line along the top of a row. Out of the flow, so the list is as tall as without it.
fn rule(colors: &Colors) -> Node {
    let mut node = Node::new(Kind::Box);
    node.layout.position = Position::Absolute;
    node.layout.inset = Sides {
        top: Dim::Px(0.0),
        left: Dim::Px(4.0),
        right: Dim::Px(4.0),
        bottom: Dim::Auto,
    };
    node.layout.height = Dim::Px(1.0);
    node.paint = Paint::solid(colors.edge);
    node
}

/// A row's box: also how a focused one looks.
pub(crate) fn row(colors: &Colors, fill: Color) -> Node {
    let mut node = Node::new(Kind::Box);
    node.layout.direction = Direction::Row;
    node.layout.align_items = Some(Align::Center);
    node.layout.column_gap = ROW_GAP;
    node.layout.height = Dim::Px(ROW);
    node.layout.shrink = 0.0;
    node.layout.padding = Sides {
        top: 0.0,
        right: ROW_INSET,
        bottom: 0.0,
        left: ROW_INSET,
    };
    let mut paint = Paint::solid(fill);
    paint.radius = [6.0; 4];
    node.paint = paint.clone();
    paint.ring = Some(Stroke {
        width: 2.0,
        color: colors.ring,
    });
    node.focus_paint = Some(paint);
    node
}

/// What a list shows of itself.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shown {
    /// The box's width.
    width: f64,
    /// How many entries, from which one.
    rows: usize,
    first: usize,
    /// How tall each is.
    row: f32,
    /// Whether there are buttons at the ends that have more.
    buttons: bool,
}

/// The fewest entries a long list shows, so that one is beside the focused one on either
/// side.
const FEWEST: usize = 3;
/// How short a row may get in a window too small for [`FEWEST`] full ones (S7's least
/// target).
const SHORTEST: f32 = 24.0;

/// What a list of `total` entries by `anchor` shows. `focused` is the entry the window
/// of rows keeps in sight, with one more beside it where there is one, so Up and Down
/// always have somewhere to go.
///
/// It stays beside the control while that holds [`FEWEST`] entries and the two buttons;
/// otherwise it may cover the control and use the window's height, and in a window too
/// small even for that it drops the buttons and shortens its rows.
fn window_of(open: &Open, total: usize, anchor: Rect, focused: Option<usize>) -> Shown {
    let window_height = f64::from(open.size.height - 2.0 * open.size.safe_y);
    let width = (anchor.x1 - anchor.x0).clamp(NARROWEST, WIDEST);
    let padding = 2.0 * f64::from(PADDING);
    let fit = |room: f64, row: f32| ((room - padding) / f64::from(row)).floor().max(0.0) as usize;
    let size = (width, total as f64 * f64::from(ROW) + padding);
    let beside = place_inside(anchor, size, open.size).max_height;
    let whole = (window_height - 2.0 * MARGIN).max(0.0);
    let mut shown = Shown {
        width,
        rows: total,
        first: 0,
        row: ROW,
        buttons: false,
    };
    let mut slots = fit(beside, ROW);
    if slots < total && slots < FEWEST + 2 {
        slots = fit(whole, ROW);
    }
    if slots >= total {
        return shown;
    }
    if slots >= FEWEST + 2 {
        // Two rows go to the buttons at the ends.
        (shown.rows, shown.buttons) = (slots - 2, true);
    } else {
        let each = ((whole - padding) / FEWEST as f64).floor() as f32;
        shown.row = each.clamp(SHORTEST, ROW);
        shown.rows = fit(whole, shown.row).clamp(1, total);
    }
    let rows = shown.rows;
    let mut first = open.first.min(total - rows);
    if let Some(at) = focused {
        let margin = usize::from(rows > 2);
        first = first.min(at.saturating_sub(margin));
        first = first
            .max((at + margin + 1).saturating_sub(rows))
            .min(total - rows);
    }
    shown.first = first;
    shown
}

/// [`place`] in the part of the window inside its safe area.
fn place_inside(anchor: Rect, size: (f64, f64), view: Viewport) -> Placement {
    let (x, y) = (f64::from(view.safe_x), f64::from(view.safe_y));
    let window = (
        f64::from(view.width) - 2.0 * x,
        f64::from(view.height) - 2.0 * y,
    );
    let inside = Rect::new(anchor.x0 - x, anchor.y0 - y, anchor.x1 - x, anchor.y1 - y);
    let mut at = place(inside, size, window, GAP, MARGIN);
    at.x += x;
    at.y += y;
    at
}

/// Where the box of `size` goes: by `anchor`, and wholly inside the safe area.
fn corner(anchor: Rect, (width, height): (f64, f64), view: Viewport) -> (f64, f64) {
    let at = place_inside(anchor, (width, height), view);
    let top = f64::from(view.safe_y) + MARGIN;
    let lowest = (f64::from(view.height) - top - height).max(0.0);
    (at.x, at.y.min(lowest).max(top.min(lowest)))
}

/// The key of the focused entry, as its index.
pub(crate) fn index_of(key: &str) -> Option<usize> {
    key.strip_prefix(ITEM)?.parse().ok()
}

impl Drawn {
    /// `open` over `screen`, with `focused` the key focus is on in this popup and
    /// `account` the `account` source. `None` when the control is gone, lists nothing or
    /// came to list something else: the popup closes.
    pub(crate) fn new(
        fonts: &mut FontSet,
        open: &mut Open,
        id: LayerId,
        screen: &Screen,
        account: Option<&Value>,
        focused: Option<&str>,
        colors: &'static Colors,
    ) -> Result<Option<Drawn>, PanelError> {
        if screen.layer().id != open.page {
            return Ok(None);
        }
        let by_key = |key: &str| {
            let node = screen.tree.by_key(key)?;
            Some((node, screen.laid.rect(node)?))
        };
        // The entries, where they hang, the list's name, whether it is a select, and
        // whether what is listed is to be held to.
        let mut look = None;
        let (entries, anchor, name, select, settled) = match &open.hangs {
            Hangs::Control(key) => {
                let Some((node, anchor)) = by_key(key) else {
                    return Ok(None);
                };
                let Some(slot) = screen.popups.iter().find(|p| p.node == node) else {
                    return Ok(None);
                };
                let name = screen
                    .tree
                    .get(node)
                    .and_then(|n| n.a11y.name.clone())
                    .unwrap_or_default();
                let select = matches!(slot.content, PopupContent::Select(_));
                look = slot.look.as_ref();
                (entries(screen, slot), anchor, name, select, true)
            }
            Hangs::Account(key) => {
                let anchor = match key {
                    Some(key) => match by_key(key) {
                        Some((_, anchor)) => anchor,
                        None => return Ok(None),
                    },
                    None => top_right(open.size),
                };
                let (entries, read) = account_entries(account);
                (entries, anchor, "Account".to_owned(), false, read)
            }
        };
        let listed = hash(entries.iter().map(identity).collect::<Vec<_>>());
        if entries.is_empty() || open.listed.is_some_and(|was| was != listed) {
            return Ok(None);
        }
        let current = entries.iter().position(|e| e.current == Some(true));
        let focus_at = focused.and_then(index_of).or_else(|| {
            // The first build shows the select's value.
            open.listed.is_none().then_some(current).flatten()
        });
        let shown = window_of(open, entries.len(), anchor, focus_at);
        let Shown {
            mut width,
            rows,
            first,
            ..
        } = shown;
        if matches!(open.hangs, Hangs::Account(_)) {
            width = width.max(ACCOUNT_WIDTH);
        }
        open.listed = settled.then_some(listed);
        open.first = first;
        open.rows = rows;

        let mut b = Builder::new(id, open.size, Node::new(Kind::Box), colors);

        let earlier = shown.buttons && first > 0;
        let later = shown.buttons && first + rows < entries.len();
        let ends = usize::from(earlier) + usize::from(later);
        let height = rows as f32 * shown.row + ends as f32 * ROW + 2.0 * PADDING;
        let (x, y) = corner(anchor, (width, f64::from(height)), open.size);

        let mut card = Node::new(Kind::Box);
        card.layout.position = Position::Absolute;
        card.layout.inset = Sides {
            top: Dim::Px(y as f32),
            left: Dim::Px(x as f32),
            right: Dim::Auto,
            bottom: Dim::Auto,
        };
        card.layout.width = Dim::Px(width as f32);
        card.layout.direction = Direction::Column;
        card.layout.padding = Sides {
            top: PADDING,
            right: PADDING,
            bottom: PADDING,
            left: PADDING,
        };
        match look {
            Some(look) => card.paint = look.frame.clone(),
            None => {
                card.paint = Paint::solid(colors.card);
                card.paint.radius = [8.0; 4];
                card.paint.border = [Some(Stroke {
                    width: 1.0,
                    color: colors.edge,
                }); 4];
            }
        }
        card.a11y.role = if select { Role::ListBox } else { Role::Menu };
        card.a11y.name = Some(name);
        let top = b.root();
        let card = b.add(top, "popup/box", card)?;

        if earlier {
            b.end(card, EARLIER, "More above", look)?;
        }
        let mut initial = None;
        let mut fallback = None;
        for (i, entry) in entries.iter().enumerate().skip(first).take(rows) {
            let key = format!("{ITEM}{i}");
            let chosen = entry.current == Some(true);
            let mut node = row(colors, if chosen { colors.chosen } else { colors.card });
            node.layout.height = Dim::Px(shown.row);
            if let Some(look) = look {
                skinned(&mut node, look, chosen);
            }
            let role = if select {
                Role::ListOption
            } else {
                Role::MenuItem
            };
            node.a11y = A11y::control(role, entry.name.clone());
            node.a11y.selected = entry.current;
            let enabled = entry.choice.is_some();
            if enabled {
                b.control(&mut node, identity(entry));
                fallback.get_or_insert_with(|| key.clone());
                if chosen {
                    initial = Some(key.clone());
                }
            } else {
                node.a11y.disabled = true;
            }
            let id = b.add(card, &key, node)?;
            let color = row_color(look, colors, enabled, chosen, entry.danger);
            if entry.danger {
                b.add(id, &format!("{key}/rule"), rule(colors))?;
            }
            if let Some(icon) = &entry.icon {
                let mut mark = Node::new(Kind::Icon(icon.as_str().into()));
                mark.layout.width = Dim::Px(12.0);
                mark.layout.height = Dim::Px(12.0);
                mark.paint = Paint::solid(color);
                b.add(id, &format!("{key}/icon"), mark)?;
            }
            match look {
                Some(look) => {
                    let mut style = if chosen {
                        look.chosen_text.clone()
                    } else {
                        look.item.clone()
                    };
                    style.color = color;
                    let label = if look.upper {
                        entry.label.to_uppercase()
                    } else {
                        entry.label.clone()
                    };
                    b.text_styled(id, &format!("{key}/text"), &label, style, 1.0)?;
                    if let Some(hint) = &entry.hint {
                        // The chosen row's own text: the hint's colour is for the box's fill.
                        let style = if chosen {
                            look.chosen_text.clone()
                        } else {
                            look.hint.clone()
                        };
                        b.text_styled(id, &format!("{key}/hint"), hint, style, 0.0)?;
                    }
                }
                None => {
                    b.text(id, &format!("{key}/text"), &entry.label, color, 1.0)?;
                    if let Some(hint) = &entry.hint {
                        // Dim text is too faint on the chosen row.
                        let color = if chosen { colors.text } else { colors.dim };
                        b.text(id, &format!("{key}/hint"), hint, color, 0.0)?;
                    }
                }
            }
        }
        if later {
            b.end(card, LATER, "More below", look)?;
        }

        let choices = entries.into_iter().map(|e| e.choice).collect();
        let focus = (initial.or(fallback), None);
        b.finish(fonts, focus, choices, 0).map(Some)
    }

    pub(crate) fn layer(&self) -> Layer<'_> {
        let layer =
            Layer::new(self.id, LayerKind::Popup, &self.tree, &self.laid).identity(&self.identity);
        let layer = match &self.initial {
            Some(key) => layer.initial_focus(key),
            None => layer,
        };
        match &self.submit {
            Some(key) => layer.submit(key),
            None => layer,
        }
    }

    /// What the row with this key does.
    pub(crate) fn choice(&self, key: &str) -> Option<&Choice> {
        self.choices.get(index_of(key)?)?.as_ref()
    }

    /// The palette's field, as laid out.
    pub(crate) fn field(&self) -> FieldAt<'_> {
        FieldAt {
            tree: &self.tree,
            laid: &self.laid,
            field: palette::FIELD,
            text: palette::FIELD_TEXT,
        }
    }

    /// Adds the popup's drawing to `list`, with the ring on the control `focus` names.
    pub(crate) fn draw(&self, list: &mut DisplayList, focus: Option<&str>) {
        let state = match focus.and_then(|key| self.tree.by_key(key)) {
            Some(node) => SceneState::new().with_focus(node),
            None => SceneState::new(),
        };
        // A popup has no images, so no image ids can clash.
        list.ops.extend(build(&self.tree, &self.laid, &state).ops);
    }

    /// The tree, for tests.
    #[cfg(test)]
    pub(crate) fn tree(&self) -> &Tree {
        &self.tree
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor(y: f64) -> Rect {
        Rect {
            x0: 100.0,
            y0: y,
            x1: 200.0,
            y1: y + 30.0,
        }
    }

    #[test]
    fn a_long_list_shows_a_window_that_follows_focus() {
        let mut open = Open::new(
            LayerId(1),
            Hangs::Control("more".to_owned()),
            (800.0, 400.0).into(),
        );
        let few = window_of(&open, 3, anchor(40.0), None);
        assert_eq!((few.width, few.rows, few.first), (NARROWEST, 3, 0));
        let Shown { rows, first, .. } = window_of(&open, 40, anchor(40.0), None);
        assert!(rows > 2 && rows < 40);
        assert_eq!(first, 0);
        // The last row but one in sight brings the next one in.
        let moved = window_of(&open, 40, anchor(40.0), Some(rows - 1)).first;
        assert_eq!(moved, 1);
        let end = window_of(&open, 40, anchor(40.0), Some(39)).first;
        assert_eq!(end, 40 - rows);
        open.first = moved;
        open.rows = rows;
        open.turn(LATER);
        assert_eq!(open.first, 1 + rows);
        open.turn(EARLIER);
        open.turn(EARLIER);
        assert_eq!(open.first, 0);
    }

    #[test]
    fn a_popup_stays_inside_the_safe_area() {
        let view = Viewport::new(800.0, 600.0).with_safe_area(40.0, 30.0);
        for (x, y) in [(0.0, 0.0), (790.0, 0.0), (0.0, 590.0), (790.0, 590.0)] {
            let anchor = Rect::new(x, y, x + 10.0, y + 10.0);
            let (left, top) = corner(anchor, (200.0, 100.0), view);
            assert!(left >= 40.0 && left + 200.0 <= 760.0, "{x},{y}: {left}");
            assert!(top >= 30.0 && top + 100.0 <= 570.0, "{x},{y}: {top}");
        }
    }

    #[test]
    fn a_small_window_keeps_the_popup_inside_it() {
        // No room by the control for even one row and the two buttons.
        for height in [100.0, 160.0, 240.0] {
            let open = Open::new(
                LayerId(1),
                Hangs::Control("more".to_owned()),
                (800.0, height).into(),
            );
            let shown = window_of(&open, 40, anchor(20.0), Some(5));
            // One entry on either side of the focused one, for Up and Down.
            assert!(shown.rows >= FEWEST, "{height}: {shown:?}");
            assert!((shown.first + 1..shown.first + shown.rows - 1).contains(&5));
            assert!(shown.row >= SHORTEST);
            let ends = if shown.buttons { 2.0 } else { 0.0 };
            let tall = shown.rows as f32 * shown.row + ends * ROW + 2.0 * PADDING;
            let (_, y) = corner(anchor(20.0), (shown.width, f64::from(tall)), open.size);
            assert!(y >= 0.0, "{height}: {y}");
            assert!(
                y + f64::from(tall) <= f64::from(height),
                "{height}: {y} {tall}"
            );
        }
    }

    /// The least text room of a row in the narrowest box.
    const ROOM: f32 = NARROWEST as f32 - 2.0 * PADDING - 2.0 * ROW_INSET;

    /// Every label of every menu and select the built-in skins show, on each route, in a
    /// wide and a compact window and both modes, fits the narrowest box whole, in the item
    /// style and in the chosen one (a select's value and the row focus is on).
    #[test]
    fn the_built_in_labels_fit_the_narrowest_box() {
        use gogo_gui_testkit::{FixtureScope, GAME_ID};
        use gogo_skin::{Binding, Mode, SkinPackage, UiState};
        let mut fonts = FontSet::bundled();
        let mut widest = 0.0_f32;
        let (mut seen, mut selects) = (0, 0);
        for skin in gogo_skins::builtin() {
            let pkg = SkinPackage::from_files(skin.name, skin.to_files()).expect("a skin");
            for route in pkg.manifest.routes.iter().filter(|r| *r != "shell") {
                for (w, h) in [(960.0, 600.0), (640.0, 400.0)] {
                    for mode in Mode::ALL.iter() {
                        let mut scope = FixtureScope::new();
                        scope.set_route(route, (route == "game").then_some(GAME_ID));
                        scope.set_area(Viewport::new(w, h));
                        let ui = UiState::defaults(&pkg.manifest);
                        let binding = Binding {
                            scope: &scope,
                            ui: &ui,
                            mode: pkg.manifest.drawn_mode(Some(*mode)),
                            default: None,
                        };
                        let bound = pkg.bind("shell", &binding).expect("binds");
                        for slot in &bound.popups {
                            let Some(look) = &slot.look else { continue };
                            let rows: Vec<(String, Option<String>)> = match &slot.content {
                                PopupContent::Menu(items) => items
                                    .iter()
                                    .map(|i| (i.label.clone(), i.key.clone()))
                                    .collect(),
                                PopupContent::Select(options) => {
                                    selects += options.len();
                                    options.iter().map(|o| (o.label.clone(), None)).collect()
                                }
                                _ => continue,
                            };
                            for (label, key) in rows {
                                let label = if look.upper {
                                    label.to_uppercase()
                                } else {
                                    label
                                };
                                for (text, hint) in [
                                    (&look.item, &look.hint),
                                    (&look.chosen_text, &look.chosen_text),
                                ] {
                                    let mut width = fonts.layout(&label, text).width();
                                    if let Some(key) = &key {
                                        width += ROW_GAP + fonts.layout(key, hint).width();
                                    }
                                    widest = widest.max(width);
                                    assert!(
                                        width <= ROOM,
                                        "{} {route} {mode:?} {w}x{h}: `{label}` is {width} px of {ROOM}",
                                        skin.name
                                    );
                                    seen += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(seen > 100 && widest > 50.0, "{seen} rows, widest {widest}");
        assert!(selects > 0, "no select option was measured");
    }

    /// A row that is the select's value but can't be chosen is drawn on the chosen fill, so
    /// its text is the chosen text, not the dimmed one the chosen fill could hide.
    #[test]
    fn a_disabled_current_row_draws_the_chosen_text() {
        use gogo_skin::Mode;
        let look = {
            let pkg = gogo_skin::SkinPackage::from_files(
                gogo_skins::DEFAULT.name,
                gogo_skins::DEFAULT.to_files(),
            )
            .expect("a skin");
            let scope = gogo_gui_testkit::FixtureScope::new();
            let ui = gogo_skin::UiState::defaults(&pkg.manifest);
            let binding = gogo_skin::Binding {
                scope: &scope,
                ui: &ui,
                mode: pkg.manifest.drawn_mode(Some(Mode::Dark)),
                default: None,
            };
            let bound = pkg.bind("shell", &binding).expect("binds");
            bound
                .popups
                .iter()
                .find_map(|p| p.look.clone())
                .expect("a look")
        };
        let colors = crate::colors::of(Mode::Dark);
        assert_ne!(look.dim, look.chosen_text.color, "the two differ");
        assert_eq!(
            row_color(Some(&look), colors, false, true, false),
            look.chosen_text.color
        );
        assert_eq!(
            row_color(Some(&look), colors, true, true, false),
            look.chosen_text.color
        );
        assert_eq!(
            row_color(Some(&look), colors, false, false, false),
            look.dim
        );
        assert_eq!(
            row_color(Some(&look), colors, true, false, false),
            look.item.color
        );
        assert_eq!(row_color(None, colors, false, true, false), colors.dim);
    }
}
