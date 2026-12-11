//! The popups of a skin's menus and selects take the skin's styles (design 26 §5), held to
//! S7: a look that can't be read is the app's own.

mod common;

use gogo_skin::{Binding, Bound, Code, Mode, PopupLook, SkinPackage, UiState};
use gogo_skins::BuiltinSkin;

use common::{game_scope, page};

fn looks(bound: &Bound) -> Vec<PopupLook> {
    bound.popups.iter().filter_map(|p| p.look.clone()).collect()
}

/// The `game` page of `skin` with the styles called `edits` (each a whole `style "<name>"
/// { … }` line) replaced, and what the skin says about its popups in dark mode.
fn with_styles(skin: BuiltinSkin, edits: &[&str]) -> (Bound, Vec<String>) {
    let mut files = skin.to_files();
    let sheet = &mut files
        .iter_mut()
        .find(|f| f.0 == "styles.kdl")
        .expect("styles")
        .1;
    let mut text = String::from_utf8(std::mem::take(sheet)).expect("text");
    for edit in edits {
        let head = &edit[..edit.find('{').expect("a block") + 1];
        let from = text.find(head).unwrap_or_else(|| panic!("{head}"));
        let to = from + text[from..].find('\n').expect("a line");
        text = format!("{}{edit}{}", &text[..from], &text[to..]);
    }
    *sheet = text.into_bytes();
    let pkg = SkinPackage::from_files(skin.name, files).unwrap_or_else(|r| panic!("{r}"));
    let scope = game_scope();
    let ui = UiState::defaults(&pkg.manifest);
    let b = Binding {
        scope: &scope,
        ui: &ui,
        mode: pkg.manifest.drawn_mode(Some(Mode::Dark)),
        default: None,
    };
    let bound = pkg.bind("shell", &b).unwrap_or_else(|e| panic!("{e:?}"));
    let problems = pkg
        .report()
        .warnings()
        .filter(|f| f.code == Code::PopupLookFallback)
        .map(|f| f.message.clone())
        .collect();
    (bound, problems)
}

fn with_popup(skin: BuiltinSkin, style: &str) -> Bound {
    with_styles(skin, &[style]).0
}

/// The default skin's popup, dark, with these styles replaced: its look, and what the
/// checker says.
fn default_look(edits: &[&str]) -> (Option<PopupLook>, Vec<String>) {
    let (bound, problems) = with_styles(gogo_skins::DEFAULT, edits);
    assert!(!bound.popups.is_empty());
    (looks(&bound).into_iter().next(), problems)
}

const POPUP: &str =
    "style \"popup\" { fill @surface; border 1 @text-lo; radius 8; color @text-hi }";
const ITEM: &str = "style \"popup.item\" { color @text-hi }";
const CHOSEN: &str =
    "style \"popup.item.chosen\" { fill @raised; border 1 @accent; color @text-hi }";
const HINT: &str = "style \"popup.hint\" { color @text-md }";

