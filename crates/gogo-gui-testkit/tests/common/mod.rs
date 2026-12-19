//! Helpers the layout tests share: a built-in skin's `game` page inside its shell, and
//! layout of a bound tree at a window size.
#![allow(dead_code)]

use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::{ArgValue, Binding, Bound, Mode, SkinPackage, UiState, Value};
use gogo_ui_ir::{Kind, Role};
use gogo_ui_layout::{Laid, Scroll, Viewport, layout};
use gogo_ui_text::FontSet;

pub mod apps;
mod checks;
#[allow(unused_imports)]
pub use checks::*;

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

/// The shell around the page `scope` is on, bound for a window of this size: a skin may
/// lay itself out by `app.width` and `app.height`.
pub fn page_at(
    skin: gogo_skins::BuiltinSkin,
    mode: Mode,
    scope: &FixtureScope,
    viewport: Viewport,
) -> Bound {
    let mut scope = scope.clone();
    scope.set_area(viewport);
    page_with(skin, mode, &scope)
}

/// The shell of a built-in skin around the page `scope` is on, with the UI state `ui`
/// sets (`("tab", "builds")`) over its defaults.
pub fn page_in(
    skin: gogo_skins::BuiltinSkin,
    mode: Mode,
    scope: &FixtureScope,
    ui: &[(&str, &str)],
) -> Bound {
    let pkg = SkinPackage::from_files(skin.name, skin.to_files()).unwrap_or_else(|r| panic!("{r}"));
    let mut state = UiState::defaults(&pkg.manifest);
    for (name, value) in ui {
        state
            .set(&pkg.manifest, name, Value::str(*value))
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    let b = Binding {
        scope,
        ui: &state,
        mode: pkg.manifest.drawn_mode(Some(mode)),
        default: None,
    };
    pkg.bind("shell", &b).unwrap_or_else(|e| panic!("{e:?}"))
}

/// Every node under the outlet that sticks out past its content box (the pane less the
/// scrollbar gutter and the padding), as `key: right edge`.
pub fn sticking_out(bound: &Bound, laid: &Laid) -> Vec<String> {
    let outlet = bound
        .tree
        .iter()
        .find(|&id| bound.tree.key(id).is_some_and(|k| k.ends_with("/outlet.0")))
        .expect("outlet");
    let limit = laid.get(outlet).expect("outlet placed").content.x1;
    let mut out = Vec::new();
    for id in bound.tree.iter() {
        let Some(r) = laid.rect(id) else { continue };
        let inside =
            std::iter::successors(Some(id), |&i| bound.tree.parent(i)).any(|i| i == outlet);
        if inside && id != outlet && r.width() > 0.0 && r.x1 > limit + POKE {
            out.push(format!(
                "{}: {:.0} > {limit:.0}",
                bound.tree.key(id).unwrap_or("?"),
                r.x1
            ));
        }
    }
    out
}

/// Every node of the card shows all its text, as the app's check before it presents it.
pub fn unreadable(bound: &Bound, laid: &Laid, card: gogo_ui_ir::NodeId) -> Vec<String> {
    let mut out = Vec::new();
    let mut nodes = vec![card];
    while let Some(node) = nodes.pop() {
        nodes.extend_from_slice(bound.tree.children(node));
        let (Some(text), Some(placed)) = (laid.text(node), laid.get(node)) else {
            continue;
        };
        let (w, h) = text.size();
        let c = placed.content;
        if text.is_truncated()
            || f64::from(w) > c.x1 - c.x0 + POKE
            || f64::from(h) > c.y1 - c.y0 + POKE
        {
            out.push(bound.tree.key(node).unwrap_or("?").to_owned());
        }
    }
    out
}

/// The names, actions and arguments of the buttons whose name starts with `start`.
pub fn buttons(bound: &Bound, start: &str) -> Vec<(String, &'static str, Vec<String>)> {
    bound
        .tree
        .iter()
        .filter_map(|id| bound.tree.get(id))
        .filter(|n| n.a11y.role == Role::Button)
        .filter_map(|n| {
            let name = n.a11y.name.clone()?.to_string();
            let call = bound.actions.get(n.action?)?;
            let args = call
                .args
                .iter()
                .map(|a| match &a.value {
                    ArgValue::Value(v) => v.display(),
                    other => panic!("{other:?}"),
                })
                .collect();
            name.starts_with(start)
                .then_some((name, call.spec.name, args))
        })
        .collect()
}

/// Whether the page has a text equal to `word`, ignoring ASCII case.
pub fn has_text(b: &Bound, word: &str) -> bool {
    b.tree
        .iter()
        .any(|id| match b.tree.get(id).map(|n| &n.kind) {
            Some(Kind::Text { text, .. }) => text.eq_ignore_ascii_case(word),
            _ => false,
        })
}

/// `scope` with every game's `update_state` set to `state`: the library's games, the
/// Updates page's rows and the game page's own answer.
pub fn with_update_state(scope: &FixtureScope, state: &str) -> FixtureScope {
    use gogo_skin::expr::Scope as _;
    fn set(game: &mut Value, state: &str) {
        if let Value::Map(fields) = game {
            fields.insert("update_state".to_owned(), Value::str(state));
        }
    }
    let mut scope = scope.clone();
    if let Some(Value::List(mut games)) = scope.var("library").cloned() {
        games.iter_mut().for_each(|g| set(g, state));
        scope.set_var("library", Value::List(games));
    }
    if let Some(Value::List(mut hints)) = scope.var("updates").cloned() {
        for hint in &mut hints {
            if let Value::Map(h) = hint
                && let Some(game) = h.get_mut("game")
            {
                set(game, state);
            }
        }
        scope.set_var("updates", Value::List(hints));
    }
    scope.set_in_call("game", GAME_ID, "update_state", Value::str(state));
    scope
}

/// The `route` page of a built-in skin in a light window of `(w, h)`, as the app draws
/// it, settled.
pub fn library_frame(
    skin: gogo_skins::BuiltinSkin,
    route: &str,
    (w, h): (f32, f32),
) -> gogo_gui_testkit::scenes::LibraryFrame {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    gogo_gui_testkit::scenes::settled_page(skin, Mode::Light, &scope, Viewport::new(w, h))
        .unwrap_or_else(|e| panic!("{e}"))
}

/// A card of a row of cards: where its cell starts, how far above the cell's bottom its
/// lowest button ends, and whether a button runs past the cell's right edge.
pub struct CardBottom {
    pub top: f64,
    pub gap: f64,
    pub key_past_right: bool,
}

/// Every card of the page with a button in it, as [`CardBottom`].
pub fn card_bottoms(f: &gogo_gui_testkit::scenes::LibraryFrame) -> Vec<CardBottom> {
    f.tree
        .iter()
        .filter(|&id| f.tree.get(id).is_some_and(|n| n.item.is_some()))
        .filter_map(|cell| {
            let c = f.laid.rect(cell)?;
            let mut past_right = false;
            let lowest = f
                .tree
                .iter()
                .filter(|&id| {
                    f.tree.get(id).is_some_and(|n| n.a11y.role == Role::Button)
                        && std::iter::successors(f.tree.parent(id), |&i| f.tree.parent(i))
                            .any(|i| i == cell)
                })
                .filter_map(|id| f.laid.rect(id))
                .inspect(|r| past_right |= r.x1 > c.x1)
                .map(|r| r.y1)
                .reduce(f64::max)?;
            (c.height() > 0.0).then_some(CardBottom {
                top: c.y0,
                gap: c.y1 - lowest,
                key_past_right: past_right,
            })
        })
        .collect()
}

/// What is wrong with the inline plan card (the card alone, the table above it is the
/// Updates page's own affair) in a built-in skin's page in a window: what sticks out
/// of the pane, and what it cannot show whole.
pub fn plan_card_problems(
    skin: gogo_skins::BuiltinSkin,
    mode: Mode,
    viewport: Viewport,
) -> Vec<String> {
    let (bound, card) =
        gogo_gui_testkit::scenes::plan_page(skin, mode, viewport).unwrap_or_else(|e| panic!("{e}"));
    let laid = lay_in(&bound, viewport);
    let key = bound.tree.key(card).expect("a key");
    let mut bad: Vec<_> = sticking_out(&bound, &laid)
        .into_iter()
        .filter(|line| line.starts_with(key))
        .collect();
    bad.extend(unreadable(&bound, &laid, card));
    bad
}
