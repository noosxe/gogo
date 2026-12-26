//! The sources of one game that come from this machine alone: whoever is signed in and
//! with no network.

use std::sync::Arc;

use gogo_contract::Value;
use gogo_gui_model::ErrorView;

use super::engine::{Engine, Read, lock};
use super::local::{Compat, EnvVar, Exe, Local, Runner, Saves, Snapshots, Unread};
use super::values::{self, line, list, map, num, opt, str};

/// The sources read here, so that opening the game page reads them again: nothing tells
/// the app when the CLI changed them.
pub(super) const LOCAL_SOURCES: &[&str] = &[
    "game.runner",
    "game.env",
    "game.compat",
    "game.snapshots",
    "game.exes",
    "game.doctor",
    "game.saves",
];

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
        tracing::warn!("{source}: {}", super::errors::log_line(message));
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
        let read = move |local: &dyn Local, linux| local.env(id, linux);
        match self.of_linux_or_app(name, id, read).await {
            Ok(Some(vars)) => (list(vars.iter().map(env_value)), Vec::new()),
            Ok(None) => (values::nothing(name), Vec::new()),
            Err(errors) => (values::nothing(name), errors),
        }
    }

    pub(super) async fn compat(&self, id: u64) -> Read {
        let name = "game.compat";
        let read = move |local: &dyn Local, linux| local.compat(id, linux);
        match self.of_linux_or_app(name, id, read).await {
            Ok(Some(compat)) => (compat_value(&compat), Vec::new()),
            Ok(None) => (values::nothing(name), Vec::new()),
            Err(errors) => (values::nothing(name), errors),
        }
    }

    /// `read` of the game `id`, built or not, on Linux; elsewhere of a Mac app only. It is
    /// told whether it is on Linux.
    async fn of_linux_or_app<T: Send + 'static>(
        &self,
        source: &'static str,
        id: u64,
        read: impl FnOnce(&dyn Local, bool) -> Result<Option<T>, Unread> + Send + 'static,
    ) -> Result<Option<T>, Vec<ErrorView>> {
        if cfg!(target_os = "linux") {
            return self
                .of_linux(source, id, move |local| read(local, true))
                .await;
        }
        let of_app = move |local: &dyn Local, linux| match linux {
            true => Ok(None),
            false => read(local, false),
        };
        self.of_either(source, id, of_app).await
    }

    /// `read` of the built Linux game `id`, off the runtime's workers. Any other game
    /// gets the source's neutral value, and no error.
    async fn of_built<T: Send + 'static>(
        &self,
        source: &'static str,
        id: u64,
        read: impl FnOnce(&dyn Local) -> Result<Option<T>, Unread> + Send + 'static,
    ) -> Result<Option<T>, Vec<ErrorView>> {
        let linux_only = move |local: &dyn Local, linux| if linux { read(local) } else { Ok(None) };
        self.of_either(source, id, linux_only).await
    }

    /// As [`Self::of_built`], and on a Mac of a game built as a Mac app too: `read` is
    /// told whether it is the Linux one.
    async fn of_either<T: Send + 'static>(
        &self,
        source: &'static str,
        id: u64,
        read: impl FnOnce(&dyn Local, bool) -> Result<Option<T>, Unread> + Send + 'static,
    ) -> Result<Option<T>, Vec<ErrorView>> {
        let installed = match self.installed().await {
            Ok(installed) => installed,
            Err(e) => return Err(self.unread(source, id, &e.to_string())),
        };
        let Some(linux) = installed
            .get(&id)
            .filter(|b| b.checkable())
            .map(|b| b.linux)
        else {
            return Ok(None);
        };
        self.read_off(source, id, move |local| read(local, linux))
            .await
    }

    pub(super) async fn snapshots(&self, id: u64) -> Read {
        let name = "game.snapshots";
        match self
            .of_built(name, id, move |local| local.snapshots(id))
            .await
        {
            Ok(Some(snapshots)) => (snapshots_value(&snapshots), Vec::new()),
            Ok(None) => (values::nothing(name), Vec::new()),
            Err(errors) => (values::nothing(name), errors),
        }
    }

    pub(super) async fn exes(&self, id: u64) -> Read {
        let name = "game.exes";
        match self.of_built(name, id, move |local| local.exes(id)).await {
            Ok(Some(exes)) => (list(exes.iter().map(exe_value)), Vec::new()),
            Ok(None) => (values::nothing(name), Vec::new()),
            Err(errors) => (values::nothing(name), errors),
        }
    }

    pub(super) async fn saves(&self, id: u64) -> Read {
        let name = "game.saves";
        let read = move |local: &dyn Local, linux| local.saves(id, linux);
        match self.of_either(name, id, read).await {
            // What a check of this session found, else what this machine knows.
            Ok(Some(saves)) => {
                let checked = self.checked_saves(id, saves.last_sync);
                let value = checked.unwrap_or_else(|| saves_value(&saves));
                (self.with_gate(value), Vec::new())
            }
            Ok(None) => (self.with_gate(values::nothing(name)), Vec::new()),
            Err(errors) => (self.with_gate(values::nothing(name)), errors),
        }
    }

    /// A `game.saves` value with whether cloud writes are on (#634).
    fn with_gate(&self, mut value: Value) -> Value {
        if let Value::Map(fields) = &mut value {
            let writes = self.cloud().writes();
            fields.insert("cloud_writes".to_string(), Value::Bool(writes));
        }
        value
    }

    pub(super) async fn runner(&self, id: u64) -> Read {
        let name = "game.runner";
        let read = move |local: &dyn Local, linux| local.runner(id, linux);
        match self.of_either(name, id, read).await {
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

fn snapshots_value(snapshots: &Snapshots) -> Value {
    let items = snapshots.items.iter().map(|s| {
        map([
            ("n", num(s.n)),
            ("date", Value::Num(s.date)),
            ("kind", str(s.kind)),
            ("label", line(&s.label)),
            ("build", line(&s.build)),
            ("dlc_count", num(s.dlc_count)),
            ("exclusive", opt(s.exclusive.map(num))),
            ("estimate", Value::Bool(s.estimate)),
        ])
    });
    map([
        ("auto", Value::Bool(snapshots.auto)),
        ("items", list(items)),
    ])
}

fn exe_value(exe: &Exe) -> Value {
    map([
        ("n", num(exe.n)),
        ("name", line(&exe.name)),
        ("category", line(&exe.category)),
        ("primary", Value::Bool(exe.primary)),
        ("launched", Value::Bool(exe.launched)),
        ("bits", num(exe.bits)),
    ])
}

/// Nothing has compared the saves with the cloud: no counts, no files, no check time.
fn saves_value(saves: &Saves) -> Value {
    let mut value = values::nothing("game.saves");
    if let Value::Map(fields) = &mut value {
        if saves.disabled {
            fields.insert("state".to_string(), str("disabled"));
        }
        fields.insert(
            "last_sync".to_string(),
            opt(saves.last_sync.map(Value::Num)),
        );
    }
    value
}

fn env_value(var: &EnvVar) -> Value {
    map([
        ("name", line(&var.name)),
        ("value", var.value.as_deref().map_or(Value::Masked, line)),
        ("source", str(var.source)),
        ("beats", list(var.beats.iter().map(|&s| str(s)))),
        ("locked", Value::Bool(var.locked)),
        ("own", Value::Bool(var.own)),
        ("stray", Value::Bool(var.stray)),
        ("stored", str(var.stored.clone())),
    ])
}

fn compat_value(compat: &Compat) -> Value {
    let items = compat.items.iter().map(|(key, value, source)| {
        map([
            ("key", line(key)),
            ("value", str(value.clone())),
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
        ("platform", str(r.platform)),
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
