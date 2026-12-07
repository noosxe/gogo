//! The inline `plan-card` widget (design 26 §5): a plan the app planned, built into app
//! nodes under the widget's slot from the skin's part styles.
//!
//! The binder never plans anything. The app says what it has for the slot in
//! [`Lists::plans`], and the card is built only when a plan is ready; the slot is reported
//! in [`PlanSlot`] either way, so the app knows which previews to ask for. Confirm and
//! Cancel carry no action: the app answers them itself, with the dwell and the fresh press
//! of the safety flow (design 25 §4), exactly as it answers the modal card.
//!
//! What a skin may do to the card is bounded as S7 asks, here at bind time because the
//! static checks of the loader are not built: text of at least 11 px, controls of at least
//! 24 × 24 px, a card at least 280 px wide, parts opaque, no part moved out of the flow or
//! visually offset, no margin that pulls a part over another, no shadow, glow or blur, text
//! that wraps in full (no line limit, no negative tracking, a line height of at least 1)
//! and is opaque at 4.5:1 against the solid fill under it. Text that is not falls back, with
//! the whole card, to black on white. The app also refuses to arm a card it can't read in
//! full or that something covers.

use gogo_ui_ir::{
    ActionRef, Align, Color, Dim, Direction, Effect, Fill, Justify, NodeId, Paint, Position, Role,
    Sides, Stroke,
};

use super::env_table::{Control, Table};
use super::style::Computed;
use super::{Binder, Cx, R, WidgetSlot};

/// The most steps a card shows. A plan with more shows no card, so that nobody confirms
/// steps they could not see (the modal card pages them).
pub const MAX_STEPS: usize = 8;

/// The widest a card is made to read as one line of prose, in px.
const LEAST_WIDTH: f32 = 280.0;
/// The least size of a control, in px.
const LEAST_TARGET: f32 = 24.0;
/// The least size of text, in px.
const LEAST_TEXT: f32 = 11.0;
/// The least contrast of text against the fill under it.
const LEAST_CONTRAST: f64 = 4.5;
/// The least width of a focus ring, in px.
const LEAST_RING: f32 = 2.0;

/// What the app shows in one inline card: a plan, worded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    /// "Update to 1.5.0?".
    pub title: String,
    /// The confirm button's word under `labels="verb"`; empty is "Confirm".
    pub verb: String,
    /// What the plan calls for, when more than a plain confirmation ("Destructive").
    pub badge: Option<String>,
    /// One line per step, in order.
    pub steps: Vec<String>,
    /// The totals line, if the plan has numbers.
    pub totals: Option<String>,
    /// What the user should know first.
    pub warnings: Vec<String>,
    /// Whether it can be undone.
    pub reversible: bool,
    /// Whether it calls for the destructive tier.
    pub destructive: bool,
    /// The game or thing it is about, shown as a line of its own; empty when there is none.
    pub subject: String,
    /// The plan came to differ from the one the user was looking at.
    pub changed: bool,
    /// Which plan this is: the controls are keyed by it, so focus does not stay on those
    /// of another.
    pub serial: u64,
}

/// An inline `plan-card` in the tree.
#[derive(Debug, Clone)]
pub struct PlanSlot {
    /// The tree key of the widget, which [`Lists::plans`](super::Lists) is keyed by.
    pub key: String,
    /// The node the widget occupies.
    pub node: NodeId,
    /// The action to plan (`for=` with its `args=`).
    pub action: Option<ActionRef>,
    /// Confirm and Cancel, once a plan is shown.
    pub confirm: Option<NodeId>,
    pub cancel: Option<NodeId>,
}

