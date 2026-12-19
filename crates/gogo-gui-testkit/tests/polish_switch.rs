//! A switch says whether it is on, in words beside it and in its own fill, on the
//! Instrument and Slab skins (issues #896, #897), in both modes.

use gogo_gui_testkit::{FixtureScope, built_in};
use gogo_skin::expr::Scope as _;
use gogo_skin::{Binding, Mode, UiState, Value};
use gogo_ui_ir::{Kind, Role};

/// The settings with `gui.big_screen` switched on, so one switch is on and one off.
fn one_switch_on() -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route("settings", None);
    let Some(Value::List(all)) = scope.var("settings").cloned() else {
        panic!("no settings")
    };
    let all = all
        .iter()
        .map(|s| match s {
            Value::Map(m) if m.get("key") == Some(&Value::str("gui.big_screen")) => {
                let mut m = m.clone();
                m.insert("value".to_owned(), Value::Bool(true));
                Value::Map(m)
            }
            other => other.clone(),
        })
        .collect();
    scope.set_var("settings", Value::List(all));
    scope
}

/// What is wrong with the switches of one skin's settings page in `mode`.
fn problems(skin: gogo_skins::BuiltinSkin, mode: Mode) -> Vec<String> {
    let name = skin.name;
    let pkg = built_in(skin);
    let scope = one_switch_on();
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode,
        default: None,
    };
    let tree = pkg
        .bind("settings", &binding)
        .unwrap_or_else(|e| panic!("{name}: settings: {e:?}"))
        .tree;
    let switches: Vec<_> = tree
        .iter()
        .filter(|&id| tree.get(id).is_some_and(|n| n.a11y.role == Role::Switch))
        .collect();
    let mut out = Vec::new();
    // The two of Appearance and comfort, and the app's reporting switch.
    if switches.len() != 3 {
        out.push(format!(
            "{name} {mode:?}: {} switches, not three",
            switches.len()
        ));
    }
    let mut seen = Vec::new();
    for id in switches {
        let node = tree.get(id).expect("a switch");
        let checked = node.a11y.checked.expect("a state");
        // Beside it, or in it: the app's switch is the whole line, its word too.
        let word = tree
            .children(tree.parent(id).expect("a field"))
            .iter()
            .chain(tree.children(id))
            .find_map(|&kid| match &tree.get(kid)?.kind {
                Kind::Text { text, .. }
                    if text.eq_ignore_ascii_case("on") || text.eq_ignore_ascii_case("off") =>
                {
                    Some(text.to_ascii_lowercase())
                }
                _ => None,
            });
        match word {
            None => out.push(format!("{name} {mode:?}: no word")),
            Some(word) if word != if checked { "on" } else { "off" } => {
                out.push(format!(
                    "{name} {mode:?}: {word} beside a switch that is {checked}"
                ));
            }
            Some(_) => {}
        }
        seen.push((checked, node.paint.fill.clone()));
    }
    // One of each, so both words are checked, and an on switch is not drawn as an off one.
    let on_fill = seen.iter().find(|s| s.0).map(|s| &s.1);
    let off_fill = seen.iter().find(|s| !s.0).map(|s| &s.1);
    match (on_fill, off_fill) {
        (Some(on), Some(off)) if on == off => {
            out.push(format!("{name} {mode:?}: on and off look the same"));
        }
        (Some(_), Some(_)) => {}
        _ => out.push(format!("{name} {mode:?}: not one of each")),
    }
    out
}

/// The word `On` or `Off` beside each switch, and the switch's own fill.
#[test]
fn a_switch_says_on_or_off_beside_it() {
    let mut failed = Vec::new();
    for skin in [gogo_skins::INSTRUMENT, gogo_skins::SLAB] {
        for mode in [Mode::Light, Mode::Dark] {
            failed.extend(problems(skin, mode));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
