//! The app model as a skin reads it (design 25 §3, §5): over [`CoreBackend`], or, in a
//! build with the `fixture` feature, over fictional data.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gogo_contract::{Gates, Value};
use gogo_gui_model::{
    Backend, Call, Effect, ErrorView, Failures, GuiFlag, InputEvent, Invocation, JobId, JobStatus,
    Jobs, Location, Modal, Model, Outcome, PlanReply, Press, Preview, PromptAnswer, PromptSpec,
    RevealReply, RevealWait, Run, Slot, SourceKey, Subscription, Ticket,
};
use gogo_skin::PlanView;
use gogo_skin::expr::{CallError, Scope};
use gogo_ui_scene::{Image, ImageKey, ImageStore, MemoryStore};

use crate::core::art::ArtStore;
use crate::core::{CoreBackend, SignIn};

#[cfg(feature = "fixture")]
use fictional::FixtureData;

/// Input numbers start above this: the fixture spends it to get to its game, and the
/// model takes nothing numbered at or below an input it has used.
pub(crate) const FIXTURE_EVENT: u64 = 1;

/// The engine the model runs on.
pub(crate) enum Engine {
    #[cfg(feature = "fixture")]
    Fixture(Box<gogo_gui_model::fake::FakeBackend>),
    Core(Box<CoreBackend>),
}

/// Calls the same method on whichever engine there is.
macro_rules! engine {
    ($self:ident, $e:ident => $call:expr) => {
        match $self {
            #[cfg(feature = "fixture")]
            Engine::Fixture($e) => $call,
            Engine::Core($e) => $call,
        }
    };
}

impl Backend for Engine {
    fn attach(&mut self, failures: Failures) {
        engine!(self, e => e.attach(failures))
    }

    fn subscribe(&mut self, key: &SourceKey, slot: Slot) -> Subscription {
        engine!(self, e => e.subscribe(key, slot))
    }

    fn opened(&mut self, route: &str) {
        engine!(self, e => e.opened(route))
    }

    fn gates(&self) -> Gates {
        engine!(self, e => e.gates())
    }

    fn restart_refused(&self) -> Option<ErrorView> {
        engine!(self, e => e.restart_refused())
    }

    fn rate_limit(&self) -> Option<u64> {
        engine!(self, e => e.rate_limit())
    }

    fn plan(&mut self, call: &Call, answer: Option<&PromptAnswer>, reply: PlanReply) {
        engine!(self, e => e.plan(call, answer, reply))
    }

    fn reveal(&mut self, id: &str, name: &str, reply: RevealReply) {
        engine!(self, e => e.reveal(id, name, reply))
    }

    fn offers_app_setting(&self, key: &str) -> bool {
        engine!(self, e => e.offers_app_setting(key))
    }

    fn set_app_setting(&mut self, key: &str, on: bool) -> Result<(), ErrorView> {
        engine!(self, e => e.set_app_setting(key, on))
    }

    fn prompt_for(&mut self, call: &Call) -> Result<PromptSpec, ErrorView> {
        engine!(self, e => e.prompt_for(call))
    }

    fn run(&mut self, run: Run, jobs: &mut Jobs<'_>) -> Result<(), ErrorView> {
        engine!(self, e => e.run(run, jobs))
    }
}

/// The model, and what the screen needs beside it.
pub(crate) struct Data {
    model: Model<Engine>,
    /// Over fictional data the queue is the fixture's: the model answers the queue from
    /// its own job table, which is empty without an engine.
    #[cfg(feature = "fixture")]
    fixture: Option<FixtureData>,
    watched: HashSet<SourceKey>,
    /// Counts the pumps that changed something: a frame built before the latest one is
    /// out of date.
    revision: u64,
    /// The model's [`preview_revision`](Model::preview_revision) the last pump ended at.
    previews_seen: u64,
    /// The revision the last [`scope`](Self::scope) read at.
    read: Cell<u64>,
    art: Option<ArtStore>,
    sign_in: Option<SignIn>,
    /// The app's row of the `settings` source: which skin is drawn.
    skin: Option<SkinSetting>,
    /// The window's on-or-off settings.
    flags: Vec<FlagSetting>,
    /// Whether the desktop asks for more contrast: what `app.high_contrast` says.
    high_contrast: bool,
    /// What `app.width` and `app.height` say, once a page was drawn.
    area: Option<(f64, f64)>,
    /// The window's `gui.mode`.
    mode: Option<ModeSetting>,
    /// The `settings` source with the window's rows in it.
    settings: Option<Value>,
    /// The `app` source with the window's settings and page size in it.
    app: Option<Value>,
}

