//! The scenes the renderers are tested on (design 28 §7): a sheet with every effect, and
//! routes of the Default skin on fixture data. Both go through layout and the scene
//! builder, so lowering is exercised too. Fonts are the bundled set only.

use std::time::{Duration, Instant};

use gogo_gui_model::fixture::{Fixture, FixtureState};
use gogo_skin::{Binding, Lists, Mode, SkinPackage, UiState, Value};
use gogo_skins::BuiltinSkin;
use gogo_ui_ir::{
    Bloom, Color, Dim, Effect, Fill, Fit, GlowLayer, GradientStop, ImageSource, Kind, LayoutStyle,
    Node, NodeId, Paint, Position, Shape, Sides, Stroke, TextStyle, Tree,
};
use gogo_ui_layout::{Scroll, Viewport, layout};
use gogo_ui_scene::{DisplayList, MemoryStore, SceneState, build};
use gogo_ui_text::FontSet;

use crate::{FixtureScope, covers};

/// A display list and the images it needs.
#[derive(Debug)]
pub struct Scene {
    /// A name for files and messages.
    pub name: &'static str,
    /// What to draw.
    pub list: DisplayList,
    /// Its images.
    pub images: MemoryStore,
}

/// The size of the route scenes in logical px.
pub const ROUTE_SIZE: (f32, f32) = (960.0, 600.0);

