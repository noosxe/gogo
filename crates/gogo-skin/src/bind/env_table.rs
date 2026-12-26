//! The inline `env-table` widget (design 26 §5): a game's environment variables, built
//! from `game.env` into app nodes under the widget's slot.
//!
//! A part starts from the app's own layout and the page's text, then takes the style
//! `env-table.<part>` and what the skin's `part` says. Values arrive masked
//! ([`Value::Masked`]); no clear secret is ever in this tree (S2).
//!
//! The table is a guarded widget (`paint_rules`): a press on a Reveal must show the value
//! of the variable named beside it, so the whole table is drawn lifted and its look is
//! judged as one. A look that would hide a name or a value, or move a part, is dropped for
//! the app's own, and the loader's report warns (`env_table_look_fallback`).

use std::collections::{BTreeMap, BTreeSet};

use gogo_contract::Value;
use gogo_contract::actions::action;
use gogo_contract::label::label;
use gogo_contract::widgets::AppWidget;
use gogo_ui_ir::{
    ActionRef, Align, AppPart, Color, Dim, DrawnBy, Justify, Node, NodeId, PartId, Role, Sides,
    Stroke, WidgetId,
};

use super::paint_rules::{
    LEAST_PINNED_TEXT, MOST_TEXT, NOTHING_UNDER, STRETCH, backing, drop_shadow, ground, hold,
    hold_paint, in_place, lifted_root, plain_paint, readable,
};
use super::setting_toggle::Held;
use super::style::Computed;
use super::{
    ActionCall, ArgValue, Binder, CallArg, Cx, MenuEntry, PopupContent, PopupSlot, R, WidgetSlot,
};
use crate::ast::Node as AstNode;
use crate::source::Span;

/// The most rows drawn.
const MAX_ROWS: usize = super::MAX_ITEMS;

/// What stands in the place of a secret value.
const MASK: &str = "••••••";

/// The height of a line of a shown value, of its text size.
const SHOWN_LINE: f32 = 1.4;
/// The size of the text the app shows for a revealed value: its own, never the skin's.
const SHOWN_SIZE: f32 = 13.0;

/// Each part of the table with text, and the part whose fill is between it and the frame.
const TEXT_ON: [(&str, &str); 10] = [
    ("title", "header"),
    ("add", "header"),
    ("name", "row"),
    ("source", "row"),
    ("value", "row"),
    ("masked", "row"),
    ("reveal", "row"),
    ("edit", "row"),
    ("unset", "row"),
    ("menu", "row"),
];

/// What the app needs to show the value behind one Reveal control. The value is never
/// in the tree: the app draws it over [`cell`](Self::cell).
#[derive(Debug, Clone)]
pub struct RevealSlot {
    /// The table's frame: the root of all it draws.
    pub frame: NodeId,
    /// The variable's row, a child of the frame.
    pub row: NodeId,
    /// The row's name.
    pub label: NodeId,
    /// The Reveal (or Hide) control.
    pub button: NodeId,
    /// The value's cell: the mask, or the empty box the value is drawn over.
    pub cell: NodeId,
    pub game: Value,
    pub name: String,
    /// The row's source word.
    pub source: String,
    /// The size of the text the app shows for the value, and the height of one of its
    /// lines. The app's own: no skin sets them.
    pub size: f32,
    pub line: f32,
}

/// A control of the table: what it says, what it is called and what it does.
pub(super) struct Control<'l> {
    pub(super) part: &'static str,
    pub(super) label: &'l str,
    pub(super) name: String,
    pub(super) action: Option<ActionRef>,
}

/// What one part is built from.
pub(super) struct Part {
    pub(super) look: Computed,
    pub(super) id: PartId,
}

/// The widget being built.
pub(super) struct Table<'a> {
    pub(super) node: &'a AstNode,
    pub(super) widget: &'static AppWidget,
    pub(super) id: WidgetId,
    pub(super) at: Span,
    /// The game, as the actions take it.
    pub(super) game: Value,
    /// `row-actions="menu"`: the row's actions are behind one button.
    pub(super) menu: bool,
    /// Whether the rows have their controls, and the header its Add.
    pub(super) changes: bool,
    /// A plan card whose text can't be read as the skin styled it: drawn black on white.
    /// A setting toggle or an env table the skin's look would disguise: drawn in the app's
    /// own look.
    pub(super) safe: bool,
}