/// `gui.mode` as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModeSetting {
    /// `system`, `dark` or `light`.
    pub(crate) value: &'static str,
    /// Whether the value is kept in a file.
    pub(crate) stored: bool,
}

impl ModeSetting {
    /// The row, as design 26 has the `settings` source.
    fn row(&self) -> Value {
        let choices = [crate::prefs::SYSTEM, "dark", "light"];
        record([
            ("key", Value::str("gui.mode")),
            ("type", Value::str("text")),
            ("value", Value::str(self.value)),
            ("default", Value::str(crate::prefs::SYSTEM)),
            (
                "source",
                Value::str(if self.stored { "file" } else { "default" }),
            ),
            ("description", Value::str("Dark, light, or as the desktop")),
            (
                "choices",
                Value::List(choices.into_iter().map(Value::str).collect()),
            ),
            ("restart", Value::Bool(false)),
        ])
    }
}

/// One of the window's on-or-off settings as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlagSetting {
    pub(crate) flag: GuiFlag,
    pub(crate) on: bool,
    /// Whether the value is kept in a file.
    pub(crate) stored: bool,
}

impl FlagSetting {
    /// The field of the `app` source that says the same.
    fn field(&self) -> &'static str {
        match self.flag {
            GuiFlag::BigScreen => "big_screen",
            GuiFlag::ReducedMotion => "reduced_motion",
        }
    }

    /// The row, as design 26 has the `settings` source.
    fn row(&self) -> Value {
        let about = match self.flag {
            GuiFlag::BigScreen => "Larger layout for a distant screen",
            GuiFlag::ReducedMotion => "Reduce motion",
        };
        record([
            ("key", Value::str(self.flag.key())),
            ("type", Value::str("bool")),
            ("value", Value::Bool(self.on)),
            ("default", Value::Bool(false)),
            (
                "source",
                Value::str(if self.stored { "file" } else { "default" }),
            ),
            ("description", Value::str(about)),
            ("choices", Value::Null),
            ("restart", Value::Bool(false)),
        ])
    }
}

fn record<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Map(fields.map(|(k, v)| (k.to_owned(), v)).into())
}

/// The `gui.skin` setting as the window has it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SkinSetting {
    /// The skin on screen.
    pub(crate) value: String,
    /// The skins there are to choose.
    pub(crate) choices: Vec<String>,
    /// Whether the choice is kept in a file.
    pub(crate) stored: bool,
    /// Whether there is a skin folder to import into.
    pub(crate) importable: bool,
}

impl SkinSetting {
    /// The row, as design 26 has the `settings` source.
    fn row(&self) -> Value {
        let text = |s: &str| Value::str(s);
        record([
            ("key", text("gui.skin")),
            ("type", text("text")),
            ("value", text(&self.value)),
            ("default", text(crate::skins::DEFAULT)),
            ("source", text(if self.stored { "file" } else { "default" })),
            ("description", text("The skin the app draws with")),
            (
                "choices",
                Value::List(self.choices.iter().map(|c| text(c)).collect()),
            ),
            ("restart", Value::Bool(false)),
        ])
    }
}

/// `rows` of the `settings` source with `row`, whose key is `key`, in place of any other
/// of that key, else added at `new`.
fn with_row(rows: &mut Vec<Value>, key: &str, row: Value, new: usize) {
    let key = Value::str(key);
    let at = rows
        .iter()
        .position(|row| matches!(row, Value::Map(m) if m.get("key") == Some(&key)));
    match at {
        Some(at) => rows[at] = row,
        None => rows.insert(new.min(rows.len()), row),
    }
}

impl Data {
    /// Real data. `wake` is the model's (design 25 §3).
    pub(crate) fn core(
        backend: CoreBackend,
        art: Option<ArtStore>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Data {
        let sign_in = Some(backend.sign_in());
        Data {
            sign_in,
            model: Model::new(Engine::Core(Box::new(backend)), wake),
            #[cfg(feature = "fixture")]
            fixture: None,
            watched: HashSet::new(),
            revision: 0,
            previews_seen: 0,
            read: Cell::default(),
            art,
            skin: None,
            flags: Vec::new(),
            high_contrast: false,
            area: None,
            mode: None,
            settings: None,
            app: None,
        }
    }

    /// What one bind reads from.
    pub(crate) fn scope(&self) -> ModelScope<'_> {
        self.read.set(self.revision);
        ModelScope {
            data: self,
            asked: RefCell::default(),
        }
    }

