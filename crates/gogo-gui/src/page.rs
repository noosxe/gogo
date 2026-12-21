//! From a skin and the model's data to a screen: bind, lay out, build (design 24 §2,
//! design 25 §5), and which skin is on screen.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;
use std::path::Path;

use gogo_skin::{
    ActionTable, BindError, Binding, Bound, DefaultSkin, Fallback, FallbackWhy, Lists, Mode,
    PlanSlot, PlanView, PopupSlot, Provenance, Report, RevealSlot, RevealView, SkinPackage,
    ToggleSlot, UiState, UiStateError, Value,
};
use gogo_skins::BuiltinSkin;
use gogo_ui_interact::{Interaction, Layer, LayerId, LayerKind};
use gogo_ui_ir::{NodeId, Tree};
use gogo_ui_layout::{Laid, LayoutError, Scroll, Viewport, layout};
use gogo_ui_scene::{DisplayList, SceneState, build};
use gogo_ui_text::FontSet;

use crate::check::error_lines;
use crate::data::Data;

/// A bound on binding again for sources seen for the first time. A bind stops at the first
/// value it is missing, so a route's first frame takes one pass per source it reads.
const PASSES: usize = 256;

/// How often a frame is bound to find the rows its lists show: once is enough unless
/// a list jumped, twice then, and once more when a list's column count changed with its
/// width (which moves its rows).
const WINDOW_PASSES: usize = 4;

/// Why there is no frame.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DrawError {
    #[error("the built-in skin does not load: {0}")]
    BuiltIn(String),
    #[error(transparent)]
    Bind(#[from] BindError),
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error("the app's fallback layer could not be built: {0}")]
    Fallback(#[from] crate::panel::PanelError),
    /// A source the route reads has no value yet.
    #[error("waiting for data")]
    Loading,
}

/// A loaded skin and the values of its `ui` variables.
struct Skin {
    package: SkinPackage,
    ui: UiState,
}

impl Skin {
    fn new(package: SkinPackage) -> Skin {
        let ui = UiState::defaults(&package.manifest);
        Skin { package, ui }
    }
}

/// A route bound and laid out: what is drawn, and what input lands on.
pub(crate) struct Screen {
    pub(crate) tree: Tree,
    pub(crate) laid: Laid,
    pub(crate) actions: ActionTable,
    /// What the screen's menus and selects open.
    pub(crate) popups: Vec<PopupSlot>,
    /// The Reveal controls of its env tables.
    pub(crate) reveals: Vec<RevealSlot>,
    /// The switches of its setting toggles.
    pub(crate) toggles: Vec<ToggleSlot>,
    /// Its inline plan cards.
    pub(crate) plans: Vec<PlanSlot>,
    /// Where the nodes came from, while the inspector is open.
    pub(crate) provenance: Option<Provenance>,
    /// The routes of this page the default skin drew.
    pub(crate) fallbacks: Vec<Fallback>,
    /// A hash of each action's call, so that a press on a control that came to do
    /// something else is dropped.
    identity: Vec<u64>,
    /// Another screen for another route.
    id: LayerId,
}

impl Screen {
    /// The page layer of this screen.
    pub(crate) fn layer(&self) -> Layer<'_> {
        Layer::new(self.id, LayerKind::Page, &self.tree, &self.laid).identity(&self.identity)
    }

    /// The display list, with the focus ring on `focus`.
    pub(crate) fn list(&self, focus: Option<NodeId>) -> DisplayList {
        let state = match focus {
            Some(node) => SceneState::new().with_focus(node),
            None => SceneState::new(),
        };
        build(&self.tree, &self.laid, &state)
    }
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The skins and the fonts.
pub(crate) struct Page {
    default: Skin,
    /// The skin asked for; `None` draws the built-in one.
    active: Option<Skin>,
    pub(crate) fonts: FontSet,
    /// Bind with provenance, for the inspector.
    pub(crate) traced: bool,
    /// What the loader found in the dev mode's folder the last time it was read, taken
    /// or not.
    pub(crate) report: Option<Report>,
    /// The mode asked for; `None` leaves it to the skin.
    pub(crate) want: Option<Mode>,
    /// The rows of each virtualised list the last layout showed, by the list's key.
    rows: HashMap<String, Range<u32>>,
    /// The width of each list with `item-w` in the last layout, by the list's key: what
    /// its column count is picked from.
    widths: HashMap<String, f32>,
    /// The env value the app is showing or reading, so the table leaves it room.
    pub(crate) reveal: Option<RevealView>,
    /// The plan each inline plan card has ready, by the card's key.
    pub(crate) plans: HashMap<String, PlanView>,
}