/// One row of `game.env`, as text to draw.
struct Row<'v> {
    name: &'v str,
    /// `None`: a secret.
    value: Option<String>,
    source: String,
    /// The source's word alone, without what it beats.
    word: String,
    /// gogo sets it itself: nothing may edit it.
    locked: bool,
    /// The per-game override sets it: it can be unset.
    own: bool,
    /// The name is not a valid variable name: shown spelt out, never edited or revealed.
    stray: bool,
    /// The stored name of a `stray` row the user's own layer sets (`env.remove`); empty
    /// for any other row.
    stored: String,
}

impl<'v> Row<'v> {
    fn of(item: &'v Value) -> Option<Self> {
        let Value::Map(m) = item else { return None };
        let Some(Value::Str(name)) = m.get("name") else {
            return None;
        };
        Some(Row {
            name,
            value: match m.get("value") {
                Some(Value::Masked) => None,
                other => Some(other.map(Value::display).unwrap_or_default()),
            },
            source: source_of(m),
            word: m.get("source").map(Value::display).unwrap_or_default(),
            locked: matches!(m.get("locked"), Some(Value::Bool(true))),
            own: matches!(m.get("own"), Some(Value::Bool(true))),
            stray: matches!(m.get("stray"), Some(Value::Bool(true))),
            stored: m.get("stored").map(Value::display).unwrap_or_default(),
        })
    }
}

/// The source, in the app's words, with the sources it replaces.
fn source_of(m: &BTreeMap<String, Value>) -> String {
    let words = |v: &Value| label(&v.display());
    let mut text = m.get("source").map(words).unwrap_or_default();
    if let Some(Value::List(beats)) = m.get("beats")
        && !beats.is_empty()
    {
        let beaten: Vec<String> = beats.iter().map(words).collect();
        text = format!("{text} · replaces {}", beaten.join(", "));
    }
    text
}

/// Why a row with a name no variable can have offers no Edit and no Reveal, and where to
/// fix it. The name is not in it, and no value.
fn why_stray(row: &Row<'_>, changes: bool) -> String {
    let from = label(&row.word);
    let removable = changes && !row.stored.is_empty();
    // An empty `stored` with the `override` word reads as "your own settings" because
    // the only stray row it can be today is a user-layer key over `env.remove`'s size
    // cap: the flags layer and the display source hold only fixed, valid names, so no
    // other override source reaches here. If one ever does, the row needs a field that
    // says the user's layer holds the key.
    if !removable && row.word == "override" {
        "Not a valid variable name, so it can't be edited or revealed. It is in your own settings but can't be removed here: edit the settings file by hand.".to_owned()
    } else if !removable {
        format!("Not a valid variable name, so it can't be edited or revealed. Set by: {from}.")
    } else {
        "Not a valid variable name, so it can't be edited or revealed. Set in your own settings: Remove takes it away.".to_owned()
    }
}

