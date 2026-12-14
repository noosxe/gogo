//! The app layer (design 25): latest-value sources, action dispatch, the safety flow and
//! the job table, behind a [`Backend`] trait. Depends only on `gogo-contract`: no IR,
//! skin, renderer, window or async runtime (design 24 §2.1 rule 5). `gogo-gui` translates
//! between this crate's types and the engine's.
//!
//! - [`model`]: [`Model`], what the shell drives.
//! - [`safety`]: the only path from an action to the backend (§4).
//! - [`call`]: what a skin asks for, checked against the contract.
//! - [`backend`], [`plan`], [`prompt`]: the seam to the engine (§2).
//! - [`source`]: one latest-value slot per source key and one wake per frame (§3).
//! - [`jobs`]: the job table, with progress and a control handle per job (§5).
//! - [`error`]: [`ErrorView`], the one shape every failure takes (§6).
//! - [`failures`]: [`Failures`], for what fails when no call is waiting.
//! - `fake` (feature `fake`): a scripted backend for tests.
//! - `fixture` (feature `fake`): fictional data and procedural art for it to serve.
#![deny(unsafe_code)]
#![warn(missing_docs)]

pub mod backend;
pub mod call;
pub mod error;
pub mod failures;
#[cfg(feature = "fake")]
pub mod fake;
#[cfg(feature = "fake")]
pub mod fixture;
pub mod jobs;
pub mod model;
pub mod plan;
pub mod prompt;
pub mod reveal;
pub mod safety;
pub mod source;

pub use backend::{Backend, Run, Subscription};
pub use call::{Arg, Call, Invocation};
pub use error::{ErrorView, Retry};
pub use failures::Failures;
pub use jobs::{
    FileProgress, JobControl, JobId, JobKind, JobSink, JobState, JobStatus, JobTable, Jobs,
    MAX_ENDED, Step, StepState, Transition,
};
pub use model::{Location, Model};
pub use plan::{Plan, PlanHandle, PlanReply, PlanStep, Planned, StepKind};
pub use prompt::{ConflictFile, PromptAnswer, PromptReply, PromptSpec, Secret, Side, Wording};
pub use reveal::{RevealReply, RevealWait, Revealed};
pub use safety::{
    DWELL, Effect, GuiFlag, HOLD, InputEvent, Modal, Outcome, Press, Preview, Route, SafetyFlow,
    Strength, Ticket, Toast, typed_matches,
};
pub use source::{Signal, Slot, SourceKey, SourceStore};

/// The smallest window the app asks for, in logical px.
pub const MIN_SIZE: (f32, f32) = (640.0, 400.0);

/// What `app.width` and `app.height` say for a page laid out in `width` × `height`
/// logical px, which is the window's size less the safe area at the app's zoom
/// (design 26 §3.1): whole px, and never under [`MIN_SIZE`].
pub fn page_area(width: f32, height: f32) -> (f64, f64) {
    (
        f64::from(width.max(MIN_SIZE.0).round()),
        f64::from(height.max(MIN_SIZE.1).round()),
    )
}
