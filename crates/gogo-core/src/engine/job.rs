//! One job's own cancel token and event channel (design 25 §5), so a frontend that
//! runs several downloads can stop and follow each by itself.

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::app::AppContext;
use crate::engine::events::ProgressEvent;

/// Made by [`AppContext::job`] only, so cancelling the app token stops every job.
#[derive(Debug, Clone)]
pub struct JobScope {
    cancel: CancellationToken,
    events: broadcast::Sender<ProgressEvent>,
    /// Records this job's files could not save (design 06 §2a).
    refused: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// Of `gogo update`: see [`Self::updating`].
    update: bool,
}

impl JobScope {
    /// The command's own token and channel: the whole process is the one job.
    pub(crate) fn command(ctx: &AppContext) -> Self {
        Self {
            cancel: ctx.cancel.clone(),
            events: ctx.events.clone(),
            refused: Default::default(),
            update: false,
        }
    }

    /// The job replaces downloaded files with newer ones: their records keep the time of
    /// the download. A build takes the installer that was downloaded last, and an update
    /// of two languages must not change which one that is.
    pub(crate) fn updating(mut self) -> Self {
        self.update = true;
        self
    }

    pub(crate) fn is_update(&self) -> bool {
        self.update
    }

    /// A record of this job's could not be saved.
    pub(crate) fn refused(&self) {
        self.refused
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether any record of this job could not be saved.
    pub(crate) fn any_refused(&self) -> bool {
        self.refused.load(std::sync::atomic::Ordering::Relaxed) > 0
    }

    pub(crate) fn cancel(&self) -> &CancellationToken {
        &self.cancel
    }

    pub(crate) fn events(&self) -> &broadcast::Sender<ProgressEvent> {
        &self.events
    }

    /// Cancel it to stop this job and no other. It stays cancelled: resuming takes
    /// a new job. Pass it to the entry points that take a token
    /// ([`crate::gog::depot::run`]), or ask it from a pipeline's `stop` closure.
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// This job's events alone. Subscribe before starting it: earlier events are
    /// not replayed.
    pub fn subscribe(&self) -> broadcast::Receiver<ProgressEvent> {
        self.events.subscribe()
    }
}

impl AppContext {
    /// A new job: a child of [`AppContext::cancel`] and a channel of its own.
    pub fn job(&self) -> JobScope {
        JobScope {
            cancel: self.cancel.child_token(),
            events: crate::engine::events::channel().0,
            refused: Default::default(),
            update: false,
        }
    }
}

/// `fut`'s output, or `None` once `cancel` is (`fut` is then dropped).
pub(crate) async fn unless_cancelled<T>(
    cancel: &CancellationToken,
    fut: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        out = fut => Some(out),
    }
}