    /// Watches the sources of `asked` that are not watched yet and takes what they have.
    /// Returns whether there were any.
    pub(crate) fn watch(&mut self, asked: Vec<SourceKey>) -> bool {
        let mut new = false;
        for key in asked {
            if self.watched.insert(key.clone()) {
                self.model.watch(&key);
                new = true;
            }
        }
        if new {
            self.take();
        }
        new
    }

    /// Takes what arrived. Whether it changed anything shows in
    /// [`revision`](Self::revision).
    pub(crate) fn pump(&mut self) {
        self.take();
        if self.art.as_ref().is_some_and(ArtStore::take_arrived) {
            self.revision += 1;
        }
    }

    /// Every pump of the model goes through here, so that no change is taken without
    /// being counted, whoever asked for it.
    fn take(&mut self) {
        let changed = self.model.pump();
        // A plan was computed from data: when that changes, so may the plan. What only
        // moves the page or the queue can't.
        if changed.iter().any(|k| !is_own(k.name())) {
            self.model.clear_previews();
        }
        // A card the user cancelled comes back with the page.
        if changed.iter().any(|k| k.name() == "route") {
            self.model.drop_dismissed();
        }
        let previews = self.model.preview_revision();
        if !changed.is_empty() || previews != self.previews_seen {
            self.revision += 1;
        }
        self.previews_seen = previews;
        self.merge_settings();
    }

    /// Puts what the window keeps itself into the sources that show it.
    fn merge_settings(&mut self) {
        let value = |name| {
            let key = SourceKey::new(name, &[])?;
            self.model.value(&key)
        };
        let offered = self.skin.is_some() || self.mode.is_some() || !self.flags.is_empty();
        let settings = value("settings").filter(|_| offered).map(|rows| {
            let mut rows = match rows {
                Value::List(rows) => rows.clone(),
                _ => Vec::new(),
            };
            if let Some(skin) = &self.skin {
                with_row(&mut rows, "gui.skin", skin.row(), 0);
            }
            if let Some(mode) = &self.mode {
                with_row(&mut rows, "gui.mode", mode.row(), 1);
            }
            for flag in &self.flags {
                with_row(&mut rows, flag.flag.key(), flag.row(), usize::MAX);
            }
            Value::List(rows)
        });
        let ours = !self.flags.is_empty() || self.high_contrast;
        let app = match value("app") {
            Some(Value::Map(fields)) if ours || self.area.is_some() => {
                let mut fields = fields.clone();
                if ours {
                    fields.insert("high_contrast".to_owned(), Value::Bool(self.high_contrast));
                }
                for flag in &self.flags {
                    fields.insert(flag.field().to_owned(), Value::Bool(flag.on));
                }
                if let Some((width, height)) = self.area {
                    fields.insert("width".to_owned(), Value::Num(width));
                    fields.insert("height".to_owned(), Value::Num(height));
                }
                Some(Value::Map(fields))
            }
            _ => None,
        };
        (self.settings, self.app) = (settings, app);
    }

    /// Says which skin is drawn and which there are, for the `settings` source.
    pub(crate) fn offer_skin(&mut self, skin: SkinSetting) {
        if self.skin.as_ref() != Some(&skin) {
            self.skin = Some(skin);
            self.revision += 1;
            self.merge_settings();
        }
    }

    /// Says what size the page about to be bound is laid out in, in logical px, for
    /// `app.width` and `app.height`. It is no change of data: the caller is drawing.
    pub(crate) fn offer_area(&mut self, width: f32, height: f32) {
        let area = Some(gogo_gui_model::page_area(width, height));
        if self.area != area {
            self.area = area;
            self.merge_settings();
        }
    }

    /// Says whether the desktop asks for more contrast, for the `app` source. Nothing
    /// changes when it is what was said before.
    pub(crate) fn offer_high_contrast(&mut self, more: bool) {
        if self.high_contrast != more {
            self.high_contrast = more;
            self.revision += 1;
            self.merge_settings();
        }
    }