/// The app's own layout of a part, before any style.
pub(super) fn defaults(part: &str, c: &mut Computed) {
    let layout = &mut c.layout;
    let pad = |v: f32, h: f32| Sides {
        top: v,
        right: h,
        bottom: v,
        left: h,
    };
    match part {
        "frame" => {
            layout.direction = Direction::Column;
            layout.row_gap = 8.0;
            layout.padding = pad(12.0, 12.0);
            c.paint.border = [Some(Stroke {
                width: 1.0,
                color: c.text.color,
            }); 4];
            c.paint.radius = [6.0; 4];
        }
        "body" => {
            layout.direction = Direction::Column;
            layout.row_gap = 6.0;
            layout.grow = 1.0;
        }
        "header" => {
            layout.direction = Direction::Row;
            layout.align_items = Some(Align::Center);
            layout.column_gap = 8.0;
        }
        "title" => {
            c.text.weight = 700.0;
            c.text.wrap = true;
            layout.grow = 1.0;
            layout.min_width = Dim::Px(0.0);
        }
        "badge" => {
            c.text.size = (c.text.size - 2.0).max(LEAST_TEXT);
            layout.padding = pad(1.0, 6.0);
            c.paint.border = [Some(Stroke {
                width: 1.0,
                color: c.text.color,
            }); 4];
            c.paint.radius = [4.0; 4];
        }
        "steps" => {
            layout.direction = Direction::Column;
            layout.row_gap = 2.0;
        }
        "step" | "totals" | "warning" | "footnote" => {
            c.text.wrap = true;
            layout.min_width = Dim::Px(0.0);
        }
        "actions" => {
            layout.direction = Direction::Row;
            layout.justify = Some(Justify::End);
            layout.align_items = Some(Align::Center);
            layout.column_gap = 8.0;
        }
        "confirm" | "cancel" => {
            layout.direction = Direction::Row;
            layout.align_items = Some(Align::Center);
            layout.justify = Some(Justify::Center);
            layout.shrink = 0.0;
            layout.padding = pad(4.0, 12.0);
            c.paint.border = [Some(Stroke {
                width: 1.0,
                color: c.text.color,
            }); 4];
            c.paint.radius = [4.0; 4];
        }
        _ => {}
    }
}

/// The parts with text of their own.
const TEXT_PARTS: [&str; 8] = [
    "title", "badge", "step", "totals", "warning", "footnote", "confirm", "cancel",
];

/// `look` held to S7's bounds, whatever the skin set. `safe`: the skin's text can't be read,
/// so the card is black on white.
pub(super) fn clamp(part: &str, look: &mut Computed, safe: bool) {
    let atleast = |d: Dim, least: f32| match d {
        Dim::Px(v) => Dim::Px(v.max(least)),
        _ => Dim::Px(least),
    };
    look.text.size = look.text.size.max(LEAST_TEXT);
    look.paint.opacity = 1.0;
    look.paint.offset = (0.0, 0.0);
    look.layout.position = Position::Relative;
    let m = &mut look.layout.margin;
    *m = Sides {
        top: m.top.max(0.0),
        right: m.right.max(0.0),
        bottom: m.bottom.max(0.0),
        left: m.left.max(0.0),
    };
    look.paint.effects.retain(|e| {
        !matches!(
            e,
            Effect::Shadow { .. } | Effect::Glow { .. } | Effect::BackdropBlur { .. }
        )
    });
    if TEXT_PARTS.contains(&part) {
        // Sized by what it holds, so no text is cut by a box too small for it. A control
        // keeps the height the skin gave it: its least size is below.
        if !matches!(part, "confirm" | "cancel") {
            look.layout.height = Dim::Auto;
            look.layout.max_height = Dim::Auto;
        }
        look.text.wrap = true;
        look.text.max_lines = 0;
        look.text.tracking = look.text.tracking.max(0.0);
        look.text.line_height = look.text.line_height.map(|l| l.max(1.0));
    }
    if safe {
        look.text.color = Color::BLACK;
        look.paint.fill = (part == "frame").then_some(Fill::Solid(Color::WHITE));
    }
    match part {
        "confirm" | "cancel" => {
            look.layout.min_width = atleast(look.layout.min_width, LEAST_TARGET);
            look.layout.min_height = atleast(look.layout.min_height, LEAST_TARGET);
            look.layout.max_width = Dim::Auto;
            look.layout.max_height = Dim::Auto;
        }
        "frame" => look.layout.min_width = atleast(look.layout.min_width, LEAST_WIDTH),
        _ => {}
    }
}

/// The focus paint of a control: what shows when it is focused. Only a ring may differ from
/// the control's own look, so a focused control is as readable as it is, and always shows
/// that it is focused.
pub(super) fn clamp_focus(focus: &mut Paint, own: &Paint, text: Color) {
    focus.opacity = 1.0;
    focus.offset = (0.0, 0.0);
    focus.fill = own.fill.clone();
    focus.effects.retain(|e| {
        !matches!(
            e,
            Effect::Shadow { .. } | Effect::Glow { .. } | Effect::BackdropBlur { .. }
        )
    });
    let ring = match focus.ring {
        Some(r) if r.color.0[3] == 255 => Stroke {
            width: r.width.max(LEAST_RING),
            ..r
        },
        _ => Stroke {
            width: LEAST_RING,
            color: text,
        },
    };
    focus.ring = Some(ring);
}

fn luminance(c: Color) -> f64 {
    let channel = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(c.0[0]) + 0.7152 * channel(c.0[1]) + 0.0722 * channel(c.0[2])
}

