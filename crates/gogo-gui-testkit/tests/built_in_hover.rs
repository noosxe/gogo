//! Every button of a built-in skin can be read while hovered (design 27 §4, style order),
//! and every filled one hovers in a shade of its own, not in the generic `:hover` fill.
//!
//! Hover is not drawn yet, so no bound tree shows it: this applies the styles the way the
//! binder orders them, the base of each and then the `:hover` of each.

use std::collections::BTreeSet;

use gogo_gui_testkit::built_in;
use gogo_skin::expr::{Expr, Template};
use gogo_skin::{Mode, Node, Rgba, SkinPackage, State, TokenValue, Val, Value};

/// What a button stands on.
const GROUNDS: [&str; 4] = ["bg0", "bg1", "surface", "raised"];
/// Faces a skin names that are neutral, not filled: a safe choice beside a filled one.
const NEUTRAL: &[&str] = &["plan-cancel"];
const CLEAR: Rgba = Rgba {
    r: 0,
    g: 0,
    b: 0,
    a: 0,
};

fn token(pkg: &SkinPackage, mode: Mode, name: &str) -> Rgba {
    match pkg.tokens[&mode].get(name).map(|t| &t.value) {
        Some(TokenValue::Colour(c)) => *c,
        other => panic!("{}: {name} is {other:?}", pkg.manifest.name),
    }
}

/// A colour written in a style: a literal, `transparent`, `@token` or `{@token alpha=a}`.
fn colour(pkg: &SkinPackage, mode: Mode, val: &Val) -> Rgba {
    match val {
        Val::Token(name) => token(pkg, mode, name),
        Val::Text(Template::Text(s)) if s == "transparent" => CLEAR,
        Val::Text(Template::Text(s)) => Rgba::parse(s).unwrap_or_else(|| panic!("colour {s}")),
        Val::Text(Template::Expr(Expr::Token { name, alpha })) => {
            let mut c = token(pkg, mode, name);
            if let Some(Expr::Lit(Value::Num(a))) = alpha.as_deref() {
                c.a = (a * 255.0).round() as u8;
            }
            c
        }
        other => panic!("colour {other:?}"),
    }
}

/// The colours of a button's fill (a gradient's stops) and of its text.
#[derive(Debug, Clone, PartialEq)]
struct Look {
    fill: Vec<Rgba>,
    text: Rgba,
}

fn apply(pkg: &SkinPackage, mode: Mode, decls: &[Node], look: &mut Look) {
    for d in decls {
        let values = d.args.iter().map(|a| &a.val);
        match d.name.as_str() {
            "fill" => look.fill = values.map(|v| colour(pkg, mode, v)).collect(),
            // `gradient linear <angle> …` or `gradient radial …`.
            "gradient" => {
                let kind = &d.args[0].val;
                let linear = matches!(kind, Val::Text(Template::Text(s)) if s == "linear");
                let skip = if linear { 2 } else { 1 };
                look.fill = values.skip(skip).map(|v| colour(pkg, mode, v)).collect();
            }
            "color" => look.text = colour(pkg, mode, &d.args[0].val),
            _ => {}
        }
    }
}

/// A button's styles: the kind's own, then the words it names. A plan button is a part of
/// an app widget, whose kind is the part's, so `button` rules never reach it.
type Layers = Vec<String>;

fn look(pkg: &SkinPackage, mode: Mode, layers: &[String], hover: bool) -> Look {
    let styles = || layers.iter().filter_map(|l| pkg.styles.get(l));
    let mut look = Look {
        fill: vec![CLEAR],
        text: token(pkg, mode, "text-hi"),
    };
    for style in styles() {
        apply(pkg, mode, &style.props, &mut look);
    }
    if hover {
        for style in styles() {
            for (state, decls) in &style.states {
                if *state == State::Hover {
                    apply(pkg, mode, decls, &mut look);
                }
            }
        }
    }
    look
}