/// The app's own layout of a part, before any style.
fn defaults(widget: &str, part: &str, c: &mut Computed) {
    if widget == "plan-card" {
        return super::plan_card::defaults(part, c);
    }
    if widget == "setting-toggle" {
        return super::setting_toggle::defaults(part, c);
    }
    let layout = &mut c.layout;
    match part {
        "header" => {
            layout.direction = gogo_ui_ir::Direction::Row;
            layout.align_items = Some(Align::Center);
            layout.justify = Some(Justify::SpaceBetween);
            layout.column_gap = 12.0;
            layout.padding = Sides {
                top: 8.0,
                right: 0.0,
                bottom: 8.0,
                left: 0.0,
            };
        }
        "title" => c.text.weight = 700.0,
        // Two lines, so the value has room in a narrow column: the name and where it
        // comes from, then the value and the controls.
        "row" => {
            layout.row_gap = 2.0;
            layout.padding = Sides {
                top: 6.0,
                right: 0.0,
                bottom: 6.0,
                left: 0.0,
            };
        }
        "name" | "value" | "masked" => {
            layout.width = Dim::Px(0.0);
            layout.min_width = Dim::Px(0.0);
            layout.grow = 1.0;
            one_line(c);
            mono(c);
        }
        "reveal" | "edit" | "unset" | "add" | "menu" => {
            layout.direction = gogo_ui_ir::Direction::Row;
            layout.align_items = Some(Align::Center);
            layout.justify = Some(Justify::Center);
            layout.shrink = 0.0;
            layout.padding = Sides {
                top: 2.0,
                right: 8.0,
                bottom: 2.0,
                left: 8.0,
            };
            let line = Stroke {
                width: 1.0,
                color: c.text.color,
            };
            c.paint.border = [Some(line); 4];
            c.paint.radius = [4.0; 4];
            c.text.size = (c.text.size - 2.0).max(10.0);
        }
        "source" => {
            layout.max_width = Dim::Pct(50.0);
            layout.min_width = Dim::Px(0.0);
            c.text.size = (c.text.size - 2.0).max(10.0);
            one_line(c);
        }
        _ => {}
    }
}

/// The parts a skin may only paint: the control that shows a secret and the cells it
/// shows in, and a setting's switch. Otherwise a skin could make an unseen Reveal control
/// or switch the size of the page, so that any click shows a secret or turns a setting
/// on, or put the value somewhere else.
fn pinned(widget: &str, part: &str) -> bool {
    match widget {
        "setting-toggle" => part == "switch",
        _ => matches!(part, "reveal" | "value" | "masked"),
    }
}

/// The app's own look of a pinned part, with what of the skin's `look` is only paint:
/// colours, border, radius, box shadows and the font, its size bounded.
fn only_paint(widget: &str, name: &str, look: &Computed, cx: &Cx) -> Computed {
    let mut own = Computed {
        text: cx.text.clone(),
        ..Computed::default()
    };
    defaults(widget, name, &mut own);
    own.paint = plain_paint(own.paint, &look.paint);
    let (text, skin) = (&mut own.text, &look.text);
    text.family = skin.family.clone();
    text.size = skin.size.clamp(LEAST_PINNED_TEXT, MOST_TEXT);
    text.weight = skin.weight;
    text.width = skin.width.clamp(STRETCH.0, STRETCH.1);
    text.tracking = skin.tracking.clamp(-0.05, 0.3);
    text.color = skin.color;
    text.upper = skin.upper;
    own
}

/// The app's own look of a guarded part: its layout, black text, and the root filled
/// white.
fn app_look(widget: &str, name: &str, cx: &Cx) -> Computed {
    let mut own = Computed {
        text: cx.text.clone(),
        ..Computed::default()
    };
    own.text.color = Color::BLACK;
    defaults(widget, name, &mut own);
    if lifted_root(name) {
        own.paint.fill = Some(gogo_ui_ir::Fill::Solid(Color::WHITE));
    }
    own
}

/// One line, cut with `…` when its column is narrower.
fn one_line(c: &mut Computed) {
    c.text.wrap = true;
    c.text.max_lines = 1;
}

fn mono(c: &mut Computed) {
    if let Some(family) = c.text.mono.clone() {
        c.text.family = family;
    }
}

/// The skin's `part` element for `name`, when it has one.
pub(super) fn styled_part<'a>(table: &Table<'a>, name: &str) -> Option<&'a AstNode> {
    table
        .node
        .children
        .iter()
        .find(|c| c.name == "part" && c.plain_arg(0) == Some(name))
}

