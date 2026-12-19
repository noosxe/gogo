//! The local play GOG's figure doesn't hold yet (`docs/24-gog-playtime.md` §8.2), and
//! the base the sends are confirmed against. Pure: the sessions, the base, the figure
//! and the time in, seconds out.
//!
//! A send's claim and end, a figure's ask and a base are times in milliseconds,
//! by the wall clock: a figure asked for from a send's end on holds it; one asked for
//! between its claim and its end may hold it or not.

use gogo::state::playtime::Known;
use gogo::state::sessions::{Attempt, Base, Session, Skip, Snapshot, State};

/// How long a send counts at most, confirmed or not.
pub(crate) const SEND_TTL: i64 = 24 * 60 * 60;

/// One send: when it was claimed and when it ended (ms), its date (s), and its
/// minutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Send {
    claimed: i64,
    ended: i64,
    at: i64,
    minutes: u64,
}

impl Send {
    /// A store of a gogo before the milliseconds were kept dates a send in whole
    /// seconds only: its claim is taken as that second's start, its end as the next.
    fn of(a: &Attempt) -> Self {
        let second = a.at.saturating_mul(1000);
        let claimed = if a.claimed_ms > 0 {
            a.claimed_ms
        } else {
            second
        };
        // A claim settled because its holder died has no end. `at` is floored, so the
        // fallback can land before the claim: never earlier than it. An empty window
        // (end == claim) is what such a claim gets anyway; no second is invented.
        let ended = a
            .ended_ms
            .unwrap_or_else(|| second.saturating_add(1000).max(claimed));
        Send {
            claimed,
            ended,
            at: a.at,
            minutes: a.minutes,
        }
    }

    /// Whether a figure asked for at `asked` may hold it or not: asked for once it
    /// was claimed and before it ended.
    fn unsure(&self, asked: i64) -> bool {
        self.claimed <= asked && asked < self.ended
    }
}

/// `user`'s sessions of `gogid`.
fn of(snap: &Snapshot, user: u64, gogid: u64) -> impl Iterator<Item = &Session> {
    snap.sessions
        .values()
        .filter(move |s| s.gogid == gogid && s.account == Some(user))
}

/// The sends, oldest claim first.
fn sends<'a>(sessions: impl Iterator<Item = &'a Session>) -> Vec<Send> {
    let mut sends: Vec<Send> = sessions
        .filter(|s| matches!(s.state, State::Sent | State::MaybeSent))
        .filter_map(|s| Some(Send::of(s.send.as_ref()?)))
        .collect();
    sends.sort_by_key(|s| s.claimed);
    sends
}

/// Whether each send is confirmed by `figure`: asked for once the send ended, and at
/// least `base` plus the minutes of the sends claimed after the base up to it. A send
/// with no base before it (made before any figure was kept) is confirmed by any figure
/// asked for once it ended. A figure asked for while a send went is no proof of it,
/// whenever the answer came.
fn confirmed(sends: &[Send], base: Option<Base>, figure: &Known) -> Vec<bool> {
    let asked = i64::try_from(figure.asked_ms).unwrap_or(i64::MAX);
    let mut sum = 0u64;
    sends
        .iter()
        .map(|s| {
            let based = base.filter(|b| s.claimed > b.asked_ms);
            if based.is_some() {
                sum = sum.saturating_add(s.minutes);
            }
            asked >= s.ended
                && based.is_none_or(|b| figure.minutes >= b.minutes.saturating_add(sum))
        })
        .collect()
}

