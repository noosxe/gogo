//! The inline `setting-toggle` widget (design 26 §5): the switch of one app-only setting
//! (§4.9), built from the `settings` source into app nodes under the widget's slot.
//!
//! The label, the hint and the switch's state are the app's ([`APP_TOGGLES`]): no skin
//! can reword a privacy switch or show it in the wrong state. The switch has no action in
//! the skin's table: the app takes a press on it ([`ToggleSlot`]) and runs
//! `settings.set_app`, which no skin can bind.
//!
//! A skin may style the parts, but not so as to disguise a consent switch (S7): every part
//! opaque (at least 0.9), in its place (no offset, no negative margin), its text at least
//! 11 px and opaque at 4.5:1 against the solid fill under it, and the knob and the
//! switch's edge at 3:1. A skin's look that is not is dropped for the app's own, and
//! [`Bound::disguised`](super::Bound) says so, for `--check-skin` to warn about
//! ([`SkinPackage::toggle_problems`]).
//!
//! The switch is the whole line: the label, the track and the state word. It is named by
//! the label, a press on the label turns it, and its target is at least 24 px tall however
//! slim the track looks.

use gogo_contract::Value;
use gogo_contract::settings::{APP_TOGGLES, app_toggle};
use gogo_ui_ir::{
    Align, Color, Dim, Direction, Fill, Justify, Node, NodeId, Paint, Position, Role, Shape, Sides,
    Stroke,
};

use super::env_table::Table;
use super::paint_rules::{LEAST_CONTRAST, LEAST_EDGE, blend, contrast};
use super::style::Computed;
use super::{BindErrorKind, Binder, Cx, R, WidgetSlot};
use crate::ast::Node as AstNode;
use crate::package::SkinPackage;

/// What the app needs to turn the setting behind one switch on or off.
#[derive(Debug, Clone)]
pub struct ToggleSlot {
    /// The switch.
    pub switch: NodeId,
    /// The setting, one of [`APP_TOGGLES`].
    pub key: &'static str,
    /// Whether it is on now, as the `settings` source says.
    pub on: bool,
    /// The widget's node: the app arms the switch only while all under it is in sight.
    pub node: NodeId,
}

/// The least size of the text, in px.
const LEAST_TEXT: f32 = 11.0;
/// The least opacity of a part.
const LEAST_OPACITY: f32 = 0.9;
/// The least height of the switch's target, in px.
const LEAST_TARGET: f32 = 24.0;

/// The app's own layout of a part, before any style.
pub(super) fn defaults(part: &str, c: &mut Computed) {
    let layout = &mut c.layout;
    match part {
        "frame" => {
            layout.row_gap = 4.0;
            layout.padding = Sides {
                top: 4.0,
                right: 0.0,
                bottom: 4.0,
                left: 0.0,
            };
        }
        "label" => {
            layout.grow = 1.0;
            layout.min_width = Dim::Px(0.0);
            c.text.wrap = true;
        }
        "switch" => {
            layout.direction = Direction::Row;
            layout.align_items = Some(Align::Center);
            layout.width = Dim::Px(34.0);
            layout.height = Dim::Px(18.0);
            layout.padding = Sides::all(2.0);
            layout.shrink = 0.0;
            c.paint.border = [Some(Stroke {
                width: 1.0,
                color: c.text.color,
            }); 4];
            c.paint.radius = [9.0; 4];
        }
        "hint" => {
            c.text.size = (c.text.size - 2.0).max(10.0);
            c.text.wrap = true;
        }
        _ => {}
    }
}

