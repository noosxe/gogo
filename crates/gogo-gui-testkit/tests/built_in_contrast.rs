//! Every built-in skin's own colours, in every mode it lists, can be read: text at 4.5:1
//! or more on every ground it is drawn on, and the focus ring at 3:1 (design 26 §7, S7
//! and S13).

use gogo_gui_testkit::built_in;
use gogo_skin::{Mode, Rgba, SkinPackage, TokenValue};

fn colour(pkg: &SkinPackage, mode: Mode, name: &str) -> Rgba {
    let set = &pkg.tokens[&mode];
    match set.get(name).map(|t| &t.value) {
        Some(TokenValue::Colour(c)) => *c,
        other => panic!("{}: {name} is {other:?}", pkg.manifest.name),
    }
}

fn luminance(c: Rgba) -> f64 {
    let channel = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

fn contrast(a: Rgba, b: Rgba) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The skins that never write in their accent: Instrument uses it for edges and fills, and
/// writes its links in `info`.
const ACCENT_NOT_TEXT: &[&str] = &["instrument"];

/// Text a skin draws on grounds of its own: the skin, the text colour, the ground.
const OWN: &[(&str, &str, &str)] = &[
    // The main button.
    ("default", "on-primary", "primary"),
    ("instrument", "lcd", "display"),
    ("instrument", "lcd-dim", "display"),
    // Keys, plan buttons, lit pads and modules.
    ("instrument", "text-hi", "key-1"),
    ("instrument", "text-hi", "key-3"),
    // A latched key.
    ("instrument", "text-hi", "key-on-1"),
    ("instrument", "text-hi", "key-on-2"),
    ("instrument", "error", "key-1"),
    ("instrument", "error", "key-3"),
    // The red key.
    ("instrument", "on-danger", "danger-1"),
    ("instrument", "on-danger", "danger-2"),
    ("instrument", "on-danger", "danger-3"),
    ("instrument", "text-hi", "face"),
    ("instrument", "text-hi", "pad-lit-1"),
    ("instrument", "text-hi", "pad-lit-2"),
    ("instrument", "text-md", "pad-lit-1"),
    ("instrument", "text-lo", "module-1"),
    ("slab", "on-bright", "lime"),
    ("slab", "on-bright", "yellow"),
    ("slab", "on-bright", "peri"),
    ("slab", "on-bright", "pink"),
    ("slab", "on-solid", "cobalt"),
    ("slab", "on-solid", "solid"),
    ("slab", "on-solid", "error-fill"),
    ("slab", "lime", "solid"),
    // The deep green of a done state, and the warning yellow, in both modes.
    ("slab", "on-solid", "ok-fill"),
    ("slab", "on-bright", "yellow-block"),
    ("slab", "text-hi", "cream-block"),
    ("slab", "text-lo", "cream-block"),
];

#[test]
fn every_built_in_skin_has_a_dark_and_a_light_set() {
    for skin in gogo_skins::builtin() {
        let mut modes = built_in(*skin).manifest.modes.clone();
        modes.sort();
        assert_eq!(modes, Mode::ALL, "{}", skin.name);
    }
}

#[test]
fn every_built_in_skin_is_legible() {
    const GROUNDS: [&str; 4] = ["bg0", "bg1", "surface", "raised"];
    let mut low = Vec::new();
    for skin in gogo_skins::builtin() {
        let pkg = built_in(*skin);
        for &mode in &pkg.manifest.modes {
            let mut check = |fg: &str, bg: &str, least: f64| {
                let ratio = contrast(colour(&pkg, mode, fg), colour(&pkg, mode, bg));
                if ratio < least {
                    low.push(format!("{} {mode}: {fg} on {bg} is {ratio:.2}", skin.name));
                }
            };
            for bg in GROUNDS {
                // The tones are read as text too: status words, and the accent in links.
                for fg in [
                    "text-hi", "text-md", "text-lo", "success", "warn", "error", "info", "accent",
                ] {
                    if fg == "accent" && ACCENT_NOT_TEXT.contains(&skin.name) {
                        continue;
                    }
                    check(fg, bg, 4.5);
                }
                check("focus", bg, 3.0);
            }
            // The label of the main button.
            check("on-accent", "accent", 4.5);
            for (_, fg, bg) in OWN.iter().filter(|(name, ..)| *name == skin.name) {
                check(fg, bg, 4.5);
            }
        }
    }
    for (name, ..) in OWN {
        assert!(gogo_skins::named(name).is_some(), "no skin {name}");
    }
    assert!(low.is_empty(), "{low:#?}");
}
