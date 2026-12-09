//! What a `menu` or a `select` opens (design 27 §5.3): the tree holds only the control,
//! and the app draws the popup from these.

use gogo_contract::Value;
use gogo_ui_ir::{ActionRef, Color, Effect, Fill, NodeId, Paint, TextStyle};

use super::paint_rules::{LEAST_CONTRAST, LEAST_EDGE, plain_paint};
use super::style::{Computed, TextCtx};
use super::{Binder, Binding, R, UiState};
use crate::package::SkinPackage;

/// The smallest and largest text a popup takes from a skin, in px (S7: 11 at the least).
const LEAST_TEXT: f32 = 11.0;
const MOST_TEXT: f32 = 24.0;
/// The largest corner radius, so a row stays inside the box.
const MOST_RADIUS: f32 = 16.0;

/// The popup behind one control of the tree.
#[derive(Debug, Clone)]
pub struct PopupSlot {
    /// The `menu` or `select` node.
    pub node: NodeId,
    pub content: PopupContent,
    /// How the skin styles the popup; `None`: the app's own look (design 26 §5).
    pub look: Option<PopupLook>,
}

/// What a skin gives a menu or select popup, held to S7 (design 26 §5). Paint and font
/// only: size, padding, row height and place stay the app's.
#[derive(Debug, Clone, PartialEq)]
pub struct PopupLook {
    /// The box: an opaque solid fill, border, radius and box shadows.
    pub frame: Paint,
    /// A row's text.
    pub item: TextStyle,
    /// Shown in capitals.
    pub upper: bool,
    /// The row that is the select's value, or a menu's highlighted one.
    pub chosen: Paint,
    pub chosen_text: TextStyle,
    /// The key hint beside a row, on the box's fill.
    pub hint: TextStyle,
    /// The ring on the focused row.
    pub ring: Color,
    /// A row that can't be chosen, and the buttons at the ends of a long list: the item's
    /// colour fainter where that still reads, else the item's own.
    pub dim: Color,
}

fn solid(paint: &Paint) -> Option<Color> {
    match paint.fill {
        Some(Fill::Solid(c)) if c.0[3] == 255 => Some(c),
        _ => None,
    }
}

/// The most a popup's drop shadow may reach in offset and blur, and grow, in px.
const MOST_SHADOW: f32 = 16.0;
const MOST_SPREAD: f32 = 4.0;

/// `text` held to what a popup row can show whole: its size, spacing, stretch, line height
/// and weight. The app keeps the alignment, the lines and the wrapping.
fn bounded(text: &TextCtx) -> TextCtx {
    let mut t = text.clone();
    t.size = t.size.clamp(LEAST_TEXT, MOST_TEXT);
    t.tracking = t.tracking.clamp(-0.05, 0.3);
    t.width = t.width.clamp(75.0, 125.0);
    t.line_height = t.line_height.map(|h| h.max(1.0));
    t.weight = t.weight.max(300.0);
    t.bloom = None;
    t.align = gogo_ui_ir::TextAlign::Start;
    t.wrap = false;
    t.max_lines = 1;
    t
}

/// The drop shadows of `paint` within bounds; an inner shadow, a glow or any other effect
/// would draw over what is beside the popup or inside its rows.
fn shadows(paint: &mut Paint) {
    let held = |v: f32| v.clamp(-MOST_SHADOW, MOST_SHADOW);
    paint.effects = paint
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Shadow {
                dx,
                dy,
                blur,
                spread,
                color,
            } => Some(Effect::Shadow {
                dx: held(*dx),
                dy: held(*dy),
                blur: blur.clamp(0.0, MOST_SHADOW),
                spread: spread.clamp(-MOST_SPREAD, MOST_SPREAD),
                color: *color,
            }),
            _ => None,
        })
        .collect();
}

impl<'a> Binder<'a> {
    /// [`popup_look`](Self::popup_look_of), once per skin a bind draws from.
    pub(super) fn popup_look(&mut self) -> R<Option<PopupLook>> {
        let at = std::ptr::from_ref(self.code);
        if let Some((was, look)) = &self.popup_cache
            && *was == at
        {
            return Ok(look.clone().ok());
        }
        let look = self.popup_look_of()?;
        self.popup_cache = Some((at, look.clone()));
        Ok(look.ok())
    }