impl<'a> Binder<'a> {
    /// Builds the table under the slot's node.
    pub(super) fn env_table(
        &mut self,
        n: &'a AstNode,
        slot: &WidgetSlot,
        key: &str,
        cx: &Cx,
    ) -> R<()> {
        let props = &slot.props;
        let prop = |name: &str| props.iter().find(|(k, _)| k == name).map(|(_, v)| v);
        let table = Table {
            node: n,
            widget: slot.widget,
            id: slot.id,
            at: n.span,
            game: prop("game").cloned().unwrap_or(Value::Null),
            safe: false,
            changes: prop("game").is_some_and(|game| self.env_changes(game)),
            menu: slot
                .variants
                .iter()
                .any(|(v, chosen)| v.name == "row-actions" && *chosen == "menu"),
        };
        let held = self.env_held(&table, slot.node, cx)?;
        let table = Table {
            safe: held.is_err(),
            ..table
        };
        if let Err((part, why)) = held {
            self.looks.push(super::LookFallback {
                widget: "env-table",
                part,
                key: key.to_owned(),
                why,
                at: n.span,
            });
        }
        let rows = prop("game").and_then(|game| {
            let scope = self.scope();
            let answer = crate::expr::Scope::call(&scope, "game.env", &[game]);
            match answer {
                Some(Ok(Value::List(rows))) => Some(rows),
                _ => None,
            }
        });
        let title = prop("title")
            .filter(|v| !matches!(v, Value::Null))
            .map_or_else(|| "Environment".to_owned(), Value::display);

        let frame_key = format!("{key}/frame");
        let (frame, _) = self.part_box(&table, "frame", slot.node, &frame_key, cx)?;
        if let Some(node) = self.tree.node_mut(frame) {
            node.a11y.role = Role::Table;
            node.a11y.name = Some(title.clone());
        }
        let header_key = format!("{frame_key}/header");
        let (header, _) = self.part_box(&table, "header", frame, &header_key, cx)?;
        self.part_text(
            &table,
            "title",
            header,
            &format!("{header_key}/title"),
            &title,
            cx,
        )?;
        if table.changes {
            let action = self.env_call(&table, "env.edit", None)?;
            let add = Control {
                part: "add",
                label: "Add",
                name: "Add a variable".to_owned(),
                action,
            };
            self.control(&table, add, header, &format!("{header_key}/add"), cx)?;
        }

        let Some(rows) = rows else {
            return self.note(&table, frame, &frame_key, "Nothing to show", cx);
        };
        if rows.is_empty() {
            // Where nothing can be set, no rows means that none are known: a Mac app's
            // launcher always sets some.
            let none = match table.changes {
                true => "No variables set",
                false => "Nothing to show",
            };
            return self.note(&table, frame, &frame_key, none, cx);
        }
        let mut seen = BTreeSet::new();
        for row in rows.iter().take(MAX_ROWS).filter_map(Row::of) {
            // A name appears once in `game.env`; a second one would share its key.
            if !seen.insert(row.name) {
                continue;
            }
            self.env_row(
                &table,
                &row,
                frame,
                &format!("{frame_key}/row:{}", row.name),
                cx,
            )?;
        }
        if rows.len() > MAX_ROWS {
            let more = format!("{} more not shown", rows.len() - MAX_ROWS);
            self.note(&table, frame, &frame_key, &more, cx)?;
        }
        Ok(())
    }

    /// Whether the skin's look of the table under `slot` keeps every name and value in
    /// sight and in its place: every part opaque and where the layout put it
    /// ([`in_place`]), the frame backed by the page under it ([`backing`]), and every
    /// text judged against every colour that can be under it ([`ground`]). `Err`: the
    /// part that fails, and why.
    fn env_held(&self, table: &Table<'a>, slot: NodeId, cx: &Cx) -> R<Held> {
        for part in table.widget.parts {
            if let Err(why) = in_place(&self.part_look(table, part.name, cx)?.look) {
                return Ok(Err((part.name, why)));
            }
        }
        let mut frame = self.part_look(table, "frame", cx)?.look.paint;
        let Some(fill) = backing(frame.fill.as_ref(), self.ground_under(slot).as_deref()) else {
            return Ok(Err(("frame", NOTHING_UNDER.to_owned())));
        };
        frame.fill = Some(fill);
        let base = ground(&frame, None);
        for (part, on) in TEXT_ON {
            let under = ground(&self.part_look(table, on, cx)?.look.paint, base.clone());
            let look = self.part_look(table, part, cx)?.look;
            let under = ground(&look.paint, under);
            if let Err(why) = readable(look.text.color, under.as_deref()) {
                return Ok(Err((part, why)));
            }
        }
        Ok(Ok(()))
    }