impl Page {
    /// The built-in Default skin.
    pub(crate) fn new() -> Result<Page, DrawError> {
        let built_in = gogo_skins::default();
        let package = SkinPackage::from_files(built_in.name, built_in.to_files())
            .map_err(|r| DrawError::BuiltIn(error_lines(&r).join("; ")))?;
        Ok(Page {
            default: Skin::new(package),
            rows: HashMap::new(),
            widths: HashMap::new(),
            reveal: None,
            plans: HashMap::new(),
            want: None,
            active: None,
            fonts: FontSet::bundled(),
            traced: false,
            report: None,
        })
    }

    /// The mode the skin on screen is drawn in; the app's own layers follow it.
    pub(crate) fn mode(&self) -> Mode {
        let skin = self.active.as_ref().unwrap_or(&self.default);
        skin.package.manifest.drawn_mode(self.want)
    }

    /// Takes the skin in `dir`, if it loads without errors, and says what the loader
    /// found, errors and warnings. Otherwise the skin on screen stays.
    fn take(&mut self, dir: &Path) -> (Result<(), Vec<String>>, Report) {
        self.adopt(SkinPackage::load(dir))
    }

    /// Takes what the loader made of a skin.
    fn adopt(&mut self, loaded: Result<SkinPackage, Report>) -> (Result<(), Vec<String>>, Report) {
        let package = match loaded {
            Ok(package) => package,
            Err(report) => return (Err(error_lines(&report)), report),
        };
        let report = package.report().clone();
        if report.error_total() > 0 {
            return (Err(error_lines(&report)), report);
        }
        let mut skin = Skin::new(package);
        // A reload keeps the tab the user was on, where the skin still has it.
        if let Some(old) = &self.active {
            skin.ui = UiState::restore(
                &skin.package.manifest,
                old.ui.iter().map(|(k, v)| (k.to_owned(), v.clone())),
            );
        }
        self.active = Some(skin);
        (Ok(()), report)
    }

    /// The built-in skin again.
    pub(crate) fn use_default(&mut self) {
        self.active = None;
        self.rows.clear();
    }

    /// Takes the skin in `dir` in place of the one on screen, with its own `ui` values.
    /// A skin that does not load changes nothing,
    /// and its errors come back, one line each.
    pub(crate) fn choose(&mut self, dir: &Path) -> Result<(), Vec<String>> {
        self.replace(SkinPackage::load(dir))
    }

    /// [`choose`](Self::choose) for a built-in skin.
    pub(crate) fn choose_built_in(&mut self, skin: BuiltinSkin) -> Result<(), Vec<String>> {
        if skin.name == self.default.package.manifest.name {
            self.use_default();
            return Ok(());
        }
        self.replace(SkinPackage::from_files(skin.name, skin.to_files()))
    }

    fn replace(&mut self, loaded: Result<SkinPackage, Report>) -> Result<(), Vec<String>> {
        let before = self.active.take();
        match self.adopt(loaded).0 {
            Ok(()) => {
                self.rows.clear();
                Ok(())
            }
            Err(e) => {
                self.active = before;
                Err(e)
            }
        }
    }

    /// Puts a scratch skin where the built-in one is, so a test can have a route with
    /// nothing to fall back to.
    #[cfg(test)]
    pub(crate) fn replace_built_in(&mut self, files: Vec<(String, Vec<u8>)>) {
        let package = SkinPackage::from_files("default", files).expect("the scratch skin loads");
        self.default = Skin::new(package);
    }

    /// A `ui` variable of the skin on screen.
    #[cfg(test)]
    pub(crate) fn ui(&self, var: &str) -> Option<&Value> {
        self.active.as_ref().unwrap_or(&self.default).ui.get(var)
    }

    /// `ui.set`: a variable of the skin on screen.
    pub(crate) fn set_ui(&mut self, var: &str, value: Value) -> Result<(), UiStateError> {
        let skin = self.active.as_mut().unwrap_or(&mut self.default);
        skin.ui.set(&skin.package.manifest, var, value)
    }