/// `top` painted over the opaque `under`.
fn blend(top: Color, under: Color) -> Color {
    let a = f32::from(top.0[3]) / 255.0;
    let mix = |t: u8, u: u8| (f32::from(t) * a + f32::from(u) * (1.0 - a)).round() as u8;
    Color([
        mix(top.0[0], under.0[0]),
        mix(top.0[1], under.0[1]),
        mix(top.0[2], under.0[2]),
        255,
    ])
}

fn contrast(a: Color, b: Color) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The parts whose fill can be under the text of `part`, nearest first.
fn grounds(part: &str) -> &'static [&'static str] {
    match part {
        "title" | "badge" => &["header", "body", "frame"],
        "step" => &["steps", "body", "frame"],
        "confirm" | "cancel" => &["actions", "frame"],
        _ => &["body", "frame"],
    }
}

/// What the skin chose for a card.
struct Choice<'v> {
    /// `labels="generic"`: confirm says "Confirm", not the verb.
    generic: bool,
    /// `layout="side"`.
    side: bool,
    markers: &'v str,
}

impl<'a> Binder<'a> {
    /// Reports the slot, and builds the card under it when the app has a plan for it.
    pub(super) fn plan_card(
        &mut self,
        n: &'a crate::ast::Node,
        slot: &WidgetSlot,
        key: &str,
        cx: &Cx,
    ) -> R<()> {
        let mut out = PlanSlot {
            key: key.to_owned(),
            node: slot.node,
            action: slot.action,
            confirm: None,
            cancel: None,
        };
        let view = self
            .lists
            .and_then(|l| l.plans.get(key))
            .filter(|v| v.steps.len() <= MAX_STEPS)
            .cloned();
        if let Some(view) = view {
            let table = Table {
                node: n,
                widget: slot.widget,
                id: slot.id,
                at: n.span,
                game: gogo_contract::Value::Null,
                menu: false,
                safe: false,
            };
            let table = Table {
                safe: !self.legible(&table, cx)?,
                ..table
            };
            let variant = |name: &str| {
                slot.variants
                    .iter()
                    .find(|(v, _)| v.name == name)
                    .map(|(_, chosen)| *chosen)
            };
            let choice = Choice {
                generic: variant("labels") == Some("generic"),
                side: variant("layout") == Some("side"),
                markers: variant("markers").unwrap_or("number"),
            };
            (out.confirm, out.cancel) =
                self.plan_nodes(&table, slot.node, &view, key, &choice, cx)?;
        }
        self.plans.push(out);
        Ok(())
    }