    fn env_row(
        &mut self,
        table: &Table<'a>,
        row: &Row<'_>,
        parent: NodeId,
        key: &str,
        cx: &Cx,
    ) -> R<()> {
        let (id, _) = self.part_box(table, "row", parent, key, cx)?;
        if let Some(node) = self.tree.node_mut(id) {
            node.a11y.role = Role::Row;
        }
        let top = self.line(table, id, &format!("{key}/top"))?;
        let label = self.part_text(table, "name", top, &format!("{key}/name"), row.name, cx)?;
        self.part_text(
            table,
            "source",
            top,
            &format!("{key}/source"),
            &row.source,
            cx,
        )?;
        if row.stray {
            let why = why_stray(row, table.changes);
            let key = format!("{key}/why");
            let node = self.part_text(table, "source", id, &key, &why, cx)?;
            // A sentence, not a word: the row's whole width, over up to three lines.
            if let Some(node) = self.tree.node_mut(node) {
                node.layout.max_width = Dim::Auto;
                if let gogo_ui_ir::Kind::Text { style, .. } = &mut node.kind {
                    style.max_lines = 3;
                }
            }
        }
        let bottom = self.line(table, id, &format!("{key}/bottom"))?;
        let value_key = format!("{key}/value");
        let shown = self
            .lists
            .and_then(|l| l.reveal.as_ref())
            .filter(|r| r.cell == value_key && row.value.is_none())
            .map(|r| r.lines);
        // The cell of a secret.
        let mut secret = None;
        match (&row.value, shown) {
            (Some(value), _) => {
                self.part_text(table, "value", bottom, &value_key, value, cx)?;
            }
            (None, Some(Some(lines))) => {
                secret = Some(self.shown_box(table, bottom, &value_key, lines, cx)?);
            }
            (None, _) => {
                let mask = self.part_text(table, "masked", bottom, &value_key, MASK, cx)?;
                if let Some(node) = self.tree.node_mut(mask) {
                    node.a11y.name = Some("hidden value".to_owned());
                }
                secret = Some(mask);
            }
        }
        let controls_key = format!("{key}/controls");
        let controls = self.controls_box(table, bottom, &controls_key)?;
        if let Some(cell) = secret.filter(|_| !row.stray && table.changes) {
            let name = row.name;
            let (word, said) = match shown {
                None => ("Reveal", format!("Reveal {name}")),
                Some(None) => ("Cancel", format!("Stop revealing {name}")),
                Some(Some(_)) => ("Hide", format!("Hide {name}")),
            };
            let reveal = Control {
                part: "reveal",
                label: word,
                name: said,
                action: None,
            };
            let at = format!("{controls_key}/reveal");
            let button = self.control(table, reveal, controls, &at, cx)?;
            self.reveals.push(RevealSlot {
                frame: parent,
                row: id,
                label,
                button,
                cell,
                game: table.game.clone(),
                name: name.to_owned(),
                source: row.word.clone(),
                size: SHOWN_SIZE,
                line: (SHOWN_SIZE * SHOWN_LINE).ceil(),
            });
        }
        if !table.changes {
            return Ok(());
        }
        self.row_controls(table, row, controls, &controls_key, cx)
    }

    /// The empty box a shown value is drawn over, `lines` of the app's text high.
    fn shown_box(
        &mut self,
        table: &Table<'a>,
        parent: NodeId,
        key: &str,
        lines: u16,
        cx: &Cx,
    ) -> R<NodeId> {
        let part = self.part_look(table, "value", cx)?;
        let mut node = Self::node_of(&part.look);
        // The box is border-box: the value's lines sit inside the padding and the border.
        let border = |side: Option<Stroke>| side.map_or(0.0, |s| s.width);
        let frame = node.layout.padding.top
            + node.layout.padding.bottom
            + border(node.paint.border[0])
            + border(node.paint.border[2]);
        let line = (SHOWN_SIZE * SHOWN_LINE).ceil();
        node.layout.height = Dim::Px(f32::from(lines).mul_add(line, frame));
        node.drawn_by = DrawnBy::App(AppPart {
            widget: table.id,
            part: Some(part.id),
            lifted: false,
        });
        node.a11y.role = Role::Label;
        node.a11y.name = Some("value shown on screen".to_owned());
        self.add(parent, key, node, table.at)
    }

