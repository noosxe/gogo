//! `runner.*`: renderer, runtime, display mode and Galaxy.

use gogo::linuxapp::proton::ProtonRef;
use gogo::linuxapp::{display, galaxy_switch, manage, setup};
use gogo::macapp::MacAppError;
use gogo::macapp::catalog;
use gogo::macapp::compat::{self, DisplayMode, GalaxyMode, Hdr, Os};
use gogo::macapp::renderer::{PROTON_DEFAULT, Renderer};
use gogo_contract::{PlanFacts, Value};
use gogo_gui_model::{Call, ErrorView, Plan};

use super::super::engine::Engine;
use super::super::errors;
use super::{built, refused};

pub(super) const ACTIONS: &[&str] = &[
    "runner.set_renderer",
    "runner.next_renderer",
    "runner.set_runtime",
    "runner.set_display",
    "runner.set_galaxy",
];

/// The title of a write that did not happen.
const NOT_CHANGED: &str = "Not changed";

/// One change to a game's override file.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Edit {
    Renderer(String),
    NextRenderer,
    Runtime(String),
    /// The game has what was picked.
    Nothing,
    Display {
        mode: Option<DisplayMode>,
        hdr: Option<Hdr>,
        monitor: Option<String>,
    },
    /// `None` leaves it to the default.
    Galaxy(Option<GalaxyMode>),
}

/// What an action that plans came to.
pub(super) struct Computed {
    pub plan: Plan,
    pub facts: PlanFacts,
    pub inputs: u64,
    pub edit: Edit,
}

/// The choices a `game.runner` select offers. A folder of the user's own is never
/// one: a skin can't name a path (S3).
fn renderers() -> impl Iterator<Item = String> {
    Renderer::on(Os::Linux).iter().map(|r| r.id().to_string())
}

fn runtimes() -> impl Iterator<Item = String> {
    catalog::entries()
        .iter()
        .filter(|e| {
            e.runs_on_os(catalog::Os::Linux) && matches!(e.kind, catalog::Kind::Proton { .. })
        })
        .map(|e| e.id.to_string())
}

pub(super) fn edit(call: &Call) -> Result<Edit, ErrorView> {
    Ok(match call.name() {
        "runner.set_renderer" => {
            let id = call.text("renderer").unwrap_or_default();
            // The select lists it only while it is what applies by itself: core's
            // label for "nothing set", not a value to write.
            if id == PROTON_DEFAULT {
                return Ok(Edit::Nothing);
            }
            if !renderers().any(|r| r == id) {
                return Err(refused("the renderer is not one of this system's"));
            }
            Edit::Renderer(id.to_string())
        }
        "runner.next_renderer" => Edit::NextRenderer,
        "runner.set_runtime" => {
            let id = call.text("runtime").unwrap_or_default();
            if !runtimes().any(|r| r == id) {
                return Err(refused("the runtime is not one from gogo's catalog"));
            }
            Edit::Runtime(id.to_string())
        }
        "runner.set_display" => {
            let mode = match call.text("mode") {
                None => None,
                Some(mode) => Some(
                    DisplayMode::from_key(mode)
                        .ok_or_else(|| refused("the display mode is unknown"))?,
                ),
            };
            let hdr = call
                .bool("hdr")
                .map(|on| if on { Hdr::On } else { Hdr::Off });
            let monitor = call
                .arg("monitor")
                .and_then(Value::as_str)
                .map(str::to_string);
            Edit::Display { mode, hdr, monitor }
        }
        "runner.set_galaxy" => Edit::Galaxy(match call.text("setting") {
            Some("on") => Some(GalaxyMode::Comet),
            Some("off") => Some(GalaxyMode::Off),
            Some("default") => None,
            _ => return Err(refused("the Galaxy setting is unknown")),
        }),
        _ => return Err(errors::unavailable()),
    })
}

/// A planned action's plan. With nothing to download there is nothing to show, so it
/// runs at once.
pub(super) async fn plan(engine: &Engine, id: u64, edit: Edit) -> Result<Computed, ErrorView> {
    built(engine, id).await?;
    let edit = match edit {
        Edit::Runtime(runtime) => {
            tokio::task::spawn_blocking(move || runtime_edit(&id.to_string(), runtime))
                .await
                .unwrap_or_else(|_| Err(ErrorView::failed(NOT_CHANGED, "it stopped")))?
        }
        other => other,
    };
    Ok(Computed {
        plan: Plan::default(),
        facts: PlanFacts::nothing_to_do(),
        inputs: 0,
        edit,
    })
}

/// The runtime to write. Only a build that is here and whole is a plain write.
fn runtime_edit(gogid: &str, runtime: String) -> Result<Edit, ErrorView> {
    let reference = ProtonRef::parse(&runtime).map_err(|_| refused("the runtime is unknown"))?;
    let here = setup::find_proton(&reference)
        .map_err(|e| failed(&e))?
        .is_some_and(|build| setup::changed_managed(&reference, &build.dir).is_none());
    // Picking what the game already has keeps its pinned version.
    let current = manage::compat(gogid).map_err(|e| failed(&e))?.runtime;
    if current.is_some_and(|c| c.split('/').next() == Some(runtime.as_str())) {
        return Ok(Edit::Nothing);
    }
    if !here {
        return Err(ErrorView::usage(
            "Not downloaded yet",
            "This runtime has to be downloaded first; this version of the app can't do that.",
        ));
    }
    Ok(Edit::Runtime(runtime))
}

/// A core error in the app's words; the core's own go to the log.
fn failed(error: &MacAppError) -> ErrorView {
    tracing::warn!("{NOT_CHANGED}: {}", errors::logged(error));
    ErrorView::failed(
        NOT_CHANGED,
        "The game's settings could not be read or written.",
    )
}

impl Edit {
    /// Write it, as the CLI does. The warnings are core's.
    pub(super) fn apply(self, gogid: &str) -> Result<Vec<String>, ErrorView> {
        let key = |key: &str, value: &str| {
            compat::set_user_keys_for(gogid, &[(key, Some(value))], Os::Linux)
                .map(|_| Vec::new())
                .map_err(|e| failed(&e))
        };
        match self {
            Edit::Renderer(renderer) => {
                // Only the game's own setting counts: picking what applies by
                // itself still writes it down.
                let own = compat::load_user_for(gogid, Os::Linux)
                    .map_err(|e| failed(&e))?
                    .entry
                    .renderer;
                if own.as_deref() == Some(renderer.as_str()) {
                    return Ok(Vec::new());
                }
                key("renderer", &renderer)
            }
            Edit::NextRenderer => match manage::next_renderer(gogid, false) {
                Ok(Some(_)) => Ok(Vec::new()),
                Ok(None) => Err(ErrorView::usage(
                    "No other renderer",
                    "There is none left to try for this game.",
                )),
                Err(e) => Err(failed(&e)),
            },
            Edit::Nothing => Ok(Vec::new()),
            Edit::Runtime(runtime) => key("runtime", &runtime),
            Edit::Display { mode, hdr, monitor } => {
                display::set_display(gogid, mode.map(Some), hdr.map(Some), monitor.map(Some))
                    .map(|done| done.warnings)
                    .map_err(|e| failed(&e))
            }
            Edit::Galaxy(mode) => galaxy_switch::set_galaxy(gogid, mode)
                .map(|done| done.warnings)
                .map_err(|e| failed(&e)),
        }
    }
}