    /// The look the skin's styles `popup`, `popup.item`, `popup.item.chosen` and
    /// `popup.hint` give every popup; `Err` says why a skin that styled its popups gets
    /// the app's look instead, and `Ok(None)`-like silence is a skin with no `popup`
    /// style (the `Err` then is empty).
    ///
    /// Held to S7 as a whole: text at 4.5:1 on the fill under it, a border and the ring at
    /// 3:1, the chosen row set apart by 3:1 of fill or border, opaque solid fills, bounded
    /// text and shadows. What a style leaves out is derived from the app's own text and
    /// from the rest: a chosen row with no fill is the item's colours swapped.
    pub(crate) fn popup_look_of(&self) -> R<Result<PopupLook, String>> {
        if !self.code.styles.contains_key("popup") {
            return Ok(Err(String::new()));
        }
        let part = |name: &str, base: &TextCtx| -> R<Computed> {
            let layers = self.layers(name, None, &[])?;
            self.compute_with(&layers, None, true, &[], base, |_| {})
        };
        // The app's own text is what a style that sets nothing leaves.
        let frame = part("popup", &TextCtx::default())?;
        let item = part("popup.item", &frame.text)?;
        let chosen = part("popup.item.chosen", &item.text)?;
        let hint = part("popup.hint", &item.text)?;
        let no = |why: &str| Ok(Err(why.to_owned()));

        let Some(ground) = solid(&frame.paint) else {
            return no("the `popup` style's fill is not an opaque solid colour");
        };
        let (item_ctx, hint_ctx) = (bounded(&item.text), bounded(&hint.text));
        let (item_text, hint_text) = (item_ctx.run(), hint_ctx.run());

        let mut chosen_paint = plain_paint(Paint::default(), &chosen.paint);
        let mut chosen_text = bounded(&chosen.text).run();
        if self.code.styles.contains_key("popup.item.chosen") && chosen_paint.fill.is_some() {
            // Its own colours.
        } else {
            chosen_paint.fill = Some(Fill::Solid(item_text.color));
            if chosen.text.color == item.text.color {
                chosen_text.color = ground;
            }
        }
        let Some(lit) = solid(&chosen_paint) else {
            return no("the `popup.item.chosen` style's fill is not an opaque solid colour");
        };
        chosen_paint.effects.clear();
        let mut frame_paint = plain_paint(Paint::default(), &frame.paint);
        frame_paint.radius = frame_paint.radius.map(|r| r.min(MOST_RADIUS));
        shadows(&mut frame_paint);
        // The box has no ring of its own: the app draws one on the focused row.
        frame_paint.ring = None;
        let ring = chosen_paint
            .ring
            .map_or(item_text.color, |stroke| stroke.color);
        chosen_paint.ring = None;

        let ratio = super::paint_rules::contrast;
        let reads = |text: Color, on: Color| text.0[3] == 255 && ratio(text, on) >= LEAST_CONTRAST;
        let sets_apart = |c: Color| c.0[3] == 255 && ratio(c, ground) >= LEAST_EDGE;
        if !reads(item_text.color, ground) {
            return no("the text of `popup.item` is under 4.5:1 on the box's fill");
        }
        if !reads(hint_text.color, ground) {
            return no("the text of `popup.hint` is under 4.5:1 on the box's fill");
        }
        if !reads(chosen_text.color, lit) {
            return no("the text of `popup.item.chosen` is under 4.5:1 on its fill");
        }
        if !frame_paint
            .border
            .iter()
            .flatten()
            .all(|s| sets_apart(s.color))
        {
            return no("the border of `popup` is under 3:1 on the box's fill");
        }
        if !sets_apart(ring) {
            return no("the focus ring of the popup's rows is under 3:1 on the box's fill");
        }
        let marked = sets_apart(lit)
            || chosen_paint
                .border
                .iter()
                .flatten()
                .any(|s| sets_apart(s.color));
        if !marked {
            return no(
                "the `popup.item.chosen` row is not set apart from the box: its fill or its border must be 3:1 against the box's fill",
            );
        }
        // Fainter, for a row that can't be chosen and the buttons at an end, where it
        // still reads.
        let faint = super::paint_rules::blend(
            Color([
                item_text.color.0[0],
                item_text.color.0[1],
                item_text.color.0[2],
                0xa6,
            ]),
            ground,
        );
        let dim = if reads(faint, ground) {
            faint
        } else {
            item_text.color
        };
        Ok(Ok(PopupLook {
            frame: frame_paint,
            item: item_text,
            upper: item.text.upper,
            chosen: chosen_paint,
            chosen_text,
            hint: hint_text,
            ring,
            dim,
        }))
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PopupContent {
    /// A `menu`'s items whose `when` holds, in document order.
    Menu(Vec<MenuEntry>),
    /// A `select`'s options, in the order the skin or the data gave them. Choosing one
    /// runs the node's own action with that option as `{value}`.
    Select(Vec<SelectOption>),
}

/// One `item` of a `menu`.
#[derive(Debug, Clone)]
pub struct MenuEntry {
    /// The visible text.
    pub label: String,
    /// The accessible name: `label=`, or the text (S14).
    pub name: String,
    pub icon: Option<String>,
    /// A key hint to show. It is not a shortcut.
    pub key: Option<String>,
    /// What choosing the item does; `None` for an item without an action.
    pub action: Option<ActionRef>,
}

/// One option of a `select`.
#[derive(Debug, Clone)]
pub struct SelectOption {
    /// What `{value}` is when this one is chosen: an option's `id`, or the option itself.
    pub value: Value,
    pub label: String,
    /// Whether the select shows this one.
    pub current: bool,
}

/// The options of a select whose value is `raw`.
pub(crate) fn select_options(raw: &Value, options: &[Value]) -> Vec<SelectOption> {
    let id_of = |v: &Value| match v {
        Value::Map(m) => m.get("id").cloned().unwrap_or(Value::Null),
        v => v.clone(),
    };
    let chosen = id_of(raw).display();
    options
        .iter()
        .map(|option| {
            let value = id_of(option);
            let id = value.display();
            let label = match option {
                Value::Map(m) => m.get("name").map_or_else(|| id.clone(), Value::display),
                _ => id.clone(),
            };
            // Without regard to case: a skin may show `Wayland` for the word `wayland`.
            let current = !chosen.is_empty() && id.eq_ignore_ascii_case(&chosen);
            SelectOption {
                value,
                label,
                current,
            }
        })
        .collect()
}

/// A scope with no data: what a popup's styles need is the skin's tokens.
struct Nothing;

impl crate::expr::Scope for Nothing {
    fn var(&self, _: &str) -> Option<&Value> {
        None
    }
    fn param(&self, _: &str) -> Option<&Value> {
        None
    }
    fn token(&self, _: &str) -> Option<&Value> {
        None
    }
    fn call(&self, _: &str, _: &[&Value]) -> Option<Result<Value, crate::expr::CallError>> {
        None
    }
    fn now(&self) -> f64 {
        0.0
    }
}

impl SkinPackage {
    /// Why the skin's popup styles are not used, one line for each mode it draws in; none
    /// when it has no `popup` style or the look holds (design 26 §5, S7). The app draws
    /// its own popup look instead of one that fails, so this is how an author finds out.
    #[must_use]
    pub fn popup_problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for mode in &self.manifest.modes {
            let ui = UiState::defaults(&self.manifest);
            let binding = Binding {
                scope: &Nothing,
                ui: &ui,
                mode: *mode,
                default: None,
            };
            let overrides = std::collections::BTreeSet::new();
            let why = Binder::new(self, &binding, &overrides, false, "popup")
                .map_err(|e| e.to_string())
                .and_then(|b| b.popup_look_of().map_err(|e| e.to_string()));
            match why {
                Ok(Ok(_)) => {}
                Ok(Err(why)) if why.is_empty() => {}
                Ok(Err(why)) | Err(why) => out.push(format!(
                    "popup styles, {} mode: {why}; the app's own popup look is drawn",
                    mode.name()
                )),
            }
        }
        out
    }
}