/// Why a scene could not be built.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SceneError {
    /// The skin did not load or bind.
    #[error("the skin did not bind: {0}")]
    Skin(String),
    /// The tree was refused.
    #[error(transparent)]
    Tree(#[from] gogo_ui_ir::TreeError),
    /// Layout failed.
    #[error(transparent)]
    Layout(#[from] gogo_ui_layout::LayoutError),
}

fn scene(name: &'static str, list: DisplayList) -> Scene {
    let images = covers::store_for(&list);
    Scene { name, list, images }
}

/// Every scene: the effects sheet, the Default skin's `game` and `shell` routes and each
/// other built-in skin's `game` route.
///
/// # Errors
/// [`SceneError`] when one of them cannot be built.
pub fn all() -> Result<Vec<Scene>, SceneError> {
    Ok(vec![
        effects_sheet()?,
        default_route("default-game", "game")?,
        default_route("default-shell", "shell")?,
        instrument_game()?,
        slab_game()?,
    ])
}

/// A route of the built-in Default skin on [`FixtureScope`], without the shell.
///
/// # Errors
/// [`SceneError`].
pub fn default_route(name: &'static str, route: &str) -> Result<Scene, SceneError> {
    route_of((gogo_skins::default(), None), name, route, None)
}

/// The Default skin's `shell` route in its light set.
///
/// # Errors
/// [`SceneError`].
pub fn default_light_shell() -> Result<Scene, SceneError> {
    let skin = (gogo_skins::default(), Some(Mode::Light));
    route_of(skin, "default-light-shell", "shell", None)
}

/// The Instrument skin's `shell` route in its dark set.
///
/// # Errors
/// [`SceneError`].
pub fn instrument_dark_shell() -> Result<Scene, SceneError> {
    let skin = (gogo_skins::INSTRUMENT, Some(Mode::Dark));
    route_of(skin, "instrument-dark-shell", "shell", None)
}

/// The Slab skin's `shell` route in its dark set.
///
/// # Errors
/// [`SceneError`].
pub fn slab_dark_shell() -> Result<Scene, SceneError> {
    let skin = (gogo_skins::SLAB, Some(Mode::Dark));
    route_of(skin, "slab-dark-shell", "shell", None)
}

/// The Slab skin's `game` route in its dark set: the poster and the deep blocks.
///
/// # Errors
/// [`SceneError`].
pub fn slab_dark_game() -> Result<Scene, SceneError> {
    let skin = (gogo_skins::SLAB, Some(Mode::Dark));
    route_of(skin, "slab-dark-game", "game", None)
}

/// A route of a built-in skin on [`FixtureScope`], without the shell.
///
/// # Errors
/// [`SceneError`].
pub fn built_in_route(
    skin: BuiltinSkin,
    name: &'static str,
    route: &str,
) -> Result<Scene, SceneError> {
    route_of((skin, None), name, route, None)
}

/// The Instrument skin's `game` route: gradients, grain, glow and the display effects.
///
/// # Errors
/// [`SceneError`].
pub fn instrument_game() -> Result<Scene, SceneError> {
    built_in_route(gogo_skins::INSTRUMENT, "instrument-game", "game")
}

/// The Slab skin's `game` route: hard shadows and thick borders, for the renderers.
///
/// # Errors
/// [`SceneError`].
pub fn slab_game() -> Result<Scene, SceneError> {
    built_in_route(gogo_skins::SLAB, "slab-game", "game")
}

/// A route of a built-in skin inside its shell, as the window shows it.
///
/// # Errors
/// [`SceneError`].
pub fn built_in_page(
    skin: BuiltinSkin,
    name: &'static str,
    route: &str,
) -> Result<Scene, SceneError> {
    route_of((skin, None), name, "shell", Some(route))
}

/// A built-in skin's `game` page inside its shell, as the window shows it, at a window
/// size in logical px.
///
/// # Errors
/// [`SceneError`].
pub fn game_page(
    skin: BuiltinSkin,
    name: &'static str,
    mode: Mode,
    size: (f32, f32),
) -> Result<Scene, SceneError> {
    bound_scene(
        package_of(skin)?,
        Some(mode),
        name,
        "shell",
        Some("game"),
        Viewport::new(size.0, size.1),
    )
}

/// A built-in skin's `game` page inside its shell in big screen at a 1280x800 window
/// (`gui.big_screen`): zoomed 1.75 times, inside a 5 % safe area.
///
/// # Errors
/// [`SceneError`].
pub fn big_screen_game_page(
    skin: BuiltinSkin,
    name: &'static str,
    mode: Mode,
) -> Result<Scene, SceneError> {
    let viewport = big_screen((1280.0, 800.0), 1.75);
    bound_scene(
        package_of(skin)?,
        Some(mode),
        name,
        "shell",
        Some("game"),
        viewport,
    )
}

/// Big screen (`gui.big_screen`) in a window of `window` logical px: zoomed by `zoom`
/// inside a 5 % safe area, in the zoomed frame's logical px (design 25 "Scale and big
/// screen"). The review's 1280x800 window zooms 1.75 times, a 960x600 one 1.35 times.
pub fn big_screen(window: (f32, f32), zoom: f32) -> Viewport {
    Viewport::new(window.0 / zoom, window.1 / zoom)
        .with_safe_area(window.0 * 0.05 / zoom, window.1 * 0.05 / zoom)
}

/// A built-in skin's page on `route` inside its shell, bound as the window binds it
/// (lists fitted to their width, [`settle`]), in `viewport`.
///
/// # Errors
/// [`SceneError`].
pub fn settled_page(
    skin: BuiltinSkin,
    mode: Mode,
    scope: &FixtureScope,
    viewport: Viewport,
) -> Result<LibraryFrame, SceneError> {
    let package = package_of(skin)?;
    let ui = UiState::defaults(&package.manifest);
    let mut scope = scope.clone();
    scope.set_area(viewport);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: package.manifest.drawn_mode(Some(mode)),
        default: None,
    };
    settle(&package, &binding, viewport, 0.0)
}

/// A built-in skin's page on `route` inside its shell in big screen at a 1280x800
/// window, bound as the window binds it.
///
/// # Errors
/// [`SceneError`].
pub fn big_screen_page(
    skin: BuiltinSkin,
    name: &'static str,
    mode: Mode,
    route: &str,
) -> Result<Scene, SceneError> {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(crate::GAME_ID));
    let f = settled_page(skin, mode, &scope, big_screen((1280.0, 800.0), 1.75))?;
    Ok(scene(name, build(&f.tree, &f.laid, &SceneState::new())))
}

/// The size of the [`env_table`] scenes in logical px: the table as wide as the side
/// column the built-in skins put it in.
pub const TABLE_SIZE: (f32, f32) = (452.0, 300.0);

