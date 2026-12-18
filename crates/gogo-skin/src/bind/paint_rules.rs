//! What the bound widgets share to hold a skin's paint to S7: contrast, blending and the
//! paint a skin may give an app-owned part.
//!
//! **Guarded widgets.** The inline `plan-card`, the `setting-toggle` and the inline
//! `env-table` are app-owned controls in the page. Each is drawn lifted: its frame
//! ([`lifted_root`]) and all under it are drawn and hit after the whole page (design 28
//! §1), so nothing the skin draws lies over it. What is left to a skin is the look of the
//! widget's parts, held here by one rule for all three:
//! - [`hold`]: a plain box (no shape, a radius of at most 16 px), no glow, backdrop blur or
//!   text bloom, a small drop shadow on the frame and the env table's buttons only
//!   ([`drop_shadow`]), lines of at most 4 px, text of 11 to 24 px and weight 300 or more,
//!   tracking of -0.05 to 0.3, stretch of 75 to 125 and a line height of at least 1;
//! - [`in_place`]: a part is opaque and where the layout put it;
//! - [`ground`]: text is judged against every colour that can be under it: the fill, and
//!   the fill with each effect drawn between it and the text at full strength;
//! - [`backing`]: the root is opaque, filled with the one colour under it when the skin
//!   left it clear, so no skin paint shows through any part of it.

use gogo_ui_ir::{Color, Effect, Fill, Paint, Position, Shape, Stroke};

use super::style::Computed;

/// The least contrast of text against the fill under it.
pub(super) const LEAST_CONTRAST: f64 = 4.5;
/// The least contrast of a border against the fill it is drawn on.
pub(super) const LEAST_EDGE: f64 = 3.0;
/// The most a border or a ring of an app-owned part may be, in px.
pub(super) const MOST_LINE: f32 = 4.0;