    /// The box at the end of a row's second line.
    pub(super) fn controls_box(
        &mut self,
        table: &Table<'a>,
        parent: NodeId,
        key: &str,
    ) -> R<NodeId> {
        let mut node = Node::container();
        node.layout.direction = gogo_ui_ir::Direction::Row;
        node.layout.align_items = Some(Align::Center);
        node.layout.justify = Some(Justify::End);
        node.layout.column_gap = 6.0;
        node.layout.shrink = 0.0;
        // A row with nothing to offer is as high as the others.
        node.layout.min_height = Dim::Px(24.0);
        node.drawn_by = DrawnBy::App(AppPart {
            widget: table.id,
            part: None,
            lifted: false,
        });
        self.add(parent, key, node, table.at)
    }

    /// One of a row's two lines.
    pub(super) fn line(&mut self, table: &Table<'a>, parent: NodeId, key: &str) -> R<NodeId> {
        let mut node = Node::container();
        node.layout.direction = gogo_ui_ir::Direction::Row;
        node.layout.align_items = Some(Align::Center);
        node.layout.column_gap = 12.0;
        node.drawn_by = DrawnBy::App(AppPart {
            widget: table.id,
            part: None,
            lifted: false,
        });
        self.add(parent, key, node, table.at)
    }

    /// Edit and Unset for a row, as buttons or behind the row's menu.
    fn row_controls(
        &mut self,
        table: &Table<'a>,
        row: &Row<'_>,
        controls: NodeId,
        key: &str,
        cx: &Cx,
    ) -> R<()> {
        let mut offered = Vec::new();
        let name = row.name;
        if !row.locked && !row.stray {
            offered.push(Control {
                part: "edit",
                label: "Edit",
                name: format!("Edit {name}"),
                action: self.env_call(table, "env.edit", Some(name))?,
            });
        }
        if !row.stored.is_empty() {
            offered.push(Control {
                part: "unset",
                label: "Remove",
                name: format!("Remove {name}"),
                action: self.env_remove(table, &row.stored)?,
            });
        } else if row.own {
            offered.push(Control {
                part: "unset",
                label: "Unset",
                name: format!("Unset {name}"),
                action: self.env_call(table, "env.unset", Some(name))?,
            });
        }
        if offered.is_empty() {
            return Ok(());
        }
        if !table.menu {
            for control in offered {
                let key = format!("{key}/{}", control.part);
                self.control(table, control, controls, &key, cx)?;
            }
            return Ok(());
        }
        let button = Control {
            part: "menu",
            label: "…",
            name: format!("Actions for {name}"),
            action: None,
        };
        let node = self.control(table, button, controls, &format!("{key}/menu"), cx)?;
        if let Some(n) = self.tree.node_mut(node) {
            n.a11y.role = Role::MenuButton;
        }
        let look = self.popup_look()?;
        self.popups.push(PopupSlot {
            node,
            look,
            content: PopupContent::Menu(
                offered
                    .into_iter()
                    .map(|c| MenuEntry {
                        label: c.label.to_owned(),
                        name: c.name,
                        icon: None,
                        key: None,
                        action: c.action,
                    })
                    .collect(),
            ),
        });
        Ok(())
    }

    /// Whether the game's variables can be changed and revealed here: only a Linux
    /// build's can, on Linux.
    fn env_changes(&self, game: &Value) -> bool {
        let scope = self.scope();
        let field = |value: Option<&Value>, name: &str| match value {
            Some(Value::Map(m)) => m.get(name).map(Value::display),
            _ => None,
        };
        let game = crate::expr::Scope::call(&scope, "game", &[game]);
        let lane = field(game.as_ref().and_then(|g| g.as_ref().ok()), "lane");
        self.on_linux() && lane.as_deref() != Some("mac_app")
    }

    /// Whether the app runs on Linux.
    pub(super) fn on_linux(&self) -> bool {
        let scope = self.scope();
        let Some(Value::Map(app)) = crate::expr::Scope::var(&scope, "app") else {
            return false;
        };
        app.get("os").is_some_and(|os| os.display() == "linux")
    }

