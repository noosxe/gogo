//! A job's byte figures (design 25 §3): bytes, total, rate and ETA, said together, and
//! null where the job has none, so that no skin shows a made-up zero (#960).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gogo_gui_model::JobStatus;

/// How far back the rate looks.
const WINDOW: Duration = Duration::from_secs(5);
/// The shortest span a rate is worth saying over.
const LEAST: Duration = Duration::from_secs(1);

/// Bytes per second over the last [`WINDOW`].
#[derive(Default)]
pub(crate) struct Rate {
    samples: VecDeque<(Instant, u64)>,
}

impl Rate {
    /// The rate with `bytes` done at `at`; `None` until there is [`LEAST`] to say it over.
    pub(crate) fn sample(&mut self, at: Instant, bytes: u64) -> Option<u64> {
        // Fewer bytes than before: a new step, counted from nothing.
        if self.samples.back().is_some_and(|&(_, had)| bytes < had) {
            self.samples.clear();
        }
        self.samples.push_back((at, bytes));
        while self.samples.len() > 2
            && self
                .samples
                .front()
                .is_some_and(|(t, _)| at.duration_since(*t) > WINDOW)
        {
            self.samples.pop_front();
        }
        let &(from, had) = self.samples.front()?;
        let span = at.duration_since(from);
        if span < LEAST {
            return None;
        }
        Some((bytes.saturating_sub(had) as f64 / span.as_secs_f64()) as u64)
    }

    /// Start again: the bytes counted next are another step's.
    pub(crate) fn reset(&mut self) {
        self.samples.clear();
    }
}

/// Write the byte figures into `status`; the ETA follows from them and is null
/// without a rate. The fraction is the caller's.
pub(crate) fn figures(
    status: &mut JobStatus,
    bytes: Option<u64>,
    total: Option<u64>,
    rate: Option<u64>,
) {
    status.bytes = bytes;
    status.total = total;
    status.rate = rate;
    status.eta = match (bytes, total, rate) {
        (Some(bytes), Some(total), Some(rate)) if rate > 0 => {
            Some(total.saturating_sub(bytes) as f64 / rate as f64)
        }
        _ => None,
    };
}

/// A job has ended: nothing comes at a rate any more, and a job that is done has
/// done all of its total.
pub(crate) fn ended(status: &mut JobStatus, done: bool) {
    status.rate = None;
    status.eta = None;
    if done {
        status.bytes = status.total.or(status.bytes);
    }
}

/// What the step under way of a run counts, as the run reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Counted {
    /// No bytes.
    #[default]
    Nothing,
    /// `done` bytes of `total`, reported often enough to measure a rate.
    Measured { done: u64, total: u64 },
    /// `done` bytes of `total`, reported too seldom for a rate.
    Unmeasured { done: u64, total: u64 },
}

/// One job's figures over time: bytes of a total, and the rate they come at.
#[derive(Default)]
pub(crate) struct Meter {
    rate: Rate,
}

impl Meter {
    /// `bytes` of `total` are done now.
    pub(crate) fn at(&mut self, status: &mut JobStatus, bytes: u64, total: Option<u64>) {
        self.at_time(Instant::now(), status, bytes, total);
    }

    /// `bytes` of `total` are done at `at`.
    pub(crate) fn at_time(
        &mut self,
        at: Instant,
        status: &mut JobStatus,
        bytes: u64,
        total: Option<u64>,
    ) {
        let rate = self.rate.sample(at, bytes);
        figures(status, Some(bytes), total, rate);
    }

    /// `bytes` of `total`, with no rate: the events come too seldom to measure one.
    pub(crate) fn unmeasured(&mut self, status: &mut JobStatus, bytes: u64, total: u64) {
        self.rate.reset();
        figures(status, Some(bytes), Some(total), None);
    }

    /// Say what a run counts now.
    pub(crate) fn count(&mut self, status: &mut JobStatus, counted: Counted) {
        match counted {
            Counted::Nothing => self.none(status),
            Counted::Measured { done, total } => self.at(status, done, Some(total)),
            Counted::Unmeasured { done, total } => self.unmeasured(status, done, total),
        }
    }

    /// The job counts no bytes now.
    pub(crate) fn none(&mut self, status: &mut JobStatus) {
        self.rate.reset();
        figures(status, None, None, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gogo_gui_model::JobKind;

    #[test]
    fn the_rate_is_over_a_window_and_says_nothing_at_first() {
        let mut rate = Rate::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(rate.sample(at(0), 0), None);
        assert_eq!(rate.sample(at(500), 500), None, "too short to say");
        assert_eq!(rate.sample(at(2000), 2000), Some(1000));
        // Old samples leave: only the stall is left after a while.
        assert_eq!(rate.sample(at(7000), 7000), Some(1000));
        assert_eq!(rate.sample(at(12_500), 7000), Some(0));
    }

    #[test]
    fn fewer_bytes_than_before_start_the_rate_again() {
        let mut rate = Rate::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(rate.sample(at(0), 0), None);
        assert_eq!(rate.sample(at(2000), 4000), Some(2000));
        assert_eq!(rate.sample(at(2500), 100), None, "a new step");
        assert_eq!(rate.sample(at(3500), 1100), Some(1000));
    }

    #[test]
    fn there_is_no_eta_without_a_rate_and_nothing_where_nothing_is_counted() {
        let mut status = JobStatus::queued(JobKind::Setup);
        figures(&mut status, Some(100), Some(500), Some(0));
        assert_eq!((status.rate, status.eta), (Some(0), None));
        figures(&mut status, Some(100), Some(500), Some(100));
        assert_eq!(status.eta, Some(4.0));
        Meter::default().none(&mut status);
        assert_eq!(
            (status.bytes, status.total, status.rate, status.eta),
            (None, None, None, None)
        );
        let mut meter = Meter::default();
        meter.count(&mut status, Counted::Measured { done: 1, total: 4 });
        assert_eq!(
            (status.bytes, status.total, status.rate),
            (Some(1), Some(4), None)
        );
        meter.count(&mut status, Counted::Nothing);
        assert_eq!((status.bytes, status.total), (None, None));
        Meter::default().unmeasured(&mut status, 3, 10);
        assert_eq!(
            (status.bytes, status.total, status.rate),
            (Some(3), Some(10), None)
        );
    }
}