#[test]
fn every_built_in_skin_gives_its_popups_a_look_in_both_modes() {
    let mut all = Vec::new();
    for skin in gogo_skins::builtin() {
        for mode in Mode::ALL.iter() {
            let bound = page(*skin, *mode);
            assert!(!bound.popups.is_empty(), "{} has a menu", skin.name);
            let looks = looks(&bound);
            assert_eq!(looks.len(), bound.popups.len(), "{} {mode:?}", skin.name);
            all.push(looks[0].clone());
        }
    }
    // Six looks, no two the same: the skin and the mode both show.
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn each_skin_sets_its_own_font_and_hardness() {
    let slab = &looks(&page(gogo_skins::SLAB, Mode::Light))[0];
    let instrument = &looks(&page(gogo_skins::INSTRUMENT, Mode::Light))[0];
    let default = &looks(&page(gogo_skins::DEFAULT, Mode::Light))[0];
    assert!(slab.upper && instrument.upper && !default.upper);
    assert_eq!(slab.frame.border[0].map(|s| s.width), Some(3.0));
    assert_eq!(default.frame.border[0].map(|s| s.width), Some(1.0));
    assert_ne!(instrument.item.family, default.item.family);
    assert!(slab.frame.effects.len() == 1 && instrument.frame.effects.len() == 1);
}

#[test]
fn a_popup_style_that_cannot_be_read_leaves_the_app_look() {
    let ok = with_popup(
        gogo_skins::DEFAULT,
        "style \"popup\" { fill @surface; color @text-hi }",
    );
    assert_eq!(looks(&ok).len(), ok.popups.len(), "the control: it reads");
    for (what, style) in [
        (
            "faint text",
            "style \"popup\" { fill @text-hi; color @text-hi }",
        ),
        (
            "a translucent fill",
            "style \"popup\" { fill \"#ffffff80\"; color @text-hi }",
        ),
        (
            "a border as faint as the fill",
            "style \"popup\" { fill @surface; border 1 @surface; color @text-hi }",
        ),
    ] {
        let bound = with_popup(gogo_skins::DEFAULT, style);
        assert!(!bound.popups.is_empty());
        assert!(looks(&bound).is_empty(), "{what}");
    }
}

fn falls_back(edits: &[&str], says: &str) {
    let (look, problems) = default_look(edits);
    assert!(look.is_none(), "{says}: the app's look is drawn");
    assert!(
        problems.iter().any(|p| p.contains(says)),
        "{says}: the loader's report says so, found {problems:?}"
    );
}

#[test]
fn each_failed_check_leaves_the_app_look_and_is_reported() {
    let (look, problems) = default_look(&[POPUP, ITEM, CHOSEN, HINT]);
    assert!(
        look.is_some() && problems.is_empty(),
        "the control: {problems:?}"
    );
    // The chosen row is the box's colour, with no border: it can't be told apart.
    falls_back(
        &["style \"popup.item.chosen\" { fill @surface; color @text-hi }"],
        "not set apart",
    );
    falls_back(
        &["style \"popup.hint\" { color @surface }"],
        "`popup.hint`, dark mode: its text is under 4.5:1",
    );
    falls_back(
        &[
            "style \"popup.item.chosen\" { fill @raised; border 1 @accent; ring 2 @surface; color @text-hi }",
        ],
        "`popup.item.chosen`, dark mode: its focus ring",
    );
    falls_back(
        &["style \"popup.item\" { color @surface }"],
        "`popup.item`, dark mode: its text is under 4.5:1",
    );
    falls_back(
        &["style \"popup\" { fill @surface; border 1 @surface; color @text-hi }"],
        "`popup`, dark mode: its border is under 3:1",
    );
    falls_back(
        &["style \"popup.item.chosen\" { fill \"#ffffff80\"; color @text-hi }"],
        "`popup.item.chosen`, dark mode: its fill is not an opaque solid colour",
    );
}

#[test]
fn a_chosen_style_without_a_fill_swaps_the_items_colours() {
    let (look, problems) = default_look(&["style \"popup.item.chosen\" { weight 700 }"]);
    let look = look.expect("a look");
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(
        look.chosen.fill,
        Some(gogo_ui_ir::Fill::Solid(look.item.color))
    );
    assert_ne!(look.chosen_text.color, look.item.color);
}

#[test]
fn a_chosen_row_set_apart_but_unreadable_leaves_the_app_look() {
    // Its fill is 3:1 on the box, so it is set apart; the item's text is not 4.5:1 on it.
    falls_back(
        &["style \"popup.item.chosen\" { fill @accent; color @text-hi }"],
        "`popup.item.chosen`, dark mode: its text is under 4.5:1 on its fill",
    );
}

#[test]
fn a_chosen_row_set_apart_by_its_border_alone_is_a_look() {
    let (look, problems) = default_look(&[
        "style \"popup.item.chosen\" { fill @surface; border 2 @accent; color @text-hi }",
    ]);
    assert!(problems.is_empty(), "{problems:?}");
    let look = look.expect("a look");
    assert_eq!(look.chosen.fill, look.frame.fill, "the fill is the box's");
    assert!(look.chosen.border[0].is_some());
}

#[test]
fn the_box_keeps_no_ring_of_its_own() {
    let (look, _) = default_look(&[
        "style \"popup\" { fill @surface; border 1 @text-lo; color @text-hi; ring 3 @surface }",
    ]);
    assert!(look.expect("a look").frame.ring.is_none());
}

/// Every popup text style is held to the same bounds, high and low.
fn held(text: &gogo_ui_ir::TextStyle, (size, tracking, width, weight): (f32, f32, f32, f32)) {
    assert_eq!(text.size, size);
    assert_eq!(text.tracking, tracking);
    assert_eq!(text.width, width);
    assert_eq!(text.weight, weight);
}

#[test]
fn text_is_bounded() {
    let all = |props: &str| {
        let item = format!("style \"popup.item\" {{ color @text-hi; {props} }}");
        let chosen = format!(
            "style \"popup.item.chosen\" {{ fill @raised; border 1 @accent; color @text-hi; {props} }}"
        );
        let hint = format!("style \"popup.hint\" {{ color @text-md; {props} }}");
        default_look(&[&item, &chosen, &hint]).0.expect("a look")
    };
    let derived = |props: &str| {
        // No fill: the chosen row is derived, and its text is still bounded.
        let item = format!("style \"popup.item\" {{ color @text-hi; {props} }}");
        let chosen = format!("style \"popup.item.chosen\" {{ {props} }}");
        default_look(&[&item, &chosen]).0.expect("a look")
    };
    let high = "font-size 60; tracking 4; stretch 200; weight 1000; line-height 3";
    let low = "font-size 2; tracking -4; stretch 30; weight 50; line-height 0.5";
    for look in [all(high), derived(high)] {
        for text in [&look.item, &look.chosen_text] {
            held(text, (24.0, 0.3, 125.0, 1000.0));
        }
    }
    for look in [all(low), derived(low)] {
        for text in [&look.item, &look.chosen_text] {
            held(text, (11.0, -0.05, 75.0, 300.0));
            assert_eq!(text.line_height, Some(1.0));
        }
    }
    let (hint_high, hint_low) = (all(high).hint, all(low).hint);
    held(&hint_high, (24.0, 0.3, 125.0, 1000.0));
    held(&hint_low, (11.0, -0.05, 75.0, 300.0));
    assert_eq!(hint_low.line_height, Some(1.0));
}

#[test]
fn only_bounded_drop_shadows_reach_the_box_and_none_the_chosen_row() {
    use gogo_ui_ir::Effect;
    let (look, _) = default_look(&[
        "style \"popup\" { fill @surface; border 1 @text-lo; color @text-hi; shadow 90 -90 90 @cover-shadow 30; inner-shadow 0 1 0 @text-hi; glow 4 @accent }",
        "style \"popup.item.chosen\" { fill @raised; border 1 @accent; color @text-hi; shadow 4 4 0 @text-hi }",
    ]);
    let look = look.expect("a look");
    let [
        Effect::Shadow {
            dx,
            dy,
            blur,
            spread,
            ..
        },
    ] = look.frame.effects.as_slice()
    else {
        panic!("one drop shadow: {:?}", look.frame.effects);
    };
    assert_eq!((*dx, *dy, *blur, *spread), (16.0, -16.0, 16.0, 4.0));
    assert!(look.chosen.effects.is_empty());
}

#[test]
fn the_faint_ends_are_not_dimmed_below_what_reads() {
    let ratio = |a: gogo_ui_ir::Color, b: gogo_ui_ir::Color| {
        let l = |c: gogo_ui_ir::Color| {
            let ch = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c.0[0]) + 0.7152 * ch(c.0[1]) + 0.0722 * ch(c.0[2])
        };
        let (a, b) = (l(a), l(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    };
    let ground = |look: &PopupLook| match &look.frame.fill {
        Some(gogo_ui_ir::Fill::Solid(c)) => *c,
        other => panic!("{other:?}"),
    };
    for skin in gogo_skins::builtin() {
        for mode in Mode::ALL.iter() {
            let look = looks(&page(*skin, *mode)).remove(0);
            assert!(
                ratio(look.dim, ground(&look)) >= 4.5,
                "{} {mode:?}",
                skin.name
            );
        }
    }
    // Where the item's own colour is only just readable, a fainter one would not be:
    // the ends keep the item's colour.
    let (faint, _) = default_look(&["style \"popup.item\" { color @text-lo }"]);
    let faint = faint.expect("a look");
    assert!(ratio(faint.item.color, ground(&faint)) >= 4.5);
    assert_eq!(faint.dim, faint.item.color);
    // And where there is room, they are fainter than the item.
    let (clear, _) = default_look(&[ITEM]);
    let clear = clear.expect("a look");
    assert_ne!(clear.dim, clear.item.color);
}