/// A built-in skin's `env-table` on its own, with the part styles its `game` route gives
/// it. The `game` route's picture may end above the table.
///
/// # Errors
/// [`SceneError`].
pub fn env_table(skin: BuiltinSkin, name: &'static str, mode: Mode) -> Result<Scene, SceneError> {
    const ROUTE: &str = r#"route "game" {
    column padding=16 {
        env-table game="{$id}" row-actions="menu" title="Environment" {
            part "title" style="card-title"
            part "header" style="env-head"
        }
    }
}
"#;
    let mut files = skin.to_files();
    for (path, data) in &mut files {
        if path == "routes/game.kdl" {
            *data = ROUTE.as_bytes().to_vec();
        }
    }
    let package =
        SkinPackage::from_files(skin.name, files).map_err(|r| SceneError::Skin(r.to_string()))?;
    bound_scene(
        package,
        Some(mode),
        name,
        "game",
        None,
        Viewport::new(TABLE_SIZE.0, TABLE_SIZE.1),
    )
}

/// A built-in skin's `updates` route with a plan ready in its inline `plan-card`, as the
/// app shows the updates it planned.
///
/// # Errors
/// [`SceneError`].
pub fn plan_card(skin: BuiltinSkin, name: &'static str, mode: Mode) -> Result<Scene, SceneError> {
    let package = package_of(skin)?;
    let scope = FixtureScope::new();
    let ui = UiState::defaults(&package.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: package.manifest.drawn_mode(Some(mode)),
        default: None,
    };
    let skin_error = |e: gogo_skin::BindError| SceneError::Skin(format!("{e:?}"));
    let first = package.bind("updates", &binding).map_err(skin_error)?;
    let key = first
        .plans
        .first()
        .ok_or_else(|| SceneError::Skin("the updates route has no inline plan card".to_owned()))?
        .key
        .clone();
    let mut lists = Lists {
        height: ROUTE_SIZE.1,
        ..Lists::default()
    };
    lists.plans.insert(key, plan_view());
    let bound = package
        .bind_windowed("updates", &binding, &lists)
        .map_err(skin_error)?;
    let laid = layout(
        &bound.tree,
        &mut FontSet::bundled(),
        Viewport::new(ROUTE_SIZE.0, ROUTE_SIZE.1),
        &Scroll::none(),
    )?;
    Ok(scene(name, build(&bound.tree, &laid, &SceneState::new())))
}

/// The plan the inline card shows in the plan scenes.
fn plan_view() -> gogo_skin::PlanView {
    gogo_skin::PlanView {
        title: "Update to 1.5.0?".to_owned(),
        verb: "Update".to_owned(),
        badge: None,
        steps: [
            "Download: 1.5.0 installer (212 MB)",
            "Replace: 14 files",
            "Snapshot: saves before the update",
        ]
        .map(str::to_owned)
        .to_vec(),
        totals: Some("To download: 212 MB. Disk use: +48 MB".to_owned()),
        warnings: Vec::new(),
        reversible: true,
        destructive: false,
        subject: "Example Quest".to_owned(),
        changed: false,
        serial: 1,
    }
}

/// The `updates` page inside the shell with a plan ready in its inline `plan-card`, bound as
/// the window does, and the card's node.
///
/// # Errors
/// [`SceneError`].
pub fn plan_page(
    skin: BuiltinSkin,
    mode: Mode,
    viewport: Viewport,
) -> Result<(gogo_skin::Bound, gogo_ui_ir::NodeId), SceneError> {
    let package = package_of(skin)?;
    let mut scope = FixtureScope::new();
    scope.set_route("updates", None);
    scope.set_area(viewport);
    let ui = UiState::defaults(&package.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: package.manifest.drawn_mode(Some(mode)),
        default: None,
    };
    let skin_error = |e: gogo_skin::BindError| SceneError::Skin(format!("{e:?}"));
    let first = package.bind("shell", &binding).map_err(skin_error)?;
    let key = first
        .plans
        .first()
        .ok_or_else(|| SceneError::Skin("the updates page has no inline plan card".to_owned()))?
        .key
        .clone();
    let mut lists = Lists {
        height: viewport.height,
        ..Lists::default()
    };
    lists.plans.insert(key, plan_view());
    let bound = package
        .bind_windowed("shell", &binding, &lists)
        .map_err(skin_error)?;
    let node = bound
        .plans
        .first()
        .ok_or_else(|| SceneError::Skin("the plan card went missing".to_owned()))?
        .node;
    Ok((bound, node))
}