    /// Says what the window's on-or-off settings are, for the `settings` and `app`
    /// sources. Nothing changes when they are what was said before.
    pub(crate) fn offer_flags(&mut self, flags: Vec<FlagSetting>) {
        if self.flags != flags {
            self.flags = flags;
            self.revision += 1;
            self.merge_settings();
        }
    }

    /// Says what `gui.mode` is, for the `settings` source.
    pub(crate) fn offer_mode(&mut self, mode: ModeSetting) {
        if self.mode != Some(mode) {
            self.mode = Some(mode);
            self.revision += 1;
            self.merge_settings();
        }
    }

    /// What `gui.mode` the window said it has.
    pub(crate) fn mode(&self) -> Option<&'static str> {
        self.mode.map(|m| m.value)
    }

    /// Whether the window can import a skin.
    pub(crate) fn imports_skins(&self) -> bool {
        self.skin.as_ref().is_some_and(|s| s.importable)
    }

    /// The skin the window said it draws.
    pub(crate) fn skin(&self) -> Option<&str> {
        self.skin.as_ref().map(|s| s.value.as_str())
    }

    /// Moves on whenever a source's value or a picture changed.
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// The revision as of the last [`scope`](Self::scope): what a bind has seen.
    pub(crate) fn read_at(&self) -> u64 {
        self.read.get()
    }

    /// Whether a source with no value is still on its way. Over fictional data every
    /// value there will ever be is there at once.
    pub(crate) fn arrives_later(&self) -> bool {
        #[cfg(feature = "fixture")]
        if let Some(fixture) = &self.fixture {
            return fixture.held;
        }
        true
    }

    /// The route on screen.
    pub(crate) fn location(&self) -> &Location {
        self.model.location()
    }

    /// The `account` source as it stands, once it was read.
    pub(crate) fn account(&self) -> Option<Value> {
        let key = SourceKey::new("account", &[])?;
        self.model.value(&key).cloned()
    }

    /// How many times `game.env` of the game `id` has been read.
    pub(crate) fn env_reads(&self, id: &str) -> u64 {
        SourceKey::new("game.env", &[id]).map_or(0, |key| self.model.generation(&key))
    }

    /// `env.reveal`, which only the app's env widget asks.
    pub(crate) fn reveal(&mut self, id: &str, name: &str, event: InputEvent) -> Option<RevealWait> {
        let wait = self.model.reveal(id, name, event);
        self.take();
        wait
    }

    /// `settings.set_app`, which only the app's setting switch asks.
    pub(crate) fn set_app_setting(&mut self, key: &str, on: bool, event: InputEvent) -> bool {
        let asked = self.model.set_app_setting(key, on, event);
        self.take();
        asked
    }

    /// An action a control invoked.
    pub(crate) fn invoke(&mut self, invocation: &Invocation, event: InputEvent) -> Outcome {
        // An `Invocation` must never be built from a skin- or data-supplied action name:
        // an app-only action comes only from the app's own control: the loader refuses a
        // skin that names one, and the model takes only the few the app has controls for.
        let outcome = if invocation.spec.binding == gogo_contract::actions::Binding::AppOnly {
            self.model.invoke_app(invocation, event)
        } else {
            self.model.invoke(invocation, event)
        };
        // What the model answers itself (the route on screen, the jobs) is only current
        // after a pump, and the next bind must not wait for the wake.
        self.take();
        outcome
    }

    /// Plans `invocation` for an inline card, or finds the plan it already has. The ticket
    /// of the preview, and its plan once ready.
    pub(crate) fn preview(
        &mut self,
        invocation: &Invocation,
    ) -> Option<(Ticket, Option<PlanView>)> {
        let ticket = self.model.preview(invocation).ok()?;
        let view = match self.model.preview_state(ticket) {
            Some(Preview::Ready { plan, tier }) => Some(crate::dialog::plan_view(plan, tier)),
            _ => None,
        };
        Some((ticket, view))
    }

    /// What a source holds now.
    #[cfg(test)]
    pub(crate) fn value_of(&self, key: &SourceKey) -> Option<Value> {
        self.model.value(key).cloned()
    }

    /// The screen the safety flow wants up.
    pub(crate) fn modal(&self) -> Option<Modal<'_>> {
        self.model.modal()
    }

    /// [`Model::refuse_close`](gogo_gui_model::Model::refuse_close).
    pub(crate) fn refuse_close(&mut self) -> bool {
        self.model.refuse_close()
    }

    pub(crate) fn modal_ticket(&self) -> Option<Ticket> {
        self.model.modal().map(|m| m.ticket())
    }

    /// The screen with `ticket` is on the display.
    pub(crate) fn presented(&mut self, ticket: Ticket, latest: InputEvent, at: Duration) {
        self.model.presented(ticket, latest, at);
    }

    /// The screen with `ticket` changed on the display.
    pub(crate) fn disarm(&mut self, ticket: Ticket) {
        self.model.disarm(ticket);
    }

    // What the app's own widgets answer. Each pumps, so that what comes next (a new
    // screen, a job) is there for the next frame.

    fn pumped<T>(&mut self, did: impl FnOnce(&mut Model<Engine>) -> T) -> T {
        let outcome = did(&mut self.model);
        self.take();
        outcome
    }

    /// The plan card's confirm.
    pub(crate) fn confirm(&mut self, ticket: Ticket, press: Press) -> Outcome {
        self.pumped(|m| m.confirm(ticket, press))
    }

    /// Enter with nothing focused.
    pub(crate) fn enter(&mut self, press: Press) -> Outcome {
        self.pumped(|m| m.enter(press))
    }

    pub(crate) fn type_name(&mut self, ticket: Ticket, typed: &str, press: Press) -> Outcome {
        self.pumped(|m| m.type_name(ticket, typed, press))
    }

    pub(crate) fn hold_start(&mut self, ticket: Ticket, press: Press) -> Outcome {
        self.pumped(|m| m.hold_start(ticket, press))
    }

    pub(crate) fn hold_stop(&mut self, ticket: Ticket) {
        self.pumped(|m| m.hold_stop(ticket));
    }

    /// Call while a hold is down.
    pub(crate) fn tick(&mut self, now: Duration) {
        self.pumped(|m| m.tick(now));
    }

    /// Answer the question on screen.
    pub(crate) fn answer(&mut self, ticket: Ticket, answer: PromptAnswer, press: Press) -> Outcome {
        self.pumped(|m| m.answer(ticket, answer, press))
    }

    /// [`Model::folder_chosen`](gogo_gui_model::Model::folder_chosen).
    pub(crate) fn folder_chosen(&mut self, ticket: Ticket, path: String) -> Outcome {
        self.pumped(|m| m.folder_chosen(ticket, path))
    }

    /// A question of the app's own.
    pub(crate) fn ask(&mut self, spec: PromptSpec) -> Option<Ticket> {
        self.pumped(|m| m.ask(spec))
    }

    pub(crate) fn cancel(&mut self, ticket: Ticket) {
        self.model.cancel(ticket);
        self.take();
    }

    pub(crate) fn signing_in(&self) -> bool {
        self.sign_in.as_ref().is_some_and(SignIn::running)
    }

    /// "Open the page again". What the sign-in dialog says now; `None` on fictional
    /// data, where there is no page to open.
    pub(crate) fn open_sign_in_page(&self) -> Option<String> {
        self.sign_in.as_ref().map(SignIn::open_page)
    }

    /// Where a failure with no call waiting for it is reported.
    pub(crate) fn failures(&self) -> Failures {
        self.model.failures()
    }

    /// The fake, to script it.
    #[cfg(test)]
    pub(crate) fn backend_mut(&mut self) -> &mut gogo_gui_model::fake::FakeBackend {
        match self.model.backend_mut() {
            Engine::Fixture(fake) => fake,
            Engine::Core(_) => panic!("not on fictional data"),
        }
    }

    /// The fake, to see what ran.
    #[cfg(test)]
    pub(crate) fn backend(&self) -> &gogo_gui_model::fake::FakeBackend {
        match self.model.backend() {
            Engine::Fixture(fake) => fake,
            Engine::Core(_) => panic!("not on fictional data"),
        }
    }

    /// The job `id`, while the table has it.
    pub(crate) fn job(&self, id: &JobId) -> Option<&JobStatus> {
        self.model.jobs().status(id)
    }

    /// What the app has to do since the last call.
    pub(crate) fn take_effects(&mut self) -> Vec<Effect> {
        self.model.take_effects()
    }

    /// The pictures for the handles the data names.
    pub(crate) fn images(&self) -> Images {
        match &self.art {
            Some(art) => Images::Art(art.clone()),
            None => Images::Other,
        }
    }

    fn queue(&self, name: &str) -> Option<&Value> {
        #[cfg(feature = "fixture")]
        if let Some(fixture) = &self.fixture {
            return fixture.queue_var(name);
        }
        let _ = name;
        None
    }

    fn is_fixture_queue(&self, name: &str) -> bool {
        #[cfg(feature = "fixture")]
        if self.fixture.is_some() {
            return is_queue(name);
        }
        let _ = name;
        false
    }
}