/// The seconds of `user`'s play of `gogid` that `figure` doesn't hold yet, at `now`.
pub(crate) fn local_play(snap: &Snapshot, user: u64, gogid: u64, figure: &Known, now: i64) -> u64 {
    let mut secs = 0u64;
    for s in of(snap, user, gogid) {
        let counted = match s.state {
            State::Pending | State::Sending => true,
            State::Skipped(skip) => matches!(
                skip,
                Skip::ReportingOff
                    | Skip::NoAccount
                    | Skip::BootClock
                    | Skip::TooLate
                    | Skip::Rejected
            ),
            // Below, by their minutes.
            State::Sent | State::MaybeSent => false,
        };
        if counted {
            secs = secs.saturating_add(s.secs);
        }
    }
    let base = snap.bases.get(&format!("{user}/{gogid}")).copied();
    let sends = sends(of(snap, user, gogid));
    for (send, done) in sends.iter().zip(confirmed(&sends, base, figure)) {
        if !done && now.saturating_sub(send.at) < SEND_TTL {
            secs = secs.saturating_add(send.minutes.saturating_mul(60));
        }
    }
    secs
}

/// What `user`'s base for `gogid` becomes when `new` replaces `old` as the figure kept:
/// `Some` when it changes (`Some(None)`: dropped). With no base, `old` becomes it if a
/// send still counting was claimed after it; a base no send after it still counts on
/// is dropped.
pub(crate) fn rebase(
    snap: &Snapshot,
    user: u64,
    gogid: u64,
    old: Option<&Known>,
    new: &Known,
    now: i64,
) -> Option<Option<Base>> {
    let stored = snap.bases.get(&format!("{user}/{gogid}")).copied();
    let sends = sends(of(snap, user, gogid));
    let live = |base: Base| {
        let done = confirmed(&sends, Some(base), new);
        sends.iter().zip(done).any(|(s, done)| {
            s.claimed > base.asked_ms && !done && now.saturating_sub(s.at) < SEND_TTL
        })
    };
    // What GOG had taken when the old figure was asked for is in it. A figure asked for
    // while a send still counting went (from its claim to its end) may or may not hold
    // it: it is no base, or that send would show twice. One kept before the time asked was is
    // none either.
    let base = stored.or_else(|| {
        let k = old.filter(|k| k.asked_ms > 0)?;
        let asked = i64::try_from(k.asked_ms).unwrap_or(i64::MAX);
        let unsure = sends
            .iter()
            .any(|s| now.saturating_sub(s.at) < SEND_TTL && s.unsure(asked));
        (!unsure).then_some(Base {
            minutes: k.minutes,
            asked_ms: asked,
        })
    });
    let next = base.filter(|b| live(*b));
    (next != stored).then_some(next)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gogo::state::sessions::ClockKind;

    use super::*;

    const NOW: i64 = 1_800_000_000;
    const USER: u64 = 1;

    /// `send`: when it ended (s) and its minutes. It was claimed 2 s before.
    fn session(state: State, secs: u64, send: Option<(i64, u64)>) -> Session {
        Session {
            gogid: 10,
            started: NOW - 10_000,
            secs,
            account: Some(USER),
            account_inferred: false,
            state,
            clock: Some(ClockKind::Mono),
            send: send.map(|(at, minutes)| Attempt {
                minutes,
                carry_in: 0,
                at,
                claimed_ms: ms(at) - 2000,
                ended_ms: (state != State::Sending).then_some(ms(at)),
                holder: None,
                status: None,
            }),
        }
    }

    #[test]
    fn a_claim_settled_by_a_dead_holder_never_ends_before_it_was_claimed() {
        // `at` is floored: its fallback end (at*1000+1000) is 400 ms before the claim.
        let at = NOW;
        let mut attempt = session(State::Sent, 600, Some((at, 10)))
            .send
            .expect("a send");
        (attempt.claimed_ms, attempt.ended_ms) = (ms(at) + 1400, None);
        let send = Send::of(&attempt);
        assert_eq!(send.ended, send.claimed);
        // A claim before its second still ends at the next second.
        attempt.claimed_ms = ms(at) - 2000;
        assert_eq!(Send::of(&attempt).ended, ms(at) + 1000);
    }

    fn snap(sessions: Vec<Session>, base: Option<Base>) -> Snapshot {
        let sessions: BTreeMap<String, Session> = sessions
            .into_iter()
            .enumerate()
            .map(|(i, s)| (format!("10/r{i}"), s))
            .collect();
        let bases = base
            .map(|b| BTreeMap::from([(format!("{USER}/10"), b)]))
            .unwrap_or_default();
        Snapshot { sessions, bases }
    }

    fn ms(secs: i64) -> i64 {
        secs * 1000
    }

    fn figure(minutes: u64, fetched: i64) -> Known {
        asked_ms(minutes, fetched, ms(fetched))
    }

    fn asked_ms(minutes: u64, fetched: i64, asked: i64) -> Known {
        Known {
            minutes,
            fetched: u64::try_from(fetched).unwrap(),
            asked_ms: u64::try_from(asked).unwrap(),
        }
    }

    fn base(minutes: u64, asked: i64) -> Base {
        Base {
            minutes,
            asked_ms: ms(asked),
        }
    }

    fn sent(at: i64, minutes: u64) -> Session {
        session(State::Sent, minutes * 60, Some((at, minutes)))
    }

    #[test]
    fn sessions_not_sent_count_by_their_seconds_and_untrusted_ones_never() {
        let s = snap(
            vec![
                session(State::Pending, 100, None),
                session(State::Sending, 200, Some((NOW, 3))),
                session(State::Skipped(Skip::ReportingOff), 400, None),
                session(State::Skipped(Skip::Rejected), 800, None),
                session(State::Skipped(Skip::TooLong), 9_000, None),
                session(State::Skipped(Skip::Orphan), 9_000, None),
            ],
            None,
        );
        assert_eq!(local_play(&s, USER, 10, &figure(5, NOW), NOW), 1500);
        // Another account's and another game's never.
        assert_eq!(local_play(&s, 2, 10, &figure(5, NOW), NOW), 0);
        assert_eq!(local_play(&s, USER, 11, &figure(5, NOW), NOW), 0);
    }

    #[test]
    fn a_fetch_between_two_sends_confirms_only_the_first() {
        let base = base(100, NOW - 1000);
        let s = snap(vec![sent(NOW - 900, 10), sent(NOW - 500, 20)], Some(base));
        // Read between the sends, with the first in it.
        let between = figure(110, NOW - 700);
        assert_eq!(local_play(&s, USER, 10, &between, NOW), 20 * 60);
        // Read after both, with both in it.
        assert_eq!(local_play(&s, USER, 10, &figure(130, NOW - 100), NOW), 0);
    }

    #[test]
    fn back_to_back_sends_do_not_confirm_each_other() {
        let base = base(100, NOW - 1000);
        let s = snap(vec![sent(NOW - 900, 10), sent(NOW - 800, 10)], Some(base));
        // GOG holds one of the two: only the first is confirmed.
        assert_eq!(
            local_play(&s, USER, 10, &figure(110, NOW - 100), NOW),
            10 * 60
        );
        // Nothing new yet: both count.
        assert_eq!(
            local_play(&s, USER, 10, &figure(100, NOW - 100), NOW),
            20 * 60
        );
    }

    #[test]
    fn a_figure_asked_for_while_the_send_went_does_not_confirm_it() {
        // Claimed at NOW - 502, ended at NOW - 500.
        let s = snap(vec![sent(NOW - 500, 10)], None);
        // Asked for before the send ended, read after: GOG may not hold it.
        for asked in [ms(NOW - 502), ms(NOW - 501), ms(NOW - 500) - 1] {
            let racing = asked_ms(10, NOW - 400, asked);
            assert_eq!(local_play(&s, USER, 10, &racing, NOW), 10 * 60, "{asked}");
        }
        // Asked for from its end on, however soon after: it holds it.
        for asked in [ms(NOW - 500), ms(NOW - 500) + 5] {
            let after = asked_ms(10, NOW - 400, asked);
            assert_eq!(local_play(&s, USER, 10, &after, NOW), 0, "{asked}");
        }
    }

    #[test]
    fn a_figure_asked_for_while_a_send_went_is_no_base() {
        // Claimed at NOW - 902, ended at NOW - 900.
        let s = snap(vec![sent(NOW - 900, 10)], None);
        let lagging = figure(100, NOW - 100);
        // Asked for from its claim to its end, however long the report took: it may
        // hold it, or not.
        for asked in [ms(NOW - 902), ms(NOW - 901), ms(NOW - 900) - 1] {
            let old = asked_ms(110, NOW - 899, asked);
            assert_eq!(
                rebase(&s, USER, 10, Some(&old), &lagging, NOW),
                None,
                "{asked}"
            );
        }
        // Asked for just before the claim: a base.
        let old = asked_ms(100, NOW - 899, ms(NOW - 902) - 1);
        assert_eq!(
            rebase(&s, USER, 10, Some(&old), &lagging, NOW),
            Some(Some(Base {
                minutes: 100,
                asked_ms: ms(NOW - 902) - 1,
            }))
        );
    }

    #[test]
    fn a_send_dated_in_seconds_only_ends_the_second_after() {
        // From a store of a gogo before the milliseconds were kept.
        let mut old = sent(NOW - 500, 10);
        let a = old.send.as_mut().unwrap();
        (a.claimed_ms, a.ended_ms) = (0, None);
        let s = snap(vec![old], None);
        let late = |asked| asked_ms(10, NOW - 400, asked);
        assert_eq!(local_play(&s, USER, 10, &late(ms(NOW - 499) - 1), NOW), 600);
        assert_eq!(local_play(&s, USER, 10, &late(ms(NOW - 499)), NOW), 0);
    }

    #[test]
    fn with_no_figure_yet_every_session_counts() {
        // GOG's figure not read yet (or a read that failed): the play GOG may not hold
        // counts in full, the sends among it too.
        let s = snap(
            vec![session(State::Pending, 120, None), sent(NOW - 500, 10)],
            None,
        );
        let none = Known {
            minutes: 0,
            fetched: 0,
            asked_ms: 0,
        };
        assert_eq!(local_play(&s, USER, 10, &none, NOW), 120 + 10 * 60);
    }

    #[test]
    fn a_send_stops_counting_a_day_after_it_was_made() {
        let base = base(100, NOW - SEND_TTL - 1000);
        let s = snap(vec![sent(NOW - SEND_TTL, 10)], Some(base));
        assert_eq!(local_play(&s, USER, 10, &figure(100, NOW), NOW), 0);
        assert_eq!(
            local_play(&s, USER, 10, &figure(100, NOW), NOW - 1),
            10 * 60
        );
    }

    #[test]
    fn without_a_base_a_send_counts_until_a_figure_read_after_it() {
        let s = snap(vec![sent(NOW - 500, 10)], None);
        assert_eq!(
            local_play(&s, USER, 10, &figure(0, NOW - 600), NOW),
            10 * 60
        );
        assert_eq!(local_play(&s, USER, 10, &figure(0, NOW - 400), NOW), 0);
    }

    #[test]
    fn the_figure_before_the_first_unconfirmed_send_becomes_the_base() {
        let old = figure(100, NOW - 1000);
        let s = snap(vec![sent(NOW - 900, 10)], None);
        // GOG doesn't hold it yet: the old figure is the base.
        let lagging = figure(100, NOW - 100);
        let want = base(100, NOW - 1000);
        assert_eq!(
            rebase(&s, USER, 10, Some(&old), &lagging, NOW),
            Some(Some(want))
        );
        // It holds it: no base is needed.
        let caught_up = figure(110, NOW - 100);
        assert_eq!(rebase(&s, USER, 10, Some(&old), &caught_up, NOW), None);
        // A kept base stays while a send after it counts, and goes once none does.
        let kept = snap(vec![sent(NOW - 900, 10)], Some(want));
        assert_eq!(rebase(&kept, USER, 10, Some(&lagging), &lagging, NOW), None);
        assert_eq!(
            rebase(&kept, USER, 10, Some(&lagging), &caught_up, NOW),
            Some(None)
        );
        assert_eq!(
            rebase(&kept, USER, 10, Some(&lagging), &lagging, NOW + SEND_TTL),
            Some(None)
        );
    }
}