/// [`plan_page`] drawn at a window size in logical px.
///
/// # Errors
/// [`SceneError`].
pub fn updates_page_with_plan(
    skin: BuiltinSkin,
    name: &'static str,
    mode: Mode,
    size: (f32, f32),
) -> Result<Scene, SceneError> {
    let (bound, _) = plan_page(skin, mode, Viewport::new(size.0, size.1))?;
    let laid = layout(
        &bound.tree,
        &mut FontSet::bundled(),
        Viewport::new(size.0, size.1),
        &Scroll::none(),
    )?;
    Ok(scene(name, build(&bound.tree, &laid, &SceneState::new())))
}

/// The Default skin's shell over the fixture in `state`, showing `route` (the state's own
/// when `None`).
///
/// # Errors
/// [`SceneError`].
pub fn default_state(
    name: &'static str,
    state: FixtureState,
    route: Option<&str>,
) -> Result<Scene, SceneError> {
    let on = (
        FixtureScope::from(state.fixture(None)),
        package_of(gogo_skins::default())?,
    );
    let inside = route.unwrap_or(state.route());
    let size = Viewport::new(ROUTE_SIZE.0, ROUTE_SIZE.1);
    bound_scene_on(on, None, name, "shell", Some(inside), size)
}

fn package_of(skin: BuiltinSkin) -> Result<SkinPackage, SceneError> {
    SkinPackage::from_files(skin.name, skin.to_files()).map_err(|r| SceneError::Skin(r.to_string()))
}

fn route_of(
    (skin, mode): (BuiltinSkin, Option<Mode>),
    name: &'static str,
    route: &str,
    inside: Option<&str>,
) -> Result<Scene, SceneError> {
    let size = Viewport::new(ROUTE_SIZE.0, ROUTE_SIZE.1);
    bound_scene(package_of(skin)?, mode, name, route, inside, size)
}

fn bound_scene(
    package: SkinPackage,
    mode: Option<Mode>,
    name: &'static str,
    route: &str,
    inside: Option<&str>,
    viewport: Viewport,
) -> Result<Scene, SceneError> {
    let on = (FixtureScope::new(), package);
    bound_scene_on(on, mode, name, route, inside, viewport)
}

fn bound_scene_on(
    (mut scope, package): (FixtureScope, SkinPackage),
    mode: Option<Mode>,
    name: &'static str,
    route: &str,
    inside: Option<&str>,
    viewport: Viewport,
) -> Result<Scene, SceneError> {
    if let Some(inside) = inside {
        scope.set_route(inside, (inside == "game").then_some(crate::GAME_ID));
    }
    scope.set_area(viewport);
    let ui = UiState::defaults(&package.manifest);
    let bound = package
        .bind(
            route,
            &Binding {
                scope: &scope,
                ui: &ui,
                mode: package.manifest.drawn_mode(mode),
                default: None,
            },
        )
        .map_err(|e| SceneError::Skin(format!("{e:?}")))?;
    let laid = layout(
        &bound.tree,
        &mut FontSet::bundled(),
        viewport,
        &Scroll::none(),
    )?;
    Ok(scene(name, build(&bound.tree, &laid, &SceneState::new())))
}

const CELL: (f32, f32) = (112.0, 100.0);
const COLUMNS: usize = 5;

/// A tree being built, with keys counted for it.
struct Sheet {
    tree: Tree,
    keys: usize,
}

/// A style placing a node at `(x, y)` in its parent with a size.
fn at(x: f32, y: f32, w: f32, h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::default();
    s.position = Position::Absolute;
    s.inset = Sides {
        top: Dim::Px(y),
        right: Dim::Auto,
        bottom: Dim::Auto,
        left: Dim::Px(x),
    };
    s.width = Dim::Px(w);
    s.height = Dim::Px(h);
    s
}