    /// Whether the text of the skin's card can be read as it styled it: opaque, and at
    /// 4.5:1 against the nearest solid fill under it. A gradient or a translucent fill, or
    /// none at all, can't be judged.
    fn legible(&self, table: &Table<'a>, cx: &Cx) -> R<bool> {
        for part in TEXT_PARTS {
            let look = self.part_look(table, part, cx)?.look;
            let text = look.text.color;
            if text.0[3] != 255 {
                return Ok(false);
            }
            // From the part out to the first opaque fill, then back in: a translucent
            // fill is seen over what is under it.
            let mut over = Vec::new();
            let mut ground = None;
            for name in std::iter::once(part).chain(grounds(part).iter().copied()) {
                let paint = if name == part {
                    look.paint.clone()
                } else {
                    self.part_look(table, name, cx)?.look.paint
                };
                match paint.fill {
                    None => {}
                    Some(Fill::Solid(c)) if c.0[3] == 255 => {
                        ground = Some(c);
                        break;
                    }
                    Some(Fill::Solid(c)) => over.push(c),
                    Some(_) => return Ok(false),
                }
            }
            let ground =
                ground.map(|base| over.iter().rev().fold(base, |under, c| blend(*c, under)));
            if !ground.is_some_and(|g| contrast(text, g) >= LEAST_CONTRAST) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn plan_nodes(
        &mut self,
        table: &Table<'a>,
        slot: NodeId,
        view: &PlanView,
        key: &str,
        choice: &Choice<'_>,
        cx: &Cx,
    ) -> R<(Option<NodeId>, Option<NodeId>)> {
        let Choice {
            generic,
            side,
            markers,
        } = *choice;
        let frame_key = format!("{key}/frame");
        let (frame, _) = self.part_box(table, "frame", slot, &frame_key, cx)?;
        if let Some(node) = self.tree.node_mut(frame) {
            node.a11y.role = Role::Group;
            node.a11y.name = Some(view.title.clone());
        }
        let body_key = format!("{frame_key}/body");
        let (body, _) = self.part_box(table, "body", frame, &body_key, cx)?;
        // Side by side: the steps next to the header and the notes.
        let (head, notes) = if side {
            if let Some(node) = self.tree.node_mut(body) {
                node.layout.direction = Direction::Row;
                node.layout.column_gap = 12.0;
            }
            let start = self.plan_column(table, body, &format!("{body_key}/start"))?;
            let end = self.plan_column(table, body, &format!("{body_key}/end"))?;
            (start, end)
        } else {
            (body, body)
        };

        let header_key = format!("{body_key}/header");
        let (header, _) = self.part_box(table, "header", head, &header_key, cx)?;
        self.part_text(
            table,
            "title",
            header,
            &format!("{header_key}/title"),
            &view.title,
            cx,
        )?;
        // Whatever the plan calls for is shown, whether or not the skin hid the badge.
        if let Some(badge) = &view.badge {
            self.part_text(
                table,
                "badge",
                header,
                &format!("{header_key}/badge"),
                badge,
                cx,
            )?;
        }

        if !view.subject.is_empty() {
            let at = format!("{body_key}/subject");
            self.part_text(table, "footnote", head, &at, &view.subject, cx)?;
        }
        if view.changed {
            let at = format!("{body_key}/changed");
            let said = "The plan changed. Check it again.";
            self.part_text(table, "warning", head, &at, said, cx)?;
        }
        let steps_key = format!("{body_key}/steps");
        let steps_in = if side { notes } else { body };
        let (steps, _) = self.part_box(table, "steps", steps_in, &steps_key, cx)?;
        if let Some(node) = self.tree.node_mut(steps) {
            node.a11y.role = Role::List;
        }
        for (i, text) in view.steps.iter().enumerate() {
            let mark = match markers {
                "number" => format!("{}. ", i + 1),
                "arrow" => "\u{2192} ".to_owned(),
                _ => String::new(),
            };
            let at = format!("{steps_key}/step:{i}");
            self.part_text(table, "step", steps, &at, &format!("{mark}{text}"), cx)?;
        }
        if let Some(totals) = &view.totals {
            let at = format!("{body_key}/totals");
            self.part_text(table, "totals", notes, &at, totals, cx)?;
        }
        for (i, warning) in view.warnings.iter().enumerate() {
            let at = format!("{body_key}/warning:{i}");
            self.part_text(
                table,
                "warning",
                notes,
                &at,
                &format!("Warning: {warning}"),
                cx,
            )?;
        }
        let (part, undo) = match (view.reversible, view.destructive) {
            (true, true) => ("warning", "This replaces data. It can be undone."),
            (true, false) => ("footnote", "This can be undone."),
            (false, _) => ("footnote", "This can't be undone."),
        };
        let at = format!("{body_key}/undo");
        self.part_text(table, part, notes, &at, undo, cx)?;
        let at = format!("{body_key}/footnote");
        self.part_text(
            table,
            "footnote",
            notes,
            &at,
            "Nothing changes until you confirm.",
            cx,
        )?;

        let actions_key = format!("{frame_key}/actions");
        let (actions, _) = self.part_box(table, "actions", frame, &actions_key, cx)?;
        let word = if generic || view.verb.is_empty() {
            "Confirm"
        } else {
            view.verb.as_str()
        };
        let confirm = Control {
            part: "confirm",
            label: word,
            name: format!("{word}: {}", view.title),
            action: None,
        };
        let cancel = Control {
            part: "cancel",
            label: "Cancel",
            name: format!("Cancel: {}", view.title),
            action: None,
        };
        // Cancel first, as on every screen of the app.
        let cancel = self.control(
            table,
            cancel,
            actions,
            &format!("{actions_key}/cancel#{}", view.serial),
            cx,
        )?;
        let confirm = self.control(
            table,
            confirm,
            actions,
            &format!("{actions_key}/confirm#{}", view.serial),
            cx,
        )?;
        Ok((Some(confirm), Some(cancel)))
    }

    /// One of the two columns of the side layout.
    fn plan_column(&mut self, table: &Table<'a>, parent: NodeId, key: &str) -> R<NodeId> {
        let id = self.line(table, parent, key)?;
        if let Some(node) = self.tree.node_mut(id) {
            node.layout.direction = Direction::Column;
            node.layout.align_items = None;
            node.layout.column_gap = 0.0;
            node.layout.row_gap = 6.0;
            node.layout.grow = 1.0;
            node.layout.min_width = Dim::Px(0.0);
        }
        Ok(id)
    }
}
