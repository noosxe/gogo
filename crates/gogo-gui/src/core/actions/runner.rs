//! `runner.*`: renderer, runtime, display mode and Galaxy.

use std::sync::Arc;

use gogo::linuxapp::{display, envargs, galaxy_switch, manage, snapshots};
use gogo::macapp::MacAppError;
use gogo::macapp::catalog;
use gogo::macapp::compat::{self, DisplayMode, GalaxyMode, Hdr, Os};
use gogo::macapp::renderer::{PROTON_DEFAULT, Renderer};
use gogo_contract::Value;
use gogo_gui_model::{Call, ErrorView, Plan, PromptAnswer, PromptSpec, Secret};
use zeroize::Zeroize as _;

use super::super::engine::Engine;
use super::super::errors;
use super::super::install::{self, Installs, Pipelines, Planning};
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
#[derive(Clone, PartialEq)]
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
    /// `None` clears them.
    Args(Option<Vec<String>>),
    /// `None` clears it.
    Wrapper(Option<Vec<String>>),
    SetEnv {
        name: String,
        value: Secret,
    },
    UnsetEnv(String),
    /// Takes the user's setting of a name that is not a valid variable name away.
    RemoveEnv(String),
    /// Autosnapshot off: a setting like the others, though core keeps it with the
    /// snapshots.
    AutoOff,
}

/// What an action that plans came to.
pub(super) enum Computed {
    /// Nothing to show: write it at once.
    Write(Edit),
    /// Shown on a card first.
    Card {
        edit: Edit,
        plan: Box<Plan>,
        inputs: u64,
    },
    /// A download first, as a job of the installs' queue.
    Download(Box<install::Computed>),
    /// Planning needs an answer.
    Ask(PromptSpec),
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
/// is written at once.
pub(super) async fn plan(
    engine: &Arc<Engine>,
    installs: &Arc<Installs>,
    id: u64,
    edit: Edit,
    given: Vec<PromptAnswer>,
) -> Result<Computed, ErrorView> {
    built(engine, id).await?;
    let gogid = id.to_string();
    match edit {
        Edit::Runtime(runtime) => {
            let (pipelines, game, wanted) = (engine.pipelines(), gogid.clone(), runtime.clone());
            let (same, here) = off(move || {
                let current = manage::compat(&game).map_err(|e| failed(&e))?.runtime;
                let same = current.is_some_and(|c| c.split('/').next() == Some(wanted.as_str()));
                let here = same || pipelines.runtime_here(&wanted).map_err(|e| failed(&e))?;
                Ok((same, here))
            })
            .await?;
            // Picking what the game already has keeps its pinned version.
            if same {
                return Ok(Computed::Write(Edit::Nothing));
            }
            if here {
                return Ok(Computed::Write(Edit::Runtime(runtime)));
            }
            Ok(match installs.plan_runtime(gogid, runtime, given).await? {
                Planning::Ask(question) => Computed::Ask(question),
                Planning::Ready(computed) => Computed::Download(computed),
            })
        }
        Edit::Galaxy(Some(GalaxyMode::Comet)) => {
            let pipelines = engine.pipelines();
            let space = engine.free_space();
            let title = installs.title(id).await;
            let download = off(move || {
                install::comet_plan(pipelines.as_ref(), space.as_ref(), &gogid, &title)
            })
            .await?;
            Ok(match download {
                Some(computed) => Computed::Download(Box::new(computed)),
                None => Computed::Write(Edit::Galaxy(Some(GalaxyMode::Comet))),
            })
        }
        other => Ok(Computed::Write(other)),
    }
}

/// Run `work` off the runtime's workers.
async fn off<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ErrorView> + Send + 'static,
) -> Result<T, ErrorView> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err(ErrorView::failed(NOT_CHANGED, "it stopped")))
}

/// A write of words or values that failed: core's text may quote them, so it goes
/// nowhere.
fn unwritten() -> ErrorView {
    tracing::warn!("{NOT_CHANGED}: the override could not be written");
    ErrorView::failed(NOT_CHANGED, "The game's settings could not be written.")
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
    /// Whether the words or values written may be secret: neither core's errors
    /// nor its warnings, which echo them, may then be logged.
    pub(super) fn secretive(&self) -> bool {
        matches!(
            self,
            Edit::Args(_)
                | Edit::Wrapper(_)
                | Edit::SetEnv { .. }
                | Edit::UnsetEnv(_)
                | Edit::RemoveEnv(_)
        )
    }

    /// Write it, as the CLI does. The warnings are core's.
    pub(super) fn apply(
        self,
        gogid: &str,
        pipelines: &dyn Pipelines,
    ) -> Result<Vec<String>, ErrorView> {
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
            Edit::AutoOff => {
                let (backends, keep_auto) = pipelines.snapshots();
                snapshots::set_auto(gogid, &backends, false, keep_auto)
                    .map(|_| Vec::new())
                    .map_err(|e| super::snapshots::failed(NOT_CHANGED, &e))
            }
            Edit::Runtime(runtime) => key("runtime", &runtime),
            Edit::Display { mode, hdr, monitor } => {
                display::set_display(gogid, mode.map(Some), hdr.map(Some), monitor.map(Some))
                    .map(|done| done.warnings)
                    .map_err(|e| failed(&e))
            }
            Edit::Galaxy(mode) => galaxy_switch::set_galaxy(gogid, mode)
                .map(|done| done.warnings)
                .map_err(|e| failed(&e)),
            Edit::Args(args) => envargs::set_args(gogid, args)
                .map(|done| done.warnings)
                .map_err(|_| unwritten()),
            Edit::Wrapper(words) => envargs::set_wrapper(gogid, words)
                .map(|done| done.warnings)
                .map_err(|_| unwritten()),
            Edit::SetEnv { name, value } => {
                // Core takes a plain `String`; it is wiped as soon as it is written.
                let mut pair = [(name, value.expose().to_string())];
                let done = envargs::set_env(gogid, &pair);
                pair[0].1.zeroize();
                done.map(|done| done.warnings).map_err(|_| unwritten())
            }
            Edit::UnsetEnv(name) => envargs::unset_env(gogid, &[name])
                .map(|done| done.warnings)
                .map_err(|_| unwritten()),
            Edit::RemoveEnv(name) => envargs::remove_stray_env(gogid, &name)
                .map(|done| done.warnings)
                .map_err(|_| unwritten()),
        }
    }
}