    /// The call of `env.edit` or `env.unset` for this table's game, entered in the
    /// action table as a skin's own binding is, so it is checked the same way.
    fn env_call(
        &mut self,
        table: &Table<'a>,
        name: &str,
        var: Option<&str>,
    ) -> R<Option<ActionRef>> {
        let Some(spec) = action(name) else {
            return Ok(None);
        };
        let args = spec
            .params
            .iter()
            .filter_map(|param| {
                let value = match param.name {
                    "id" => table.game.clone(),
                    "name" => Value::str(var?),
                    _ => return None,
                };
                Some(CallArg {
                    param,
                    route_param: None,
                    value: ArgValue::Value(value),
                    plain_field: None,
                })
            })
            .collect();
        let location = self.code.sources().location(table.at);
        self.register(
            ActionCall {
                spec,
                args,
                location,
            },
            table.at,
        )
        .map(Some)
    }

    /// The call of `env.remove` for this table's game: the app's own, entered in the
    /// action table as `env.unset` is. No skin can bind it.
    fn env_remove(&mut self, table: &Table<'a>, stored: &str) -> R<Option<ActionRef>> {
        let Some(spec) = action("env.remove") else {
            return Ok(None);
        };
        let args = spec
            .params
            .iter()
            .filter_map(|param| {
                let value = match param.name {
                    "id" => table.game.clone(),
                    "stored" => Value::str(stored),
                    _ => return None,
                };
                Some(CallArg {
                    param,
                    route_param: None,
                    value: ArgValue::Value(value),
                    plain_field: None,
                })
            })
            .collect();
        let location = self.code.sources().location(table.at);
        self.register(
            ActionCall {
                spec,
                args,
                location,
            },
            table.at,
        )
        .map(Some)
    }

    /// A button of the table.
    pub(super) fn control(
        &mut self,
        table: &Table<'a>,
        control: Control<'_>,
        parent: NodeId,
        key: &str,
        cx: &Cx,
    ) -> R<NodeId> {
        let (id, look) = self.part_box(table, control.part, parent, key, cx)?;
        let text_key = format!("{key}/text");
        let mut text = Node::text(look.text.shown(control.label));
        if let gogo_ui_ir::Kind::Text { style, .. } = &mut text.kind {
            *style = look.text.run();
        }
        text.drawn_by = self.drawn_inside(id);
        self.add(id, &text_key, text, table.at)?;

        let focus = self.part_focus(table, control.part, &look, cx)?;
        if let Some(node) = self.tree.node_mut(id) {
            node.a11y.role = Role::Button;
            node.a11y.name = Some(control.name);
            node.a11y.focusable = true;
            node.action = control.action;
            node.focus_paint = Some(focus);
        }
        Ok(id)
    }

    /// The paint of a control part while it has the focus: the skin's, else a ring in
    /// its text's colour.
    pub(super) fn part_focus(
        &self,
        table: &Table<'a>,
        name: &'static str,
        look: &Computed,
        cx: &Cx,
    ) -> R<gogo_ui_ir::Paint> {
        let styled = styled_part(table, name);
        let layers = self.layers(&format!("{}.{name}", table.widget.name), styled, &[])?;
        // In the app's own look, the skin's focus look is not used either.
        let skin = if table.safe {
            None
        } else {
            self.focus_paint(&layers, styled, &[], cx, |c| {
                defaults(table.widget.name, name, c)
            })?
        };
        let focus = skin.unwrap_or_else(|| {
            let mut paint = look.paint.clone();
            paint.ring = Some(Stroke {
                width: 2.0,
                color: look.text.color,
            });
            paint
        });
        let mut focus = if pinned(table.widget.name, name) {
            plain_paint(look.paint.clone(), &focus)
        } else {
            focus
        };
        super::plan_card::clamp_focus(&mut focus, &look.paint, look.text.color);
        hold_paint(&mut focus, drop_shadow(table.widget.name, name));
        Ok(focus)
    }