/// The sources the model answers from the job table.
/// Sources the model keeps itself, which no plan is computed from.
fn is_own(name: &str) -> bool {
    is_queue(name) || matches!(name, "route" | "ui" | "job.log")
}

fn is_queue(name: &str) -> bool {
    matches!(name, "queue" | "queue.summary" | "job")
}

/// [`Data`] as the skin's expressions see it. It remembers what it was asked for and does
/// not have, so that those sources can be watched.
pub(crate) struct ModelScope<'a> {
    data: &'a Data,
    asked: RefCell<Vec<SourceKey>>,
}

impl ModelScope<'_> {
    pub(crate) fn asked(self) -> Vec<SourceKey> {
        self.asked.into_inner()
    }

    fn ask(&self, key: SourceKey) {
        // The model answers these itself: they are never on the way.
        if !is_queue(key.name()) && key.name() != "route" {
            self.asked.borrow_mut().push(key);
        }
    }
}

impl Scope for ModelScope<'_> {
    fn var(&self, name: &str) -> Option<&Value> {
        if self.data.is_fixture_queue(name) {
            return self.data.queue(name);
        }
        let key = SourceKey::new(name, &[])?;
        let value = self.data.model.value(&key);
        if value.is_none() {
            self.ask(key);
        }
        let merged = match name {
            "settings" => self.data.settings.as_ref(),
            "app" => self.data.app.as_ref(),
            _ => None,
        };
        merged.or(value)
    }

    fn param(&self, name: &str) -> Option<&Value> {
        self.data.model.location().params.get(name)
    }

    fn token(&self, _name: &str) -> Option<&Value> {
        None
    }

    fn call(&self, name: &str, args: &[&Value]) -> Option<Result<Value, CallError>> {
        let args: Vec<String> = args.iter().map(|a| a.display()).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        #[cfg(feature = "fixture")]
        if self.data.is_fixture_queue(name)
            && let Some(fixture) = &self.data.fixture
        {
            return Some(fixture.queue_call(name, args.first()?));
        }
        let key = SourceKey::new(name, &args)?;
        Some(match self.data.model.value(&key) {
            Some(value) => Ok(value.clone()),
            None => {
                self.ask(key);
                Err(CallError::NotFound)
            }
        })
    }

    fn now(&self) -> f64 {
        #[cfg(feature = "fixture")]
        if self.data.fixture.is_some() {
            return gogo_gui_model::fixture::NOW;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64())
    }
}

