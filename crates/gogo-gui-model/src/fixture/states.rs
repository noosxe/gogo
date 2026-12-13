//! The states of the fictional data that [`Fixture::new`] never shows: nothing in the
//! lists, nobody signed in, sources that never arrive or fail, and text far longer than
//! the fixture's own.

use gogo_contract::Value;

use super::{Fixture, list, map, num, text};

/// One state of the fictional window, picked by the app's `--fixture-state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureState {
    /// The library, queue, updates and saves are all empty.
    Empty,
    /// Nobody is signed in: the sign-in page, over an empty library.
    SignedOut,
    /// No source the backend feeds ever arrives.
    Loading,
    /// The sources fail: what failed is empty, and the error is said.
    Error,
    /// Long titles and values, many rows, and the failed download near the top.
    Long,
}

/// Every state, in the order the app lists them.
pub const STATES: [FixtureState; 5] = [
    FixtureState::Empty,
    FixtureState::SignedOut,
    FixtureState::Loading,
    FixtureState::Error,
    FixtureState::Long,
];

/// How many games the [`Long`](FixtureState::Long) library has unless told otherwise.
pub const LONG_GAMES: usize = 60;

/// How many jobs the [`Long`](FixtureState::Long) queue has.
const LONG_JOBS: usize = 20;

/// What the [`Long`](FixtureState::Long) state adds to every text it lengthens, so that
/// each is at least 60 characters.
const LONGER: &str =
    " - an unusually long fictional text that keeps going well past any column width";

/// The fields whose text the [`Long`](FixtureState::Long) state lengthens.
const LONG_FIELDS: &[&str] = &[
    "title",
    "message",
    "hint",
    "username",
    "from",
    "to",
    "display_path",
];

impl FixtureState {
    /// The state's name, as `--fixture-state` takes it.
    pub fn name(self) -> &'static str {
        match self {
            FixtureState::Empty => "empty",
            FixtureState::SignedOut => "signed-out",
            FixtureState::Loading => "loading",
            FixtureState::Error => "error",
            FixtureState::Long => "long",
        }
    }

    /// The state named `name`.
    pub fn named(name: &str) -> Option<Self> {
        STATES.into_iter().find(|s| s.name() == name)
    }

    /// The route the window opens on in this state.
    pub fn route(self) -> &'static str {
        match self {
            FixtureState::SignedOut => "sign-in",
            _ => "library",
        }
    }

    /// The data of this state, on its [`route`](Self::route). `games` sizes the
    /// [`Long`](FixtureState::Long) library and is not read by the other states.
    ///
    /// Under [`Loading`](FixtureState::Loading) and [`Error`](FixtureState::Error) it is
    /// what the screen holds before or after its sources fail: empty lists. Under
    /// [`Error`](FixtureState::Error), `library.stats` also says the library's read failed.
    pub fn fixture(self, games: Option<usize>) -> Fixture {
        let mut f = match self {
            FixtureState::Empty | FixtureState::Loading | FixtureState::Error => {
                Fixture::new().emptied_lists()
            }
            FixtureState::SignedOut => Fixture::new().emptied_lists().signed_out(),
            FixtureState::Long => Fixture::new().long(games.unwrap_or(LONG_GAMES)),
        };
        if self == FixtureState::Error {
            f.set_field(
                "library.stats",
                "error",
                text("The library could not be read"),
            );
        }
        f.set_route(self.route(), None);
        f
    }
}