fn boxed(layout: LayoutStyle, paint: Paint) -> Node {
    let mut n = Node::new(Kind::Box);
    n.layout = layout;
    n.paint = paint;
    n
}

fn solid(rgba: [u8; 4], radius: f32, effects: Vec<Effect>) -> Paint {
    Paint {
        radius: [radius; 4],
        effects,
        ..Paint::solid(Color(rgba))
    }
}

fn stops(colors: &[(f32, [u8; 4])]) -> Vec<GradientStop> {
    colors
        .iter()
        .map(|&(offset, c)| GradientStop {
            offset,
            color: Color(c),
        })
        .collect()
}

const WHITE: [u8; 4] = [244, 244, 248, 255];
const BLUE: [u8; 4] = [48, 92, 200, 255];

impl Sheet {
    fn add(&mut self, parent: NodeId, node: Node) -> Result<NodeId, SceneError> {
        self.keys += 1;
        Ok(self
            .tree
            .add_child(parent, format!("n{}", self.keys), node)?)
    }

    /// The `i`th cell of the grid.
    fn cell(&mut self, i: usize) -> Result<NodeId, SceneError> {
        let x = (i % COLUMNS) as f32 * CELL.0;
        let y = (i / COLUMNS) as f32 * CELL.1;
        let root = self.tree.root();
        self.add(root, boxed(at(x, y, CELL.0, CELL.1), Paint::default()))
    }

    /// A box of `paint` in the middle of the `i`th cell.
    fn card(&mut self, i: usize, paint: Paint) -> Result<NodeId, SceneError> {
        let cell = self.cell(i)?;
        self.add(cell, boxed(at(16.0, 16.0, 80.0, 68.0), paint))
    }

    fn text(
        &mut self,
        parent: NodeId,
        layout: LayoutStyle,
        text: &str,
        style: TextStyle,
    ) -> Result<NodeId, SceneError> {
        let mut n = Node::new(Kind::Text {
            text: text.to_owned(),
            style,
        });
        n.layout = layout;
        self.add(parent, n)
    }

    fn image(
        &mut self,
        parent: NodeId,
        layout: LayoutStyle,
        handle: &str,
        fit: Fit,
        paint: Paint,
    ) -> Result<NodeId, SceneError> {
        let mut n = Node::new(Kind::Image {
            source: ImageSource::Handle(handle.into()),
            fit,
        });
        n.layout = layout;
        n.paint = paint;
        self.add(parent, n)
    }

    /// Vertical colour bars: something sharp for a backdrop blur to soften.
    fn bars(&mut self, parent: NodeId, width: f32, height: f32) -> Result<(), SceneError> {
        let colors = [
            [230, 60, 60, 255],
            [240, 190, 40, 255],
            [50, 170, 90, 255],
            BLUE,
            WHITE,
            [20, 20, 28, 255],
        ];
        let w = width / colors.len() as f32;
        for (i, c) in colors.into_iter().enumerate() {
            let layout = at(i as f32 * w, 0.0, w, height);
            self.add(parent, boxed(layout, solid(c, 0.0, Vec::new())))?;
        }
        Ok(())
    }
}

