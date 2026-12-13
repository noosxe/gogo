//! `env.reveal` (design 26 §4): one environment value, in the clear, for the app's own
//! widget. No skin can ask for it: it is not an [`Invocation`](crate::Invocation), and
//! the answer is not a source, an effect, a job or an error.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::prompt::Secret;
use crate::source::Signal;

/// A value and where it comes from, as `game.env`'s `source` says it.
#[derive(Debug)]
pub struct Revealed {
    /// The clear value.
    pub value: Secret,
    /// The source's word.
    pub source: &'static str,
    /// The title of the game it was read for, as the engine knows it, never as a skin
    /// says it: shown in front of the value.
    pub title: String,
}

/// `Some(None)`: it could not be read.
type Cell = Arc<Mutex<Option<Option<Revealed>>>>;

fn lock(cell: &Cell) -> MutexGuard<'_, Option<Option<Revealed>>> {
    cell.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the backend puts the value. Dropped without [`send`](Self::send), it says
/// there is none.
pub struct RevealReply {
    cell: Cell,
    signal: Arc<Signal>,
    sent: bool,
}

impl RevealReply {
    pub(crate) fn channel(signal: Arc<Signal>) -> (RevealReply, RevealWait) {
        let cell = Cell::default();
        let wait = RevealWait(Arc::clone(&cell));
        let reply = RevealReply {
            cell,
            signal,
            sent: false,
        };
        (reply, wait)
    }

    /// Nobody waits any more: the cell was masked again.
    pub fn is_abandoned(&self) -> bool {
        Arc::strong_count(&self.cell) == 1
    }

    /// The value, or `None` when it could not be read.
    pub fn send(mut self, value: Option<Revealed>) {
        self.put(value);
    }

    fn put(&mut self, value: Option<Revealed>) {
        self.sent = true;
        // An abandoned value is not kept: it is dropped, and so wiped, here.
        if !self.is_abandoned() {
            *lock(&self.cell) = Some(value);
            self.signal.raise();
        }
    }
}

impl Drop for RevealReply {
    fn drop(&mut self) {
        if !self.sent {
            self.put(None);
        }
    }
}

impl fmt::Debug for RevealReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RevealReply")
    }
}

/// The app's end. Dropping it abandons the request.
pub struct RevealWait(Cell);

impl RevealWait {
    /// The answer, once there is one: `Some(None)` when it could not be read.
    pub fn take(&self) -> Option<Option<Revealed>> {
        lock(&self.0).take()
    }
}

impl fmt::Debug for RevealWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RevealWait")
    }
}