/// The pictures of the data: the covers over real data, and procedural art for the
/// fixture's handles. A skin's own asset files are not decoded yet.
pub(crate) enum Images {
    Art(ArtStore),
    Other,
}

impl ImageStore for Images {
    fn get(&self, key: &ImageKey) -> Option<Image> {
        match (self, key) {
            (Images::Art(art), _) => art.get(key),
            #[cfg(feature = "fixture")]
            (Images::Other, ImageKey::Handle(name)) => fictional::picture(name),
            (Images::Other, ImageKey::Noise { .. }) => MemoryStore::new().get(key),
            _ => None,
        }
    }
}

#[cfg(feature = "fixture")]
mod fictional {
    use std::collections::HashMap;

    use gogo_contract::actions;
    use gogo_gui_model::Retry;
    use gogo_gui_model::fake::FakeBackend;
    use gogo_gui_model::fixture::{self, Fixture, FixtureState, GAME_ID};

    use super::*;
    use crate::core::{Class, of_class};

    /// The model could not be put on the fixture's game.
    #[derive(Debug, thiserror::Error)]
    #[error("the fixture data could not be set up: {0}")]
    pub(crate) struct DataError(String);

    pub(crate) struct FixtureData {
        queue: Fixture,
        /// The backend's sources never arrive: the screen waits for them.
        pub(super) held: bool,
    }

