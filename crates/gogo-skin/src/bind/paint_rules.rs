//! What the bound widgets share to hold a skin's paint to S7: contrast, blending and the
//! paint a skin may give an app-owned part.

use gogo_ui_ir::{Color, Effect, Paint, Stroke};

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
