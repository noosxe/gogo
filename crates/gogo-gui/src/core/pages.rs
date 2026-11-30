//! The sources of one game that come from this machine alone: whoever is signed in and
//! with no network.

use std::sync::Arc;

use gogo_contract::Value;
use gogo_gui_model::ErrorView;

use super::engine::{Engine, Read};
use super::local::{Local, Runner, Unread};
use super::values::{self, line, list, map, opt, str};

/// The sources read here, so that opening the game page reads them again: nothing tells
/// the app when the CLI changed them.
pub(super) const LOCAL_SOURCES: &[&str] = &["game.runner"];

impl Engine {
    /// `read` of the built Linux game `id`, off the runtime's workers. Any other game
    /// gets the source's neutral value, and no error.
    async fn of_built<T: Send + 'static>(
        &self,
        source: &str,
        id: u64,
        read: impl FnOnce(&dyn Local) -> Result<Option<T>, Unread> + Send + 'static,
    ) -> Result<Option<T>, ErrorView> {
        let installed = self
            .installed()
            .await
            .map_err(|e| unread(source, &e.to_string()))?;
        if !installed.get(&id).is_some_and(|b| b.linux) {
            return Ok(None);
        }
        let local: Arc<dyn Local> = self.local();
        tokio::task::spawn_blocking(move || read(local.as_ref()))
            .await
            .unwrap_or(Err(Unread))
            .map_err(|e| unread(source, &e.to_string()))
    }

    pub(super) async fn runner(&self, id: u64) -> Read {
        let name = "game.runner";
        match self.of_built(name, id, move |local| local.runner(id)).await {
            Ok(Some(runner)) => {
                // Only Comet signs in, so only then is the token store asked.
                let signed_in = runner.comet && self.session().await.ok().flatten().is_some();
                (runner_value(&runner, signed_in), Vec::new())
            }
            Ok(None) => (values::nothing(name), Vec::new()),
            Err(error) => (values::nothing(name), vec![error]),
        }
    }
}

fn unread(source: &str, message: &str) -> ErrorView {
    tracing::warn!("{source}: {message}");
    ErrorView::new("Error", "The game could not be read", message, "", "1")
}

fn texts(items: &[String]) -> Value {
    list(items.iter().map(|s| line(s)))
}

fn runner_value(r: &Runner, signed_in: bool) -> Value {
    let state = match (r.comet, signed_in) {
        (false, _) => "not_installed",
        (true, true) => "signed_in",
        (true, false) => "signed_out",
    };
    let setting = match r.galaxy_own {
        Some(true) => "on",
        Some(false) => "off",
        None => "default",
    };
    map([
        ("platform", str("linux")),
        ("renderer", line(&r.renderer)),
        ("renderer_options", texts(&r.renderer_options)),
        (
            "runtime",
            map([
                ("id", line(&r.runtime_id)),
                ("version", line(&r.runtime_version)),
            ]),
        ),
        ("runtime_options", texts(&r.runtime_options)),
        (
            "display",
            map([
                ("mode", str(if r.wayland { "wayland" } else { "x11" })),
                ("hdr", Value::Bool(r.hdr)),
                ("monitor", opt(r.monitor.as_deref().map(line))),
            ]),
        ),
        (
            "galaxy",
            map([
                ("setting", str(setting)),
                ("state", str(state)),
                ("on", Value::Bool(r.galaxy_on)),
            ]),
        ),
        ("wrapper", texts(&r.wrapper)),
        ("args", texts(&r.args)),
    ])
}