/// One sheet with every effect of design 28 §2, a backdrop inside an open opacity layer and
/// clip, borders, an icon, a focus ring and images scaled up, down and by each fit.
///
/// # Errors
/// [`SceneError`].
pub fn effects_sheet() -> Result<Scene, SceneError> {
    let size = (CELL.0 * COLUMNS as f32, CELL.1 * 4.0);
    let mut root = LayoutStyle::default();
    root.width = Dim::Px(size.0);
    root.height = Dim::Px(size.1);
    let mut s = Sheet {
        tree: Tree::new(
            "sheet",
            boxed(root, solid([104, 112, 128, 255], 0.0, Vec::new())),
        ),
        keys: 0,
    };
    let shadow = |dx, dy, blur, spread, color| Effect::Shadow {
        dx,
        dy,
        blur,
        spread,
        color: Color(color),
    };

    // Row 1: shadows, glow, inner shadow.
    s.card(
        0,
        solid(
            WHITE,
            10.0,
            vec![shadow(0.0, 6.0, 18.0, 0.0, [0, 0, 0, 170])],
        ),
    )?;
    s.card(
        1,
        solid(
            WHITE,
            6.0,
            vec![
                shadow(-4.0, -4.0, 10.0, 3.0, [20, 40, 200, 200]),
                shadow(6.0, 6.0, 0.0, 2.0, [0, 0, 0, 140]),
            ],
        ),
    )?;
    s.card(
        2,
        solid(
            [20, 20, 30, 255],
            12.0,
            vec![Effect::Glow {
                layers: vec![
                    GlowLayer {
                        radius: 6.0,
                        color: Color([255, 60, 220, 255]),
                    },
                    GlowLayer {
                        radius: 20.0,
                        color: Color([40, 230, 255, 220]),
                    },
                ],
            }],
        ),
    )?;
    s.card(
        3,
        solid(
            WHITE,
            14.0,
            vec![Effect::InnerShadow {
                dx: 0.0,
                dy: 4.0,
                blur: 12.0,
                color: Color([0, 0, 0, 200]),
            }],
        ),
    )?;
    let mut corners = solid(
        WHITE,
        0.0,
        vec![shadow(0.0, 4.0, 12.0, 0.0, [0, 0, 0, 180])],
    );
    corners.radius = [24.0, 4.0, 16.0, 0.0];
    s.card(4, corners)?;

    // Row 2: text and gradients.
    let bloomed = s.card(5, solid([16, 18, 28, 255], 6.0, Vec::new()))?;
    s.text(
        bloomed,
        at(8.0, 18.0, 72.0, 32.0),
        "Bloom",
        TextStyle {
            size: 22.0,
            weight: 700.0,
            color: Color([220, 255, 255, 255]),
            bloom: Some(Bloom {
                radius: 12.0,
                color: Color([0, 220, 255, 255]),
            }),
            ..TextStyle::default()
        },
    )?;
    let text = s.card(6, solid(WHITE, 6.0, Vec::new()))?;
    for (y, string, style) in [
        (
            6.0,
            "Small 10px Ag",
            TextStyle {
                size: 10.0,
                ..TextStyle::default()
            },
        ),
        (
            22.0,
            "Narrow bold",
            TextStyle {
                size: 15.0,
                weight: 800.0,
                width: 70.0,
                ..TextStyle::default()
            },
        ),
        (
            46.0,
            "mono 0O1l",
            TextStyle {
                family: "JetBrains Mono".into(),
                size: 12.0,
                color: Color(BLUE),
                ..TextStyle::default()
            },
        ),
    ] {
        s.text(text, at(5.0, y, 75.0, 18.0), string, style)?;
    }
    s.card(
        7,
        Paint {
            fill: Some(Fill::Linear {
                angle: 135.0,
                stops: stops(&[
                    (0.0, [250, 200, 60, 255]),
                    (0.5, [230, 60, 130, 255]),
                    (1.0, [40, 40, 160, 255]),
                ]),
            }),
            radius: [8.0; 4],
            ..Paint::default()
        },
    )?;
    s.card(
        8,
        Paint {
            fill: Some(Fill::Radial {
                stops: stops(&[(0.0, WHITE), (0.6, BLUE), (1.0, [10, 10, 20, 0])]),
            }),
            ..Paint::default()
        },
    )?;
    s.card(
        9,
        solid(
            BLUE,
            8.0,
            vec![Effect::Noise {
                amount: 0.3,
                seed: 7,
            }],
        ),
    )?;

    // Row 3: scanlines, reflection, backdrop, shapes and borders.
    s.card(
        10,
        solid(
            [120, 220, 150, 255],
            10.0,
            vec![Effect::Scanlines {
                period: 4.0,
                alpha: 0.45,
            }],
        ),
    )?;
    s.card(
        11,
        solid(
            [30, 34, 60, 255],
            12.0,
            vec![Effect::Reflection {
                angle: 120.0,
                alpha: 0.55,
            }],
        ),
    )?;
    let behind = s.card(12, Paint::default())?;
    s.bars(behind, 80.0, 68.0)?;
    s.add(
        behind,
        boxed(
            at(12.0, 14.0, 56.0, 40.0),
            solid(
                [255, 255, 255, 50],
                12.0,
                vec![Effect::BackdropBlur { radius: 6.0 }],
            ),
        ),
    )?;
    // A scroll container (clips) at 0.7 opacity holding a backdrop that sticks out of it.
    let faded = s.card(
        13,
        Paint {
            opacity: 0.7,
            ..Paint::default()
        },
    )?;
    s.bars(faded, 80.0, 68.0)?;
    s.add(
        faded,
        boxed(
            at(30.0, 20.0, 70.0, 60.0),
            solid(
                [0, 0, 0, 40],
                16.0,
                vec![Effect::BackdropBlur { radius: 5.0 }],
            ),
        ),
    )?;
    let ringed = s.card(
        14,
        Paint {
            shape: Shape::Circle,
            border: [Some(Stroke {
                width: 4.0,
                color: Color(WHITE),
            }); 4],
            ring: Some(Stroke {
                width: 3.0,
                color: Color([250, 200, 60, 255]),
            }),
            ..Paint::solid(Color(BLUE))
        },
    )?;

    // Row 4: per-side borders with an icon, then images.
    let side = |c| {
        Some(Stroke {
            width: 6.0,
            color: Color(c),
        })
    };
    let bordered = s.card(
        15,
        Paint {
            border: [
                side([230, 60, 60, 255]),
                side([240, 190, 40, 255]),
                side([50, 170, 90, 255]),
                side(BLUE),
            ],
            radius: [10.0; 4],
            ..Paint::solid(Color(WHITE))
        },
    )?;
    let mut icon = Node::new(Kind::Icon("play".into()));
    icon.layout = at(24.0, 18.0, 32.0, 32.0);
    icon.paint = Paint::solid(Color(BLUE));
    s.add(bordered, icon)?;
    let cover = s.card(16, Paint::default())?;
    s.image(
        cover,
        at(16.0, 0.0, 48.0, 68.0),
        "art:sheet:background",
        Fit::Cover,
        solid([0, 0, 0, 255], 10.0, Vec::new()),
    )?;
    let contain = s.card(17, Paint::default())?;
    s.image(
        contain,
        at(0.0, 0.0, 80.0, 68.0),
        "art:sheet:logo",
        Fit::Contain,
        solid([20, 20, 28, 255], 0.0, Vec::new()),
    )?;
    let up = s.card(18, Paint::default())?;
    s.image(
        up,
        at(0.0, 0.0, 80.0, 68.0),
        covers::CHECKER,
        Fit::Fill,
        Paint::default(),
    )?;
    let down = s.card(19, Paint::default())?;
    s.image(
        down,
        at(20.0, 4.0, 45.0, 60.0),
        "art:sheet:cover",
        Fit::Cover,
        Paint::default(),
    )?;

    let laid = layout(
        &s.tree,
        &mut FontSet::bundled(),
        Viewport::new(size.0, size.1),
        &Scroll::none().with(faded, 0.0, 0.0),
    )?;
    let state = SceneState::new().with_focus(ringed);
    Ok(scene("effects", build(&s.tree, &laid, &state)))
}