impl<'a> Binder<'a> {
    /// Builds the switch under the slot's node.
    pub(super) fn setting_toggle(
        &mut self,
        n: &'a AstNode,
        slot: &WidgetSlot,
        key: &str,
        cx: &Cx,
    ) -> R<()> {
        let setting = slot
            .props
            .iter()
            .find(|(k, _)| k == "setting")
            .map(|(_, v)| v.display())
            .unwrap_or_default();
        let Some(toggle) = app_toggle(&setting) else {
            let known: Vec<&str> = APP_TOGGLES.iter().map(|t| t.key).collect();
            return Err(self.fail(
                BindErrorKind::Missing(format!(
                    "`setting-toggle` has no switch for `{}`; it has one for {}",
                    setting.escape_debug(),
                    known.join(", ")
                )),
                Some(n.span),
            ));
        };
        let table = Table {
            node: n,
            widget: slot.widget,
            id: slot.id,
            at: n.span,
            game: Value::Null,
            menu: false,
            safe: false,
        };
        let on = self.setting_value(toggle.key);
        let table = Table {
            safe: !self.held(&table, slot.node, cx)?,
            ..table
        };
        if table.safe {
            self.disguised.push(toggle.key);
        }

        let frame_key = format!("{key}/frame");
        let (frame, _) = self.part_box(&table, "frame", slot.node, &frame_key, cx)?;
        let line_key = format!("{frame_key}/line");
        let line = self.line(&table, frame, &line_key)?;
        self.part_text(
            &table,
            "label",
            line,
            &format!("{line_key}/label"),
            toggle.label,
            cx,
        )?;
        match on {
            Some(on) => {
                self.switch_part(&table, line, &format!("{line_key}/switch"), on, cx)?;
                // Said in words too, not by the knob's place alone.
                let word = if on { "On" } else { "Off" };
                let state =
                    self.part_text(&table, "hint", line, &format!("{line_key}/state"), word, cx)?;
                if let Some(node) = self.tree.node_mut(state) {
                    node.layout.shrink = 0.0;
                    node.layout.min_width = Dim::Px(24.0);
                }
                // The whole line is the switch, named by its label.
                let focus = self.line_focus(&table, cx)?;
                if let Some(node) = self.tree.node_mut(line) {
                    node.layout.min_height = Dim::Px(LEAST_TARGET);
                    node.a11y.role = Role::Switch;
                    node.a11y.name = Some(toggle.label.to_owned());
                    node.a11y.checked = Some(on);
                    node.a11y.focusable = true;
                    node.focus_paint = Some(focus);
                }
                self.toggles.push(ToggleSlot {
                    switch: line,
                    key: toggle.key,
                    on,
                    node: slot.node,
                });
            }
            None => {
                self.part_text(
                    &table,
                    "hint",
                    line,
                    &format!("{line_key}/none"),
                    "Not available",
                    cx,
                )?;
            }
        }
        self.part_text(
            &table,
            "hint",
            frame,
            &format!("{frame_key}/hint"),
            toggle.hint,
            cx,
        )?;
        Ok(())
    }

    /// Whether the skin's look of the toggle under `slot` keeps to S7 (see the module).
    fn held(&self, table: &Table<'a>, slot: NodeId, cx: &Cx) -> R<bool> {
        let outer = self.ground_under(slot);
        let frame = self.part_look(table, "frame", cx)?.look;
        let label = self.part_look(table, "label", cx)?.look;
        let switch = self.part_look(table, "switch", cx)?.look;
        let hint = self.part_look(table, "hint", cx)?.look;
        if ![&frame, &label, &switch, &hint].iter().all(|l| in_place(l)) {
            return Ok(false);
        }
        let inner = over(frame.paint.fill.as_ref(), outer);
        let reads = |look: &Computed| {
            let text = look.text.color;
            text.0[3] == 255
                && look.text.size >= LEAST_TEXT
                && against(
                    text,
                    over(look.paint.fill.as_ref(), inner.clone()),
                    LEAST_CONTRAST,
                )
        };
        if !reads(&label) || !reads(&hint) {
            return Ok(false);
        }
        // The knob on the track, and the track against what it is on: by its edge or by
        // its fill.
        let track = over(switch.paint.fill.as_ref(), inner.clone());
        let knob = switch.text.color;
        let edge = switch.paint.border.iter().flatten().any(|s| {
            s.width > 0.0 && s.color.0[3] == 255 && against(s.color, inner.clone(), LEAST_EDGE)
        });
        let set_apart = match (&track, &inner) {
            (Some(track), Some(inner)) => track
                .iter()
                .all(|t| inner.iter().all(|i| contrast(*t, *i) >= LEAST_EDGE)),
            _ => false,
        };
        Ok(knob.0[3] == 255 && against(knob, track, LEAST_EDGE) && (edge || set_apart))
    }

    /// The colours under `node`, from the fills of it and its ancestors: every colour a
    /// gradient goes through. `None` when nothing opaque is there.
    fn ground_under(&self, node: NodeId) -> Option<Vec<Color>> {
        let mut layers = Vec::new();
        let mut at = Some(node);
        while let Some(id) = at {
            if let Some(fill) = self.tree.get(id)?.paint.fill.as_ref() {
                let colours = colours(fill);
                let opaque = colours.iter().all(|c| c.0[3] == 255);
                layers.push(colours);
                if opaque {
                    let base = layers.pop()?;
                    return Some(layers.iter().rev().fold(base, |under, top| on(top, &under)));
                }
            }
            at = self.tree.parent(id);
        }
        None
    }

    /// The switch's look while it has the focus: the ring of the track's focus look,
    /// around the whole line.
    fn line_focus(&self, table: &Table<'a>, cx: &Cx) -> R<Paint> {
        let look = self.part_look(table, "switch", cx)?.look;
        let focus = self.part_focus(table, "switch", &look, cx)?;
        let ring = focus
            .ring
            .filter(|r| r.color.0[3] == 255)
            .map(|r| Stroke {
                width: r.width.max(2.0),
                ..r
            })
            .unwrap_or(Stroke {
                width: 2.0,
                color: look.text.color,
            });
        Ok(Paint {
            ring: Some(ring),
            radius: [4.0; 4],
            ..Paint::default()
        })
    }