    /// Like [`choose`](Self::choose), for a reload of the dev mode's folder: the new skin must
    /// also bind `route`, and the loader's report is kept for the inspector.
    pub(crate) fn reload(
        &mut self,
        dir: &Path,
        data: &mut Data,
        route: &str,
    ) -> Result<(), Vec<String>> {
        let before = self.active.take();
        // `take` carries the `ui` values over from the skin it replaces.
        self.active = before.as_ref().map(|s| Skin {
            package: s.package.clone(),
            ui: s.ui.clone(),
        });
        let (loaded, report) = self.take(dir);
        self.report = Some(report);
        let result = loaded.and_then(|()| {
            let bound = match self.bind(data, route, &Lists::default()) {
                (Ok(bound), _) => bound,
                // What fails while data is on the way says nothing about the skin.
                (Err(_), true) => return Ok(()),
                (Err(e), false) => return Err(vec![e.to_string()]),
            };
            // A route the skin leaves to the default one is not a mistake.
            let broken: Vec<String> = bound
                .fallbacks
                .iter()
                .filter_map(|f| match &f.why {
                    FallbackWhy::NotCovered => None,
                    FallbackWhy::FailedToLoad => Some(format!("route {} failed to load", f.route)),
                    FallbackWhy::Bind(e) => Some(e.to_string()),
                })
                .collect();
            if broken.is_empty() {
                Ok(())
            } else {
                Err(broken)
            }
        });
        if result.is_err() {
            self.active = before;
        }
        result
    }

    /// Binds `route`, watching every source the skin reads along the way. The flag
    /// says that one of them has no value yet.
    fn bind(
        &self,
        data: &mut Data,
        route: &str,
        lists: &Lists,
    ) -> (Result<Bound, BindError>, bool) {
        let skin = self.active.as_ref().unwrap_or(&self.default);
        let default = DefaultSkin {
            skin: &self.default.package,
            ui: &self.default.ui,
        };
        let mut passes = 0;
        loop {
            let scope = data.scope();
            let binding = Binding {
                scope: &scope,
                ui: &skin.ui,
                mode: self.mode(),
                default: Some(default),
            };
            let bound = if self.traced {
                skin.package.bind_traced(route, &binding, lists)
            } else {
                skin.package.bind_windowed(route, &binding, lists)
            };
            let asked = scope.asked();
            passes += 1;
            let missing = data.arrives_later() && !asked.is_empty();
            if !data.watch(asked) || passes == PASSES {
                return (bound, missing);
            }
        }
    }

    /// The display list of `route` for a window of `size` logical px.
    #[cfg(any(feature = "fixture", test))]
    pub(crate) fn draw(
        &mut self,
        data: &mut Data,
        route: &str,
        size: (f32, f32),
    ) -> Result<DisplayList, DrawError> {
        data.offer_area(size.0, size.1);
        Ok(self.screen(data, route, size, None)?.list(None))
    }

