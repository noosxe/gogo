//! Helpers the layout tests share: a built-in skin's `game` page inside its shell, and
//! layout of a bound tree at a window size.
#![allow(dead_code)]

use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::{Binding, Bound, Mode, SkinPackage, UiState};
use gogo_ui_layout::{Laid, Scroll, Viewport, layout};
use gogo_ui_text::FontSet;

/// Lay a bound tree out in a window of this size, with no safe area.
pub fn lay(bound: &Bound, w: f32, h: f32) -> Laid {
    lay_in(bound, Viewport::new(w, h))
}

/// Lay a bound tree out in this viewport.
pub fn lay_in(bound: &Bound, viewport: Viewport) -> Laid {
    layout(
        &bound.tree,
        &mut FontSet::bundled(),
        viewport,
        &Scroll::none(),
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

/// The fixture on the `game` route, as the window shows it.
pub fn game_scope() -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route("game", Some(GAME_ID));
    scope
}

/// The `game` route inside the shell, as the window draws it, for a built-in skin.
pub fn page(skin: gogo_skins::BuiltinSkin, mode: Mode) -> Bound {
    page_with(skin, mode, &game_scope())
}

/// The shell of a built-in skin around the page `scope` is on.
pub fn page_with(skin: gogo_skins::BuiltinSkin, mode: Mode, scope: &FixtureScope) -> Bound {
    let pkg = SkinPackage::from_files(skin.name, skin.to_files()).unwrap_or_else(|r| panic!("{r}"));
    let ui = UiState::defaults(&pkg.manifest);
    let b = Binding {
        scope,
        ui: &ui,
        mode: pkg.manifest.drawn_mode(Some(mode)),
        default: None,
    };
    pkg.bind("shell", &b).unwrap_or_else(|e| panic!("{e:?}"))
}