/// A shell route bound the way the app binds it: a long list's rows and a fitted list's
/// columns as layout found them.
#[derive(Debug)]
pub struct LibraryFrame {
    /// The bound tree.
    pub tree: Tree,
    /// Its layout.
    pub laid: gogo_ui_layout::Laid,
    /// Time spent binding, in every pass.
    pub bind: std::time::Duration,
    /// Time spent in layout, in every pass.
    pub layout: std::time::Duration,
}

/// The library with `games` games in the `view` (`grid` or `list`), its route scrolled by
/// `offset` px, in a window of `size` logical px. As the app does, it binds the rows a
/// first guess says are seen, lays them out, and binds again if the guess was wrong.
///
/// # Errors
/// [`SceneError`].
pub fn library(
    games: usize,
    view: &str,
    offset: f32,
    size: (f32, f32),
) -> Result<LibraryFrame, SceneError> {
    library_of(gogo_skins::default(), games, view, offset, size)
}

fn library_of(
    skin: BuiltinSkin,
    games: usize,
    view: &str,
    offset: f32,
    size: (f32, f32),
) -> Result<LibraryFrame, SceneError> {
    let package = package_of(skin)?;
    let mut scope = FixtureScope::new();
    scope.set_route("library", None);
    let list = Fixture::new().with_library(games);
    for name in ["library", "library.stats"] {
        if let Some(value) = list.var(name) {
            scope.set_var(name, value.clone());
        }
    }
    scope.set_area(Viewport::new(size.0, size.1));
    let mut ui = UiState::defaults(&package.manifest);
    ui.set(&package.manifest, "view", Value::str(view))
        .map_err(|e| SceneError::Skin(e.to_string()))?;
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: package.manifest.drawn_mode(None),
        default: None,
    };
    settle(&package, &binding, Viewport::new(size.0, size.1), offset)
}