/// The layers of every button and plan button the skin writes.
fn buttons(pkg: &SkinPackage) -> BTreeSet<Layers> {
    fn text(val: &Val) -> Option<&str> {
        match val {
            Val::Text(Template::Text(s)) => Some(s),
            _ => None,
        }
    }
    fn walk(nodes: &[Node], out: &mut BTreeSet<Layers>) {
        for n in nodes {
            let kind = match (n.name.as_str(), n.args.first().and_then(|a| text(&a.val))) {
                ("button", _) => Some("button".to_owned()),
                ("part", Some(p @ ("confirm" | "cancel"))) => Some(format!("plan-card.{p}")),
                _ => None,
            };
            if let Some(kind) = kind {
                let words = n.props.iter().find(|p| p.name == "style").map_or("", |p| {
                    // Its styles would only be known at bind: nothing here could check them.
                    text(&p.arg.val).unwrap_or_else(|| panic!("a `style=` that is not written out"))
                });
                let words = words.split_whitespace().map(str::to_owned);
                out.insert(std::iter::once(kind).chain(words).collect());
            }
            walk(&n.children, out);
        }
    }
    let mut out = BTreeSet::from([vec!["button".to_owned()]]);
    for route in pkg.routes.values() {
        walk(&route.children, &mut out);
    }
    for component in pkg.components.values() {
        walk(&component.body, &mut out);
    }
    out
}

fn channel(v: u8) -> f64 {
    let v = f64::from(v) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn contrast(a: Rgba, b: Rgba) -> f64 {
    let lum = |c: Rgba| 0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b);
    let (a, b) = (lum(a), lum(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn over(top: Rgba, under: Rgba) -> Rgba {
    let a = f64::from(top.a) / 255.0;
    let mix = |t: u8, u: u8| (f64::from(t) * a + f64::from(u) * (1.0 - a)).round() as u8;
    Rgba {
        r: mix(top.r, under.r),
        g: mix(top.g, under.g),
        b: mix(top.b, under.b),
        a: 255,
    }
}

#[test]
fn every_built_in_button_can_be_read_while_hovered() {
    let mut low = Vec::new();
    let mut plan = 0;
    for skin in gogo_skins::builtin() {
        let pkg = built_in(*skin);
        for &mode in &pkg.manifest.modes {
            for layers in buttons(&pkg) {
                plan += usize::from(layers.iter().any(|w| w == "plan-confirm"));
                let hovered = look(&pkg, mode, &layers, true);
                for ground in GROUNDS {
                    let ground_colour = token(&pkg, mode, ground);
                    for &fill in &hovered.fill {
                        let ratio = contrast(hovered.text, over(fill, ground_colour));
                        if ratio < 4.5 {
                            low.push(format!(
                                "{} {mode} {layers:?} on {ground}: {ratio:.2}",
                                skin.name
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(plan > 0, "no plan button was found");
    assert!(low.is_empty(), "{low:#?}");
}

#[test]
fn every_filled_built_in_button_hovers_in_its_own_shade() {
    let mut same = Vec::new();
    let mut filled = 0;
    for skin in gogo_skins::builtin() {
        let pkg = built_in(*skin);
        for &mode in &pkg.manifest.modes {
            let plain = ["button".to_owned()];
            let neutral = look(&pkg, mode, &plain, false);
            let generic = look(&pkg, mode, &plain, true);
            for layers in buttons(&pkg) {
                let base = look(&pkg, mode, &layers, false);
                // Filled: an opaque fill that is not the plain button's.
                if base.fill == neutral.fill
                    || base.fill.iter().any(|c| c.a == 0)
                    || layers.iter().any(|w| NEUTRAL.contains(&w.as_str()))
                {
                    continue;
                }
                filled += 1;
                let hovered = look(&pkg, mode, &layers, true);
                if hovered.fill == base.fill
                    || (generic.fill != neutral.fill && hovered.fill == generic.fill)
                {
                    same.push(format!("{} {mode} {layers:?}", skin.name));
                }
            }
        }
    }
    assert!(filled > 0);
    assert!(same.is_empty(), "{same:#?}");
}
