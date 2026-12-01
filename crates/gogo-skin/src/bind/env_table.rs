//! The inline `env-table` widget (design 26 §5): a game's environment variables, built
//! from `game.env` into app nodes under the widget's slot.
//!
//! A part starts from the app's own layout and the page's text, then takes the style
//! `env-table.<part>` and what the skin's `part` says. Values arrive masked
//! ([`Value::Masked`]); no clear secret is ever in this tree (S2).

use std::collections::{BTreeMap, BTreeSet};

use gogo_contract::Value;
use gogo_contract::widgets::AppWidget;
use gogo_ui_ir::{
    Align, AppPart, Dim, DrawnBy, Justify, Node, NodeId, PartId, Role, Sides, WidgetId,
};

use super::style::Computed;
use super::{Binder, Cx, R, WidgetSlot};
use crate::ast::Node as AstNode;
use crate::source::Span;

/// The most rows drawn.
const MAX_ROWS: usize = super::MAX_ITEMS;

/// What stands in the place of a secret value.
const MASK: &str = "••••••";

/// What one part is built from.
struct Part {
    look: Computed,
    id: PartId,
}

/// The widget being built.
struct Table<'a> {
    node: &'a AstNode,
    widget: &'static AppWidget,
    id: WidgetId,
    at: Span,
}

/// One row of `game.env`, as text to draw.
struct Row<'v> {
    name: &'v str,
    /// `None`: a secret.
    value: Option<String>,
    source: String,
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
        })
    }
}

/// The source's word, with what it beats.
fn source_of(m: &BTreeMap<String, Value>) -> String {
    let mut text = m.get("source").map(Value::display).unwrap_or_default();
    if let Some(Value::List(beats)) = m.get("beats")
        && !beats.is_empty()
    {
        let words: Vec<String> = beats.iter().map(Value::display).collect();
        text = format!("{text} · beats {}", words.join(", "));
    }
    text
}

/// The app's own layout of a part, before any style.
fn defaults(part: &str, c: &mut Computed) {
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
        "row" => {
            layout.direction = gogo_ui_ir::Direction::Row;
            layout.align_items = Some(Align::Center);
            layout.column_gap = 12.0;
            layout.padding = Sides {
                top: 6.0,
                right: 0.0,
                bottom: 6.0,
                left: 0.0,
            };
        }
        // The three columns share the row by fixed shares, so rows line up.
        "name" => {
            layout.width = Dim::Pct(32.0);
            layout.min_width = Dim::Px(0.0);
            one_line(c);
            mono(c);
        }
        "value" | "masked" => {
            layout.width = Dim::Px(0.0);
            layout.min_width = Dim::Px(0.0);
            layout.grow = 1.0;
            one_line(c);
            mono(c);
        }
        "source" => {
            layout.width = Dim::Pct(22.0);
            layout.min_width = Dim::Px(0.0);
            c.text.size = (c.text.size - 2.0).max(10.0);
            one_line(c);
        }
        _ => {}
    }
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

impl<'a> Binder<'a> {
    /// Builds the table under the slot's node.
    pub(super) fn env_table(
        &mut self,
        n: &'a AstNode,
        slot: &WidgetSlot,
        key: &str,
        cx: &Cx,
    ) -> R<()> {
        let table = Table {
            node: n,
            widget: slot.widget,
            id: slot.id,
            at: n.span,
        };
        let props = &slot.props;
        let prop = |name: &str| props.iter().find(|(k, _)| k == name).map(|(_, v)| v);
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

        let Some(rows) = rows else {
            return self.note(&table, frame, &frame_key, "Nothing to show", cx);
        };
        if rows.is_empty() {
            return self.note(&table, frame, &frame_key, "No variables set", cx);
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
        self.part_text(table, "name", id, &format!("{key}/name"), row.name, cx)?;
        let value_key = format!("{key}/value");
        match &row.value {
            Some(value) => {
                self.part_text(table, "value", id, &value_key, value, cx)?;
            }
            None => {
                let mask = self.part_text(table, "masked", id, &value_key, MASK, cx)?;
                if let Some(node) = self.tree.node_mut(mask) {
                    node.a11y.name = Some("hidden value".to_owned());
                }
            }
        }
        self.part_text(
            table,
            "source",
            id,
            &format!("{key}/source"),
            &row.source,
            cx,
        )?;
        Ok(())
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
    fn part_look(&self, table: &Table<'a>, name: &'static str, cx: &Cx) -> R<Part> {
        let styled = table
            .node
            .children
            .iter()
            .find(|c| c.name == "part" && c.plain_arg(0) == Some(name));
        let layers = self.layers(&format!("{}.{name}", table.widget.name), styled, &[])?;
        let look =
            self.compute_with(&layers, styled, true, &[], &cx.text, |c| defaults(name, c))?;
        let index = table.widget.parts.iter().position(|p| p.name == name);
        let id = PartId::new(
            index
                .and_then(|i| u32::try_from(i).ok())
                .unwrap_or_default(),
        );
        Ok(Part { look, id })
    }

    fn part_box(
        &mut self,
        table: &Table<'a>,
        name: &'static str,
        parent: NodeId,
        key: &str,
        cx: &Cx,
    ) -> R<(NodeId, Computed)> {
        let part = self.part_look(table, name, cx)?;
        let mut node = Self::node_of(&part.look);
        node.drawn_by = DrawnBy::App(AppPart {
            widget: table.id,
            part: Some(part.id),
        });
        let id = self.add(parent, key, node, table.at)?;
        Ok((id, part.look))
    }

    fn part_text(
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
        });
        self.add(parent, key, node, table.at)
    }
}
