//! The only thing the model knows about an engine (design 25 §2). `gogo-gui` implements
//! it over gogo-core; tests use the `fake` feature.

use std::any::Any;

use gogo_contract::Gates;

use crate::call::Call;
use crate::error::ErrorView;
use crate::failures::Failures;
use crate::jobs::Jobs;
use crate::plan::{PlanHandle, PlanReply};
use crate::prompt::{PromptAnswer, PromptSpec};
use crate::reveal::RevealReply;
use crate::source::{Slot, SourceKey};

/// Feeds one source until it is dropped.
pub type Subscription = Box<dyn Any + Send>;

/// Every method returns at once.
pub trait Backend {
    /// Called once, before anything else: where to report what fails when no call
    /// is waiting for it.
    fn attach(&mut self, failures: Failures) {
        let _ = failures;
    }

    /// Start feeding a source; values arrive through the slot.
    fn subscribe(&mut self, key: &SourceKey, slot: Slot) -> Subscription;

    /// `route` has come on screen, by `nav.go` or `nav.back`: a source it reads that
    /// nothing reports changes of can be read again.
    fn opened(&mut self, route: &str) {
        let _ = route;
    }

    /// The settings that gate actions, as they are now.
    fn gates(&self) -> Gates;

    /// Why no stopped job may start again just now: `job.resume` and `job.retry` reach
    /// the job itself, so [`run`](Self::run) never sees them.
    fn restart_refused(&self) -> Option<ErrorView> {
        None
    }

    /// The download rate limit in bytes per second, for `queue.summary`.
    fn rate_limit(&self) -> Option<u64>;

    /// Compute what `call` would do and **change nothing**. `answer` is the prompt's, for
    /// an action that asks first.
    ///
    /// For an action on several games (`updates.apply_all`) the plan's facts are the
    /// **or** over all of them: one game that loses DLC or downgrades sets the flag for
    /// the batch, and so makes it destructive.
    fn plan(&mut self, call: &Call, answer: Option<&PromptAnswer>, reply: PlanReply);

    /// Read the value of the variable `name` of the game `id`, in the clear, for the
    /// app's own widget (`env.reveal`). Only [`Model::reveal`](crate::Model::reveal)
    /// asks. A backend without it answers that there is none.
    fn reveal(&mut self, id: &str, name: &str, reply: RevealReply) {
        let _ = (id, name);
        reply.send(None);
    }

    /// Whether this build offers the app-only setting `key`. One it does not is never
    /// asked about or set.
    fn offers_app_setting(&self, _key: &str) -> bool {
        true
    }

    /// Turn the app-only setting `key` on or off, from the app's own switch
    /// (`settings.set_app`, design 26 §4.9). Only
    /// [`Model::set_app_setting`](crate::Model::set_app_setting) asks, and only for a key
    /// the app draws a switch for. A backend without it refuses.
    ///
    /// # Errors
    /// The setting could not be changed.
    fn set_app_setting(&mut self, key: &str, on: bool) -> Result<(), ErrorView> {
        let _ = (key, on);
        Err(ErrorView::usage(
            "This setting can't change here",
            "There is nothing to change it in.",
        ))
    }

    /// What an action of kind `prompt` asks.
    ///
    /// # Errors
    /// The action is refused.
    fn prompt_for(&mut self, call: &Call) -> Result<PromptSpec, ErrorView>;

    /// Carry out an immediate action or a confirmed plan. Add a job to `jobs` for
    /// everything that reports back: one for most runs, one per item of a batch.
    ///
    /// A [`Run`] with a plan handle runs **that** plan; it never plans again.
    ///
    /// # Errors
    /// The action is refused. Jobs already added are cancelled.
    fn run(&mut self, run: Run, jobs: &mut Jobs<'_>) -> Result<(), ErrorView>;
}

/// Leave to run something. Only the safety flow makes one, so nothing else can reach
/// [`Backend::run`].
#[derive(Debug)]
pub struct Run {
    call: Call,
    answer: Option<PromptAnswer>,
    plan: Option<PlanHandle>,
}

impl Run {
    pub(crate) fn new(call: Call, answer: Option<PromptAnswer>, plan: Option<PlanHandle>) -> Self {
        Run { call, answer, plan }
    }

    /// The checked call being run.
    pub fn call(&self) -> &Call {
        &self.call
    }

    /// The prompt's answer, for an action that asked.
    pub fn answer(&self) -> Option<&PromptAnswer> {
        self.answer.as_ref()
    }

    /// The handle of the plan to run, if the action was planned.
    pub fn into_plan(self) -> Option<PlanHandle> {
        self.plan
    }
}