    /// A line in the place of the rows.
    fn note(
        &mut self,
        table: &Table<'a>,
        frame: NodeId,
        frame_key: &str,
        text: &str,
        cx: &Cx,
    ) -> R<()> {
        let key = format!("{frame_key}/note");
        let (row, _) = self.part_box(table, "row", frame, &key, cx)?;
        self.part_text(table, "source", row, &format!("{key}/text"), text, cx)?;
        Ok(())
    }

    /// A part's look: the app's layout, then the skin's styles for it.
    pub(super) fn part_look(&self, table: &Table<'a>, name: &'static str, cx: &Cx) -> R<Part> {
        let styled = styled_part(table, name);
        let mut look = if table.safe && table.widget.name != "plan-card" {
            // The skin's look would disguise the switch or a row: the app's own.
            app_look(table.widget.name, name, cx)
        } else {
            let layers = self.layers(&format!("{}.{name}", table.widget.name), styled, &[])?;
            self.compute_with(&layers, styled, true, &[], &cx.text, |c| {
                defaults(table.widget.name, name, c)
            })?
        };
        if pinned(table.widget.name, name) {
            look = only_paint(table.widget.name, name, &look, cx);
        }
        if table.widget.name == "plan-card" {
            super::plan_card::clamp(name, &mut look, table.safe);
        }
        hold(&mut look, drop_shadow(table.widget.name, name));
        let index = table.widget.parts.iter().position(|p| p.name == name);
        let id = PartId::new(
            index
                .and_then(|i| u32::try_from(i).ok())
                .unwrap_or_default(),
        );
        Ok(Part { look, id })
    }

    pub(super) fn part_box(
        &mut self,
        table: &Table<'a>,
        name: &'static str,
        parent: NodeId,
        key: &str,
        cx: &Cx,
    ) -> R<(NodeId, Computed)> {
        let mut part = self.part_look(table, name, cx)?;
        let lifted = lifted_root(name);
        if lifted {
            self.back(parent, &mut part.look);
        }
        let mut node = Self::node_of(&part.look);
        node.drawn_by = DrawnBy::App(AppPart {
            widget: table.id,
            part: Some(part.id),
            lifted,
        });
        let id = self.add(parent, key, node, table.at)?;
        Ok((id, part.look))
    }

    /// Who draws a node inside the part `id`: the same widget and part, never a lifted
    /// root of its own (only the widget's root is lifted, with all under it).
    pub(super) fn drawn_inside(&self, id: NodeId) -> DrawnBy {
        match self.tree.get(id).map(|n| n.drawn_by) {
            Some(DrawnBy::App(p)) => DrawnBy::App(AppPart { lifted: false, ..p }),
            other => other.unwrap_or_default(),
        }
    }

    /// Fills the frame of a lifted widget under `parent` with the colour under it when its
    /// look left it clear ([`backing`]). Every widget is judged as a whole before it is
    /// built, and one that has nothing to be backed with is in the app's own look, filled.
    fn back(&self, parent: NodeId, look: &mut Computed) {
        let under = self.ground_under(parent);
        if let Some(fill) = backing(look.paint.fill.as_ref(), under.as_deref()) {
            look.paint.fill = Some(fill);
        }
    }

    pub(super) fn part_text(
        &mut self,
        table: &Table<'a>,
        name: &'static str,
        parent: NodeId,
        key: &str,
        text: &str,
        cx: &Cx,
    ) -> R<NodeId> {
        let part = self.part_look(table, name, cx)?;
        let mut style = part.look.text.clone();
        // Capitals would show a name or a value that isn't the one set.
        if matches!(name, "name" | "value") {
            style.upper = false;
        }
        let mut node = Node::text(style.shown(text));
        if let gogo_ui_ir::Kind::Text { style: run, .. } = &mut node.kind {
            *run = style.run();
            // A path or a long name is one word: it must still be cut inside its column.
            run.break_words = true;
        }
        node.layout = part.look.layout;
        node.paint = part.look.paint;
        node.a11y.role = Role::Label;
        node.drawn_by = DrawnBy::App(AppPart {
            widget: table.id,
            part: Some(part.id),
            lifted: false,
        });
        self.add(parent, key, node, table.at)
    }
}