/// The `shell` route bound and laid out as the window does it, with its `main` scroll
/// container scrolled by `offset` px: it binds the rows a first guess says are seen and
/// each list's columns at their most, lays them out, and binds again while a list's
/// rows or its column count (`item-w`) were wrong.
///
/// # Errors
/// [`SceneError`].
pub fn settle(
    package: &SkinPackage,
    binding: &Binding<'_>,
    viewport: Viewport,
    offset: f32,
) -> Result<LibraryFrame, SceneError> {
    let mut fonts = FontSet::bundled();
    let mut lists = Lists {
        height: viewport.height,
        ..Lists::default()
    };
    let (mut binding_time, mut layout_time) = (Duration::ZERO, Duration::ZERO);
    let mut passes = 0;
    loop {
        let start = Instant::now();
        let bound = package
            .bind_windowed("shell", binding, &lists)
            .map_err(|e| SceneError::Skin(e.to_string()))?;
        binding_time += start.elapsed();
        let mut scroll = Scroll::none();
        for id in bound.tree.iter() {
            if bound.tree.get(id).and_then(|n| n.name.as_deref()) == Some("main") {
                scroll.set(id, 0.0, offset);
            }
        }
        let start = Instant::now();
        let laid = layout(&bound.tree, &mut fonts, viewport, &scroll)?;
        layout_time += start.elapsed();
        let mut stale = false;
        for id in bound.tree.iter() {
            let (Some(list), Some(key), Some(need)) = (
                bound.tree.get(id).and_then(|n| n.list.as_ref()),
                bound.tree.key(id),
                laid.rows_needed(&bound.tree, id),
            ) else {
                continue;
            };
            stale |=
                !need.is_empty() && (need.start < list.window.start || need.end > list.window.end);
            lists.shown.insert(key.to_owned(), need);
        }
        lists.widths.clear();
        for (id, width, changed) in laid.column_fits(&bound.tree) {
            if let Some(key) = bound.tree.key(id) {
                stale |= changed;
                lists.widths.insert(key.to_owned(), width);
            }
        }
        passes += 1;
        if !stale || passes == 4 {
            return Ok(LibraryFrame {
                tree: bound.tree,
                laid,
                bind: binding_time,
                layout: layout_time,
            });
        }
    }
}

/// [`library`] drawn at [`ROUTE_SIZE`].
///
/// # Errors
/// [`SceneError`].
pub fn library_scene(
    name: &'static str,
    games: usize,
    view: &str,
    offset: f32,
) -> Result<Scene, SceneError> {
    let f = library(games, view, offset, ROUTE_SIZE)?;
    Ok(scene(name, build(&f.tree, &f.laid, &SceneState::new())))
}

/// [`library_scene`]'s grid from the top, of a built-in skin.
///
/// # Errors
/// [`SceneError`].
pub fn built_in_library(
    skin: BuiltinSkin,
    name: &'static str,
    games: usize,
) -> Result<Scene, SceneError> {
    let f = library_of(skin, games, "grid", 0.0, ROUTE_SIZE)?;
    Ok(scene(name, build(&f.tree, &f.laid, &SceneState::new())))
}
