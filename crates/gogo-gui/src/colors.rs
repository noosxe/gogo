//! The colours of what the app draws itself: safety screens, menus, the palette and its
//! error panel (design 25 §9). They are the app's own and never a skin's (S7), in one set
//! per mode, and follow the mode the skin is drawn in.

use gogo_skin::Mode;
use gogo_ui_ir::Color;

/// One set. Names say what a colour is for.
#[derive(Debug)]
pub(crate) struct Colors {
    /// Behind a safety screen, and behind the palette.
    pub(crate) scrim: Color,
    pub(crate) palette_scrim: Color,
    pub(crate) card: Color,
    /// The border of a card or a field.
    pub(crate) edge: Color,
    pub(crate) button: Color,
    /// The buttons that confirm and that destroy, and the label on them.
    pub(crate) primary: Color,
    pub(crate) danger: Color,
    pub(crate) on_fill: Color,
    pub(crate) field: Color,
    /// The focus ring, and the bar of a hold.
    pub(crate) ring: Color,
    /// The row of a list that is the current value or highlighted.
    pub(crate) chosen: Color,
    /// Behind selected text.
    pub(crate) selected: Color,
    pub(crate) text: Color,
    pub(crate) dim: Color,
    pub(crate) warn: Color,
    pub(crate) bad: Color,
    /// The error panel and its heading.
    pub(crate) panel: Color,
    pub(crate) panel_heading: Color,
    /// The panel that is no error ("Loading…").
    pub(crate) quiet: Color,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color([r, g, b, 0xff])
}

pub(crate) static DARK: Colors = Colors {
    scrim: Color([0x00, 0x00, 0x00, 0xb0]),
    palette_scrim: Color([0x00, 0x00, 0x00, 0x90]),
    card: rgb(0x1c, 0x1f, 0x26),
    edge: rgb(0x8a, 0x92, 0xa6),
    button: rgb(0x2c, 0x31, 0x3d),
    primary: rgb(0x2b, 0x50, 0xa8),
    danger: rgb(0x8e, 0x2f, 0x2a),
    on_fill: rgb(0xf5, 0xf5, 0xf5),
    field: rgb(0x10, 0x12, 0x17),
    ring: rgb(0x9d, 0xba, 0xff),
    chosen: rgb(0x2b, 0x50, 0xa8),
    selected: rgb(0x2b, 0x50, 0xa8),
    text: rgb(0xf5, 0xf5, 0xf5),
    dim: rgb(0xa6, 0xad, 0xbd),
    warn: rgb(0xff, 0xcf, 0x70),
    bad: rgb(0xff, 0xa5, 0x9d),
    panel: Color([0x2a, 0x10, 0x14, 0xf2]),
    panel_heading: rgb(0xff, 0x8a, 0x80),
    quiet: Color([0x14, 0x16, 0x1b, 0xf2]),
};

pub(crate) static LIGHT: Colors = Colors {
    scrim: Color([0x17, 0x18, 0x1b, 0x99]),
    palette_scrim: Color([0x17, 0x18, 0x1b, 0x66]),
    card: rgb(0xff, 0xff, 0xff),
    edge: rgb(0x6b, 0x70, 0x80),
    button: rgb(0xe6, 0xe8, 0xee),
    primary: rgb(0x2b, 0x50, 0xa8),
    danger: rgb(0x8f, 0x2f, 0x2a),
    on_fill: rgb(0xff, 0xff, 0xff),
    field: rgb(0xf3, 0xf4, 0xf7),
    ring: rgb(0x2b, 0x53, 0xc0),
    chosen: rgb(0xc5, 0xd4, 0xff),
    selected: rgb(0xc5, 0xd4, 0xff),
    text: rgb(0x17, 0x18, 0x1b),
    dim: rgb(0x50, 0x54, 0x5e),
    warn: rgb(0x74, 0x4c, 0x00),
    bad: rgb(0xa8, 0x20, 0x2a),
    panel: Color([0xfd, 0xec, 0xeb, 0xf2]),
    panel_heading: rgb(0x9c, 0x1c, 0x14),
    quiet: Color([0xf3, 0xf4, 0xf7, 0xf2]),
};

/// The set for `mode`.
pub(crate) fn of(mode: Mode) -> &'static Colors {
    match mode {
        Mode::Dark => &DARK,
        Mode::Light => &LIGHT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The WCAG contrast of two opaque colours.
    fn ratio(a: Color, b: Color) -> f64 {
        let luminance = |c: Color| {
            let channel = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(c.0[0]) + 0.7152 * channel(c.0[1]) + 0.0722 * channel(c.0[2])
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_set_is_legible() {
        for (name, c) in [("dark", &DARK), ("light", &LIGHT)] {
            let text = [
                ("text/card", c.text, c.card),
                ("text/button", c.text, c.button),
                ("text/field", c.text, c.field),
                ("text/chosen", c.text, c.chosen),
                ("text/selected", c.text, c.selected),
                ("text/panel", c.text, c.panel),
                ("text/quiet", c.text, c.quiet),
                ("dim/card", c.dim, c.card),
                ("dim/field", c.dim, c.field),
                ("warn/card", c.warn, c.card),
                ("bad/card", c.bad, c.card),
                ("panel heading", c.panel_heading, c.panel),
                ("on primary", c.on_fill, c.primary),
                ("on danger", c.on_fill, c.danger),
            ];
            for (pair, fg, bg) in text {
                let r = ratio(fg, bg);
                assert!(r >= 4.5, "{name} {pair}: {r:.2}");
            }
            let lines = [
                ("ring/card", c.ring, c.card),
                ("ring/button", c.ring, c.button),
                ("ring/field", c.ring, c.field),
                ("edge/card", c.edge, c.card),
                ("edge/field", c.edge, c.field),
            ];
            for (pair, fg, bg) in lines {
                let r = ratio(fg, bg);
                assert!(r >= 3.0, "{name} {pair}: {r:.2}");
            }
        }
    }
}
