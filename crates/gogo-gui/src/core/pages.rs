//! The sources of one game that come from this machine alone: whoever is signed in and
//! with no network.

use std::sync::Arc;

use gogo_contract::Value;
use gogo_gui_model::ErrorView;

use super::engine::{Engine, Read, lock};
use super::local::{Compat, EnvVar, Local, Runner, Unread};
use super::values::{self, line, list, map, opt, str};

/// The sources read here, so that opening the game page reads them again: nothing tells
/// the app when the CLI changed them.
pub(super) const LOCAL_SOURCES: &[&str] = &["game.runner", "game.env", "game.compat"];

impl Engine {
    /// `read` of what Linux would run `id` with, built or not. A Mac, and a Mac
    /// build, have none of it.
    async fn of_linux<T: Send + Default + 'static>(
        &self,
        source: &'static str,
        id: u64,
        read: impl FnOnce(&dyn Local) -> Result<T, Unread> + Send + 'static,
    ) -> Result<T, Vec<ErrorView>> {
        let installed = match self.installed().await {
            Ok(installed) => installed,
            Err(e) => return Err(self.unread(source, id, &e.to_string())),
        };
        if !cfg!(target_os = "linux") || installed.get(&id).is_some_and(|b| !b.linux) {
            return Ok(T::default());
        }
        self.read_off(source, id, read).await
    }

    async fn read_off<T: Send + 'static>(
        &self,
        source: &'static str,
        id: u64,
        read: impl FnOnce(&dyn Local) -> Result<T, Unread> + Send + 'static,
    ) -> Result<T, Vec<ErrorView>> {
        let local: Arc<dyn Local> = self.local();
        match tokio::task::spawn_blocking(move || read(local.as_ref()))
            .await
            .unwrap_or(Err(Unread))
        {
            Ok(read) => {
                lock(&self.unread).remove(&(id, source));
                Ok(read)
            }
            Err(e) => Err(self.unread(source, id, &e.to_string())),
        }
    }

    /// What to say about `source` of the game `id` not reading: one screen a game, however
    /// many of its sources fail and however often the page is opened.
    fn unread(&self, source: &'static str, id: u64, message: &str) -> Vec<ErrorView> {
        tracing::warn!("{source}: {message}");
        let mut unread = lock(&self.unread);
        let said = unread.iter().any(|&(game, _)| game == id);
        unread.insert((id, source));
        if said {
            return Vec::new();
        }
        vec![ErrorView::new(
            "Error",
            "The game could not be read",
            message,
            "",
            "1",
        )]
    }

    pub(super) async fn env(&self, id: u64) -> Read {
        let name = "game.env";
        match self.of_linux(name, id, move |local| local.env(id)).await {
            Ok(vars) => (list(vars.iter().map(env_value)), Vec::new()),
            Err(errors) => (values::nothing(name), errors),
        }
    }

    pub(super) async fn compat(&self, id: u64) -> Read {
        let name = "game.compat";
        match self.of_linux(name, id, move |local| local.compat(id)).await {
            Ok(Some(compat)) => (compat_value(&compat), Vec::new()),
            Ok(None) => (values::nothing(name), Vec::new()),
            Err(errors) => (values::nothing(name), errors),
        }
    }

    /// `read` of the built Linux game `id`, off the runtime's workers. Any other game
    /// gets the source's neutral value, and no error.
    async fn of_built<T: Send + 'static>(
        &self,
        source: &'static str,
        id: u64,
        read: impl FnOnce(&dyn Local) -> Result<Option<T>, Unread> + Send + 'static,
    ) -> Result<Option<T>, Vec<ErrorView>> {
        let installed = match self.installed().await {
            Ok(installed) => installed,
            Err(e) => return Err(self.unread(source, id, &e.to_string())),
        };
        if !installed.get(&id).is_some_and(|b| b.linux) {
            return Ok(None);
        }
        self.read_off(source, id, read).await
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
            Err(errors) => (values::nothing(name), errors),
        }
    }
}

fn texts(items: &[String]) -> Value {
    list(items.iter().map(|s| line(s)))
}

fn env_value(var: &EnvVar) -> Value {
    map([
        ("name", line(&var.name)),
        ("value", var.value.as_deref().map_or(Value::Masked, line)),
        ("source", str(var.source)),
        ("beats", list(var.beats.iter().map(|&s| str(s)))),
        ("locked", Value::Bool(var.locked)),
    ])
}

fn compat_value(compat: &Compat) -> Value {
    let items = compat.items.iter().map(|(key, value, source)| {
        map([
            ("key", line(key)),
            ("value", line(value)),
            ("source", str(*source)),
        ])
    });
    map([
        ("items", list(items)),
        ("protonfix", opt(compat.protonfix.as_deref().map(line))),
        ("checked_at", Value::Num(now())),
    ])
}

/// Unix seconds.
pub(super) fn now() -> f64 {
    jiff::Timestamp::now().as_second() as f64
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