    /// The key's value in the `settings` source: `None` when it isn't listed or isn't
    /// a yes or no.
    fn setting_value(&self, key: &str) -> Option<bool> {
        // The app's data alone: no `let` or parameter of the skin can stand in for it.
        let scope = self.b.scope;
        let rows = match crate::expr::Scope::var(scope, "settings") {
            Some(Value::List(rows)) => rows.clone(),
            _ => match crate::expr::Scope::call(scope, "settings", &[]) {
                Some(Ok(Value::List(rows))) => rows,
                _ => return None,
            },
        };
        rows.iter().find_map(|row| {
            let Value::Map(m) = row else { return None };
            if m.get("key").map(Value::display).as_deref() != Some(key) {
                return None;
            }
            match m.get("value") {
                Some(Value::Bool(b)) => Some(*b),
                _ => None,
            }
        })
    }

    /// The switch's track: its knob at the end and filled when on.
    fn switch_part(
        &mut self,
        table: &Table<'a>,
        parent: NodeId,
        key: &str,
        on: bool,
        cx: &Cx,
    ) -> R<NodeId> {
        let (id, look) = self.part_box(table, "switch", parent, key, cx)?;
        let color = look.text.color;
        let mut knob = Node::container();
        knob.layout.width = Dim::Px(12.0);
        knob.layout.height = Dim::Px(12.0);
        knob.layout.shrink = 0.0;
        knob.paint.shape = Shape::Circle;
        knob.paint.border = [Some(Stroke { width: 1.5, color }); 4];
        if on {
            knob.paint.fill = Some(Fill::Solid(color));
        }
        knob.drawn_by = self.tree.get(id).map(|n| n.drawn_by).unwrap_or_default();
        self.add(id, &format!("{key}/knob"), knob, table.at)?;
        if let Some(node) = self.tree.node_mut(id) {
            node.layout.justify = Some(if on { Justify::End } else { Justify::Start });
        }
        Ok(id)
    }
}

/// The colours `fill` makes over `under`.
fn over(fill: Option<&Fill>, under: Option<Vec<Color>>) -> Option<Vec<Color>> {
    let Some(fill) = fill else { return under };
    let top = colours(fill);
    if top.iter().all(|c| c.0[3] == 255) {
        return Some(top);
    }
    under.map(|under| on(&top, &under))
}

/// Each of `top` over each of `under`.
fn on(top: &[Color], under: &[Color]) -> Vec<Color> {
    top.iter()
        .flat_map(|t| under.iter().map(|u| blend(*t, *u)))
        .collect()
}

/// The colours of a fill: a gradient's stops.
fn colours(fill: &Fill) -> Vec<Color> {
    match fill {
        Fill::Solid(c) => vec![*c],
        Fill::Linear { stops, .. } | Fill::Radial { stops } => {
            stops.iter().map(|s| s.color).collect()
        }
        // A fill this binder doesn't know: nothing to judge against.
        _ => Vec::new(),
    }
}

/// Whether `c` stands out from every one of `ground` by `least`; never on an unknown one.
fn against(c: Color, ground: Option<Vec<Color>>, least: f64) -> bool {
    ground.is_some_and(|g| !g.is_empty() && g.iter().all(|g| contrast(c, *g) >= least))
}

/// A part opaque enough and where the layout put it.
fn in_place(look: &Computed) -> bool {
    let m = &look.layout.margin;
    look.paint.opacity >= LEAST_OPACITY
        && look.paint.offset == (0.0, 0.0)
        && look.layout.position == Position::Relative
        && [m.top, m.right, m.bottom, m.left].iter().all(|v| *v >= 0.0)
}

/// A scope where every source is an empty list: what the toggle's look needs is the
/// skin's styles and the page around it, not the data.
struct Empty;

impl crate::expr::Scope for Empty {
    fn var(&self, _: &str) -> Option<&Value> {
        static NONE: Value = Value::List(Vec::new());
        Some(&NONE)
    }
    fn param(&self, _: &str) -> Option<&Value> {
        None
    }
    fn token(&self, _: &str) -> Option<&Value> {
        None
    }
    fn call(&self, _: &str, _: &[&Value]) -> Option<Result<Value, crate::expr::CallError>> {
        Some(Ok(Value::List(Vec::new())))
    }
    fn now(&self) -> f64 {
        0.0
    }
}

impl SkinPackage {
    /// What `--check-skin` warns about the setting toggles of the `settings` route: one
    /// line per mode whose look of a toggle would disguise it, which the app then draws in
    /// its own look. A route that doesn't bind without data is not judged here.
    #[must_use]
    pub fn toggle_problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.routes.contains_key("settings") {
            return out;
        }
        let ui = crate::bind::UiState::defaults(&self.manifest);
        for mode in &self.manifest.modes {
            let binding = crate::bind::Binding {
                scope: &Empty,
                ui: &ui,
                mode: *mode,
                default: None,
            };
            if let Ok(bound) = self.bind("settings", &binding) {
                for key in bound.disguised {
                    out.push(format!(
                        "the `{key}` setting-toggle, {} mode: its styles would hide or blur \
                         the switch (S7); the app's own look is drawn",
                        mode.name()
                    ));
                }
            }
        }
        out
    }
}