pub(super) fn luminance(c: Color) -> f64 {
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
pub(super) fn blend(top: Color, under: Color) -> Color {
    let a = f32::from(top.0[3]) / 255.0;
    let mix = |t: u8, u: u8| (f32::from(t) * a + f32::from(u) * (1.0 - a)).round() as u8;
    Color([
        mix(top.0[0], under.0[0]),
        mix(top.0[1], under.0[1]),
        mix(top.0[2], under.0[2]),
        255,
    ])
}

pub(super) fn contrast(a: Color, b: Color) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `own` with the colours, border, radius, ring and box shadows of `skin`. Opacity,
/// offset, shape and every other effect stay `own`'s.
pub(super) fn plain_paint(mut own: Paint, skin: &Paint) -> Paint {
    let line = |stroke: Option<Stroke>| {
        stroke.map(|s| Stroke {
            width: s.width.min(MOST_LINE),
            ..s
        })
    };
    own.fill = skin.fill.clone();
    own.border = skin.border.map(line);
    own.radius = skin.radius;
    own.ring = line(skin.ring);
    own.effects = skin
        .effects
        .iter()
        .filter(|e| matches!(e, Effect::Shadow { .. } | Effect::InnerShadow { .. }))
        .cloned()
        .collect();
    own
}

/// The most radius of a guarded part, in px.
const MOST_RADIUS: f32 = 16.0;
/// The most a drop shadow may be on a widget's frame, which it casts onto the page.
const FRAME_SHADOW: DropShadow = DropShadow {
    reach: 16.0,
    up: 16.0,
    spread: 4.0,
};
/// The most a drop shadow may be on a button of the env table, which lies under the
/// table's names and beside its values: little, and never cast upward.
const BUTTON_SHADOW: DropShadow = DropShadow {
    reach: 4.0,
    up: 0.0,
    spread: 1.0,
};
/// The least size of a guarded part's text, in px.
const LEAST_TEXT: f32 = 11.0;
/// The least size of a pinned part's text, in px: it is drawn in the app's own look.
pub(super) const LEAST_PINNED_TEXT: f32 = 8.0;
/// The most size of a guarded or pinned part's text, in px.
pub(super) const MOST_TEXT: f32 = 24.0;
/// The least and the most stretch of a guarded or pinned part's text, in percent.
pub(super) const STRETCH: (f32, f32) = (75.0, 125.0);
/// The least weight of a guarded part's text.
const LEAST_WEIGHT: f32 = 300.0;

/// The most a drop shadow of a part may be, in px.
#[derive(Debug, Clone, Copy)]
pub(super) struct DropShadow {
    /// The most offset sideways or down, and blur.
    reach: f32,
    /// The most offset upward.
    up: f32,
    spread: f32,
}

/// Whether `part` of a guarded widget is the root of its subtree, drawn lifted.
pub(super) fn lifted_root(part: &str) -> bool {
    part == "frame"
}

/// The drop shadow `part` of `widget` may cast; `None`: it may cast none.
pub(super) fn drop_shadow(widget: &str, part: &str) -> Option<DropShadow> {
    match (widget, part) {
        (_, "frame") => Some(FRAME_SHADOW),
        ("env-table", "reveal" | "edit" | "unset" | "add" | "menu") => Some(BUTTON_SHADOW),
        _ => None,
    }
}

/// `look` of a guarded part held to what can't hide or blur it (see the module), its drop
/// shadow to `shadow` ([`drop_shadow`]).
pub(super) fn hold(look: &mut Computed, shadow: Option<DropShadow>) {
    hold_paint(&mut look.paint, shadow);
    let text = &mut look.text;
    text.bloom = None;
    // `family` is a bundled one: the loader refuses any other (`fonts.rs`). If skin-shipped
    // fonts are ever accepted, guarded parts stay on the bundled families.
    text.size = text.size.clamp(LEAST_TEXT, MOST_TEXT);
    text.weight = text.weight.max(LEAST_WEIGHT);
    text.width = text.width.clamp(STRETCH.0, STRETCH.1);
    text.tracking = text.tracking.clamp(-0.05, 0.3);
    text.line_height = text.line_height.map(|l| l.max(1.0));
}

/// Why `look` is not opaque and where the layout put it, if it isn't.
pub(super) fn in_place(look: &Computed) -> Result<(), String> {
    let m = &look.layout.margin;
    if look.paint.opacity < 1.0 {
        Err("it is not fully opaque".to_owned())
    } else if look.paint.offset != (0.0, 0.0) {
        Err("it is moved by an offset".to_owned())
    } else if look.layout.position != Position::Relative {
        Err("it is taken out of its place by `position`".to_owned())
    } else if [m.top, m.right, m.bottom, m.left].iter().any(|v| *v < 0.0) {
        Err("it has a negative margin".to_owned())
    } else {
        Ok(())
    }
}

/// The paint of a guarded part, or its focus paint, held as [`hold`] says.
pub(super) fn hold_paint(paint: &mut Paint, shadow: Option<DropShadow>) {
    let line = |s: Stroke| Stroke {
        width: s.width.min(MOST_LINE),
        ..s
    };
    paint.shape = Shape::Rect;
    for r in &mut paint.radius {
        *r = r.clamp(0.0, MOST_RADIUS);
    }
    for side in &mut paint.border {
        *side = side.map(line);
    }
    paint.ring = paint.ring.map(line);
    paint.effects.retain(|e| match e {
        Effect::Glow { .. } | Effect::BackdropBlur { .. } => false,
        Effect::Shadow { .. } => shadow.is_some(),
        _ => true,
    });
    for e in &mut paint.effects {
        if let Effect::Shadow {
            dx,
            dy,
            blur,
            spread,
            ..
        } = e
        {
            let Some(most) = shadow else { continue };
            *dx = dx.clamp(-most.reach, most.reach);
            *dy = dy.clamp(-most.up, most.reach);
            *blur = blur.clamp(0.0, most.reach);
            *spread = spread.clamp(-most.spread, most.spread);
        }
    }
}

/// The colours of a fill: a gradient's stops. None for a fill this crate can't judge.
pub(super) fn colours(fill: &Fill) -> Vec<Color> {
    match fill {
        Fill::Solid(c) => vec![*c],
        Fill::Linear { stops, .. } | Fill::Radial { stops } => {
            stops.iter().map(|s| s.color).collect()
        }
        _ => Vec::new(),
    }
}

/// Each of `top` over each of `under`.
pub(super) fn on(top: &[Color], under: &[Color]) -> Vec<Color> {
    let mut out: Vec<Color> = Vec::new();
    for c in top.iter().flat_map(|t| under.iter().map(|u| blend(*t, *u))) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The colours `fill` makes over `under`. `None`: nothing opaque to judge on.
pub(super) fn over(fill: Option<&Fill>, under: Option<Vec<Color>>) -> Option<Vec<Color>> {
    let Some(fill) = fill else { return under };
    let top = colours(fill);
    if top.iter().all(|c| c.0[3] == 255) {
        return Some(top);
    }
    under.map(|under| on(&top, &under))
}

/// The colours under the text of a part with `paint`, drawn over `under`: its fill, and
/// that with each effect drawn between the fill and the text (design 28 §1: noise,
/// scanlines, reflection, inner shadow) at its full strength, alone and together.
pub(super) fn ground(paint: &Paint, under: Option<Vec<Color>>) -> Option<Vec<Color>> {
    let mut out = over(paint.fill.as_ref(), under)?;
    let alpha = |c: Color, a: f32| {
        Color([
            c.0[0],
            c.0[1],
            c.0[2],
            (a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ])
    };
    for e in &paint.effects {
        let tops = match e {
            Effect::InnerShadow { color, .. } => vec![*color],
            Effect::Scanlines { alpha: a, .. } => vec![alpha(Color::BLACK, *a)],
            Effect::Reflection { alpha: a, .. } => vec![alpha(Color::WHITE, *a)],
            Effect::Noise { amount, .. } => {
                vec![alpha(Color::BLACK, *amount), alpha(Color::WHITE, *amount)]
            }
            _ => continue,
        };
        for c in on(&tops, &out) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    Some(out)
}

/// Whether `c` stands out from every one of `ground` by `least`; never on an unknown one.
/// [`judge`] says why not.
pub(super) fn against(c: Color, ground: Option<&[Color]>, least: f64) -> bool {
    judge(c, ground, least).is_ok()
}

/// Why `c` doesn't stand out from every one of `ground` by `least`, for the load report.
///
/// The colours are the ends of what is drawn (a gradient's stops, an effect's colour at
/// full strength), and what lies between them is drawn too. So every one of them must also
/// be on the same side of `c`, all lighter or all darker: a black to white gradient under
/// grey text passes at both ends and not in the middle.
pub(super) fn judge(c: Color, ground: Option<&[Color]>, least: f64) -> Result<(), String> {
    let Some(g) = ground.filter(|g| !g.is_empty()) else {
        return Err(NOTHING_UNDER.to_owned());
    };
    let worst = g
        .iter()
        .map(|g| (contrast(c, *g), *g))
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((ratio, on)) = worst.filter(|(ratio, _)| *ratio < least) {
        return Err(format!("{ratio:.1}:1 on {} (needs {least}:1)", hex(on)));
    }
    let at = luminance(c);
    if g.iter().all(|g| luminance(*g) > at) || g.iter().all(|g| luminance(*g) < at) {
        Ok(())
    } else {
        Err(
            "what is under it is both lighter and darker than it, so somewhere it matches"
                .to_owned(),
        )
    }
}

/// Why a part can't be judged: no opaque fill under it, its own or the page's.
pub(super) const NOTHING_UNDER: &str = "nothing opaque is under it to judge it on";

/// `c` as `#rrggbb`.
pub(super) fn hex(c: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0[0], c.0[1], c.0[2])
}

/// Why text of colour `c` on `ground` can't be read (see [`judge`]), opaque text first.
pub(super) fn readable(c: Color, ground: Option<&[Color]>) -> Result<(), String> {
    if c.0[3] != 255 {
        return Err("its text colour is not opaque".to_owned());
    }
    judge(c, ground, LEAST_CONTRAST)
}

/// The fill a lifted root is drawn with: its own when that is opaque, else the colour
/// under it (the mean of a gradient's), so nothing of the page shows through. `None`:
/// nothing known is under it, and the skin's look can't be used.
pub(super) fn backing(fill: Option<&Fill>, under: Option<&[Color]>) -> Option<Fill> {
    if let Some(fill) = fill {
        let own = colours(fill);
        if !own.is_empty() && own.iter().all(|c| c.0[3] == 255) {
            return Some(fill.clone());
        }
    }
    let under = under.filter(|u| !u.is_empty())?;
    let n = under.len() as f32;
    let mean = |i: usize| (under.iter().map(|c| f32::from(c.0[i])).sum::<f32>() / n).round() as u8;
    Some(Fill::Solid(Color([mean(0), mean(1), mean(2), 255])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_on_a_gradient_must_stand_out_from_all_of_it_not_only_its_ends() {
        let grey = Color([0x76, 0x76, 0x76, 255]);
        let (black, white) = (Color::BLACK, Color::WHITE);
        // 4.5:1 or more against each end, about 1:1 in the middle.
        assert!(contrast(grey, black) >= LEAST_CONTRAST);
        assert!(contrast(grey, white) >= LEAST_CONTRAST);
        assert!(!against(grey, Some(&[black, white]), LEAST_CONTRAST));
        assert!(against(grey, Some(&[black]), LEAST_CONTRAST));
        assert!(against(
            white,
            Some(&[black, Color([40, 40, 40, 255])]),
            LEAST_CONTRAST
        ));
        // The same for a fill and an effect drawn over it at full strength.
        let paint = Paint {
            fill: Some(Fill::Solid(black)),
            effects: vec![Effect::Reflection {
                angle: 0.0,
                alpha: 1.0,
            }],
            ..Paint::default()
        };
        assert!(!against(
            grey,
            ground(&paint, None).as_deref(),
            LEAST_CONTRAST
        ));
    }
}