    impl FixtureData {
        pub(super) fn queue_var(&self, name: &str) -> Option<&Value> {
            self.queue.var(name)
        }

        pub(super) fn queue_call(&self, name: &str, arg: &str) -> Result<Value, CallError> {
            let value = self.queue.call(name, arg);
            value.cloned().ok_or(CallError::NotFound)
        }
    }

    fn nav_go(route: &str) -> Result<Invocation, DataError> {
        let spec = actions::action("nav.go")
            .ok_or_else(|| DataError("the contract has no nav.go".to_owned()))?;
        Ok(Invocation::new(spec).arg("route", Value::str(route)))
    }

    impl Data {
        /// Goes to `route`, as a skin's `nav.go` does. The `game` route is the
        /// fixture's game.
        pub(crate) fn open(&mut self, route: &str) -> Result<(), DataError> {
            let mut go = nav_go(route)?;
            if route == "game" {
                go = go.route_arg("id", Value::str(GAME_ID));
            }
            match self.invoke(&go, InputEvent(FIXTURE_EVENT + 1)) {
                Outcome::Accepted => Ok(()),
                _ => Err(DataError(format!("there is no route `{route}`"))),
            }
        }

        /// Fictional data, showing the fixture's game. `wake` is the model's.
        #[cfg(test)]
        pub(crate) fn fixture(wake: impl Fn() + Send + Sync + 'static) -> Result<Data, DataError> {
            Data::fixture_with(wake, None)
        }

        /// As [`Data::fixture`], with a library of `games` games.
        #[cfg(test)]
        pub(crate) fn fixture_with(
            wake: impl Fn() + Send + Sync + 'static,
            games: Option<usize>,
        ) -> Result<Data, DataError> {
            Data::fixture_in(wake, games, None)
        }

        /// As [`Data::fixture_with`], in `state` on its route when there is one.
        pub(crate) fn fixture_in(
            wake: impl Fn() + Send + Sync + 'static,
            games: Option<usize>,
            state: Option<FixtureState>,
        ) -> Result<Data, DataError> {
            let mut backend = FakeBackend::with_fixture();
            let data = match state {
                Some(state) => state.fixture(games),
                None => games.map_or_else(Fixture::new, |n| Fixture::new().with_library(n)),
            };
            backend.fixture = Some(data.clone());
            backend.hold_sources = state == Some(FixtureState::Loading);
            if state == Some(FixtureState::Error) {
                backend.source_errors = failing();
            }
            let fake = Engine::Fixture(Box::new(backend));
            let mut model = Model::new(fake, wake);
            let go = match state {
                Some(state) => nav_go(state.route())?,
                None => nav_go("game")?.route_arg("id", Value::str(GAME_ID)),
            };
            match model.invoke(&go, InputEvent(FIXTURE_EVENT)) {
                Outcome::Accepted => {}
                other => return Err(DataError(format!("nav.go: {other:?}"))),
            }
            Ok(Data {
                model,
                fixture: Some(FixtureData {
                    queue: data,
                    held: state == Some(FixtureState::Loading),
                }),
                watched: HashSet::new(),
                revision: 0,
                previews_seen: 0,
                read: Cell::default(),
                art: None,
                sign_in: None,
                skin: None,
                flags: Vec::new(),
                high_contrast: false,
                area: None,
                mode: None,
                settings: None,
                app: None,
            })
        }
    }

    /// The sources the `error` state fails, in the words the engine uses for them.
    fn failing() -> HashMap<&'static str, ErrorView> {
        HashMap::from([
            (
                "library",
                of_class(
                    Class::Network,
                    "The library could not be read",
                    "The fictional server did not answer.".to_owned(),
                )
                .with_retry(Retry::new("library.refresh")),
            ),
            (
                "game",
                of_class(
                    Class::Other,
                    "The game could not be read",
                    "The fictional game's files could not be read.".to_owned(),
                ),
            ),
        ])
    }

    /// Procedural art for the fixture's handles.
    pub(super) fn picture(name: &str) -> Option<Image> {
        let art = if name == fixture::art::CHECKER {
            fixture::art::checker()
        } else {
            fixture::art::cover(name)
        };
        Image::new(art.width, art.height, art.rgba)
    }
}