impl Fixture {
    /// The library, queue, updates, installed games, checks and every game's saves
    /// empty, no runtime or renderer used by a game, and the counts that sum them zero.
    /// The account and the settings stay.
    pub fn emptied_lists(mut self) -> Self {
        for name in ["library", "queue", "updates", "apps", "doctor.all"] {
            self.set_var(name, list(Vec::new()));
        }
        for name in ["runtimes", "renderers"] {
            if let Some(Value::List(entries)) = self.vars.get_mut(name) {
                for entry in entries {
                    if let Value::Map(m) = entry {
                        m.insert("used_by".to_owned(), list(Vec::new()));
                    }
                }
            }
        }
        for field in ["count", "installed", "disk_bytes", "updates"] {
            self.set_field("library.stats", field, num(0.0));
        }
        for field in ["active", "queued", "unfinished"] {
            self.set_field("queue.summary", field, num(0.0));
        }
        // Nothing runs, so nothing measures a rate.
        self.set_field("queue.summary", "rate", Value::Null);
        self.set_field("queue.summary", "current", Value::Null);
        for ((name, _), saves) in &mut self.calls {
            if name != "game.saves" {
                continue;
            }
            if let Value::Map(m) = saves {
                m.insert("state".to_owned(), text("in_sync"));
                m.insert("last_sync".to_owned(), Value::Null);
                m.insert("files".to_owned(), list(Vec::new()));
                m.insert(
                    "counts".to_owned(),
                    map(["pull", "push", "delete", "conflict"]
                        .into_iter()
                        .map(|k| (k, num(0.0)))
                        .collect()),
                );
            }
        }
        self
    }

    /// Nobody signed in.
    pub fn signed_out(mut self) -> Self {
        self.set_field("account", "signed_in", Value::Bool(false));
        self.set_field("account", "username", Value::Null);
        self
    }

    /// A library of `games` games, a queue of many jobs with the failed one second, and
    /// every title, message, hint, user name, update version (`from`, `to`) and save path
    /// at least 60
    /// characters long.
    pub fn long(self, games: usize) -> Self {
        let mut f = self.with_library(games);
        if let Some(Value::List(jobs)) = f.vars.get("queue").cloned() {
            let jobs = long_queue(jobs);
            let queued = jobs
                .iter()
                .filter(|j| field(j, "state") == Some("queued"))
                .count();
            f.set_field("queue.summary", "queued", num(queued as f64));
            let unfinished = jobs
                .iter()
                .filter(|j| matches!(field(j, "state"), Some("running" | "queued" | "paused")))
                .count();
            f.set_field("queue.summary", "unfinished", num(unfinished as f64));
            f.set_var("queue", list(jobs));
        }
        for value in f.vars.values_mut().chain(f.calls.values_mut()) {
            lengthen(value);
        }
        f
    }
}

/// The running job, then the failed one, then queued copies up to [`LONG_JOBS`].
fn long_queue(mut jobs: Vec<Value>) -> Vec<Value> {
    let failed = jobs
        .iter()
        .position(|j| field(j, "state") == Some("failed"))
        .map(|i| jobs.remove(i));
    let queued = jobs
        .iter()
        .find(|j| field(j, "state") == Some("queued"))
        .cloned();
    if let Some(failed) = failed {
        jobs.insert(jobs.len().min(1), failed);
    }
    if let Some(Value::Map(queued)) = queued {
        for i in jobs.len()..LONG_JOBS {
            let mut job = queued.clone();
            job.insert("id".to_owned(), Value::str(format!("long-{i}")));
            jobs.push(Value::Map(job));
        }
    }
    jobs
}

fn field<'a>(v: &'a Value, name: &str) -> Option<&'a str> {
    match v {
        Value::Map(m) => match m.get(name)? {
            Value::Str(s) => Some(s),
            _ => None,
        },
        _ => None,
    }
}

/// Lengthen every text in [`LONG_FIELDS`], at any depth.
fn lengthen(value: &mut Value) {
    match value {
        Value::Map(m) => {
            for (k, v) in m.iter_mut() {
                match v {
                    Value::Str(s) if LONG_FIELDS.contains(&k.as_str()) => {
                        *v = Value::str(format!("{s}{LONGER}"));
                    }
                    _ => lengthen(v),
                }
            }
        }
        Value::List(items) => items.iter_mut().for_each(lengthen),
        _ => {}
    }
}