    /// `route` bound and laid out for a window of `size` logical px, scrolled as `input`
    /// has it (at the top without one).
    pub(crate) fn screen(
        &mut self,
        data: &mut Data,
        route: &str,
        view: impl Into<Viewport>,
        input: Option<&Interaction>,
    ) -> Result<Screen, DrawError> {
        let view = view.into();
        // Which rows of a long list to bind follows from where the last frame had them,
        // and is checked once the new one is laid out: a jump binds again.
        let mut lists = Lists {
            height: view.height,
            shown: self.rows.clone(),
            widths: self.widths.clone(),
            focus: None,
            reveal: self.reveal.clone(),
            plans: self.plans.clone(),
        };
        let mut passes = 0;
        let (bound, laid, id) = loop {
            let location = data.location();
            let id = LayerId(hash(&format!("{} {:?}", location.route, location.params)));
            lists.focus = input
                .and_then(Interaction::focus)
                .filter(|t| t.layer == id)
                .map(|t| t.key.clone());
            let bound = match self.bind(data, route, &lists) {
                (_, true) => return Err(DrawError::Loading),
                (bound, false) => bound?,
            };
            let mut scroll = Scroll::none();
            for (key, y) in input.into_iter().flat_map(|input| input.offsets(id)) {
                if let Some(node) = bound.tree.by_key(key) {
                    scroll.set(node, 0.0, y);
                }
            }
            let laid = layout(&bound.tree, &mut self.fonts, view, &scroll)?;
            let mut stale = false;
            lists.shown.clear();
            for node in bound.tree.iter() {
                let Some(list) = bound.tree.get(node).and_then(|n| n.list.as_ref()) else {
                    continue;
                };
                let (Some(key), Some(need)) =
                    (bound.tree.key(node), laid.rows_needed(&bound.tree, node))
                else {
                    continue;
                };
                stale |= !need.is_empty()
                    && (need.start < list.window.start || need.end > list.window.end);
                lists.shown.insert(key.to_owned(), need);
            }
            // A list that fits its columns to its width and has a new one binds again
            // with it. The count only moves one way (`ColumnFit`), so it settles; the
            // widths carry over to the next frame if the pass cap cuts it short.
            lists.widths.clear();
            for (node, width, changed) in laid.column_fits(&bound.tree) {
                if let Some(key) = bound.tree.key(node) {
                    stale |= changed;
                    lists.widths.insert(key.to_owned(), width);
                }
            }
            passes += 1;
            if !stale || passes == WINDOW_PASSES {
                break (bound, laid, id);
            }
        };
        self.rows = lists.shown;
        self.widths = lists.widths;
        let identity = bound
            .actions
            .iter()
            .map(|(_, call)| hash(&format!("{} {:?}", call.spec.name, call.args)))
            .collect();
        Ok(Screen {
            tree: bound.tree,
            laid,
            actions: bound.actions,
            popups: bound.popups,
            reveals: bound.reveals,
            toggles: bound.toggles,
            plans: bound.plans,
            provenance: bound.provenance,
            fallbacks: bound.fallbacks,
            identity,
            id,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use gogo_ui_scene::Op;

    use super::*;

    /// The built-in skin written out as a folder.
    fn copy_of_default(dir: &Path) -> PathBuf {
        let root = dir.join("default");
        for (path, data) in gogo_skins::default().files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a file in a folder")).expect("folders");
            fs::write(path, data).expect("a write");
        }
        root
    }

    #[test]
    fn a_long_library_is_bound_where_the_route_is_scrolled() {
        use gogo_ui_interact::{Config, Frame, Input, Key, Modifiers};

        let mut data = Data::fixture_with(|| {}, Some(5_000)).expect("fixture data");
        let mut page = Page::new().expect("the built-in skin");
        let go = gogo_contract::actions::action("nav.go")
            .map(|spec| gogo_gui_model::Invocation::new(spec).arg("route", Value::str("library")))
            .expect("nav.go");
        data.invoke(&go, gogo_gui_model::InputEvent(100));
        let size = (1280.0, 800.0);
        let mut input = Interaction::new(Config::default());
        let titles = |screen: &Screen| {
            screen
                .tree
                .iter()
                .filter_map(|id| match &screen.tree.get(id)?.kind {
                    gogo_ui_ir::Kind::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let top = page
            .screen(&mut data, "shell", size, Some(&input))
            .expect("draws");
        assert!(titles(&top).iter().any(|t| t == "Example Quest"));
        // The last row is bound besides what is seen, and little else.
        assert!(titles(&top).iter().any(|t| t == "Filler Game 4999"));
        assert!(!titles(&top).iter().any(|t| t == "Filler Game 100"));

        // End: the last games are bound and in sight in one frame.
        let layers = [top.layer()];
        input.handle(
            Input::KeyDown {
                key: Key::End,
                mods: Modifiers::default(),
                repeat: false,
            },
            std::time::Duration::from_secs(1),
            &Frame { layers: &layers },
        );
        let end = page
            .screen(&mut data, "shell", size, Some(&input))
            .expect("draws");
        let last = end
            .tree
            .iter()
            .find(|&id| {
                matches!(&end.tree.get(id).expect("a node").kind,
                    gogo_ui_ir::Kind::Text { text, .. } if text == "Filler Game 4999")
            })
            .expect("the last game is bound");
        let seen = end.laid.get(last).expect("placed").visible;
        assert!(seen.height() > 0.0);
        assert!(end.tree.len() < 2_000, "{}", end.tree.len());
    }

    /// The library grid's column count in a screen.
    fn grid_columns(screen: &Screen) -> u32 {
        let grid = screen.tree.by_name("grid").expect("the grid");
        screen
            .tree
            .get(grid)
            .and_then(|n| n.fit)
            .expect("fitted")
            .columns
    }

    /// The boxes of the cards in the grid's first row.
    fn first_row(screen: &Screen) -> Vec<gogo_ui_layout::Rect> {
        let grid = screen.tree.by_name("grid").expect("the grid");
        let row = screen.tree.children(grid)[0];
        screen
            .tree
            .children(row)
            .iter()
            .map(|&c| screen.laid.rect(c).expect("placed"))
            .collect()
    }

    #[test]
    fn the_grid_settles_its_columns_in_one_frame_and_keeps_them() {
        let mut data = Data::fixture(|| {}).expect("fixture data");
        let mut page = Page::new().expect("the built-in skin");
        let go = gogo_contract::actions::action("nav.go")
            .map(|spec| gogo_gui_model::Invocation::new(spec).arg("route", Value::str("library")))
            .expect("nav.go");
        data.invoke(&go, gogo_gui_model::InputEvent(100));
        let big = |w: f32, h: f32, zoom: f32| {
            Viewport::new(w / zoom, h / zoom).with_safe_area(w * 0.05 / zoom, h * 0.05 / zoom)
        };
        // Two cards of 170 and a gap of 12 need 352 px of list: the sidebar (224), the
        // padding (64) and the gutter (8) make the edge a 648 px window.
        for (view, want) in [
            (Viewport::new(647.0, 800.0), 1),
            (Viewport::new(648.0, 800.0), 2),
            (Viewport::new(649.0, 800.0), 2),
            (Viewport::new(1280.0, 800.0), 4),
            (big(1280.0, 800.0, 1.75), 2),
        ] {
            // A fresh page has no width yet: the first frame is already settled.
            let mut fresh = Page::new().expect("the built-in skin");
            let first = fresh.screen(&mut data, "shell", view, None).expect("draws");
            assert_eq!(grid_columns(&first), want, "{view:?}");
            let drawn = first.list(None);
            // The same window, frame after frame: the same columns and the same picture.
            for _ in 0..3 {
                let again = fresh.screen(&mut data, "shell", view, None).expect("draws");
                assert_eq!(grid_columns(&again), want, "{view:?}");
                assert_eq!(again.list(None), drawn, "{view:?}");
            }
            // And after another size, back at this one.
            page.screen(&mut data, "shell", Viewport::new(1600.0, 900.0), None)
                .expect("draws");
            // Which rows beyond the window are bound follows the last frame; the cards in
            // the first row are where they were.
            let back = page.screen(&mut data, "shell", view, None).expect("draws");
            assert_eq!(grid_columns(&back), want, "{view:?}");
            assert_eq!(first_row(&back), first_row(&first), "{view:?}");
        }
        // One page across the edge and back, both ways: the count follows the window
        // from the widths the last frame left.
        for (w, want) in [(647.0, 1), (649.0, 2), (647.0, 1), (649.0, 2)] {
            let screen = page
                .screen(&mut data, "shell", Viewport::new(w, 800.0), None)
                .expect("draws");
            assert_eq!(grid_columns(&screen), want, "{w}");
        }
    }

    #[test]
    fn a_broken_edit_keeps_the_last_good_skin() {
        let dir = crate::core::tests::scratch();
        let skin = copy_of_default(dir.path());
        let mut data = Data::fixture(|| {}).expect("fixture data");
        let mut page = Page::new().expect("the built-in skin");
        let route = "shell";
        page.reload(&skin, &mut data, route).expect("a copy loads");
        let good = page.draw(&mut data, route, (960.0, 600.0)).expect("draws");

        let file = skin.join("routes/game.kdl");
        let original = fs::read_to_string(&file).expect("the route");
        fs::write(&file, format!("{original}\nnonsense {{")).expect("a write");
        let errors = page.reload(&skin, &mut data, route).expect_err("broken");
        assert!(errors[0].contains("routes/game.kdl"), "{errors:?}");
        let kept = page.draw(&mut data, route, (960.0, 600.0)).expect("draws");
        assert_eq!(kept, good);

        fs::write(&file, original).expect("a write");
        page.reload(&skin, &mut data, route).expect("fixed");
    }

    #[test]
    fn every_route_of_the_default_skin_draws_on_the_fixture() {
        let mut data = Data::fixture(|| {}).expect("fixture data");
        let mut page = Page::new().expect("the built-in skin");
        for route in gogo_contract::routes::ROUTE_NAMES {
            let list = page.draw(&mut data, route, (960.0, 600.0)).expect(route);
            assert!(
                list.ops.iter().any(|op| matches!(op, Op::Glyphs { .. })),
                "{route}: no text"
            );
        }
    }
}
