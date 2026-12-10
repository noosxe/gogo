//! Sending the sessions waiting in the store to GOG (`docs/24-gog-playtime.md` §8.3).
//!
//! One session at a time, oldest first:
//!
//! 1. **Claim** it under the store's lock: `pending` → `sending`, with this process as
//!    its holder, written to disk (the folder synced too) before anything goes to GOG.
//!    A `sending` session whose holder is gone is settled as `maybe_sent` first; a
//!    product with a live claim is left alone, so no two senders take one product's
//!    carry.
//!    The token is got first, and a session is claimed only when a whole report's time
//!    is still left after it; a claim written but not synced is taken back.
//! 2. **Report** it, with the lock released, when its time still fits (else it is
//!    settled back to `pending`). What GOG answered is counted before it is settled.
//! 3. **Settle** it under the lock, if it is still this holder's claim. A report GOG may
//!    have taken is never sent again (D5): when the outcome can't be written, the
//!    session stays `sending`, and becomes `maybe_sent` once this process is gone.
//!
//! The minutes sent are the session's seconds and the product's carry, in whole
//! minutes; the rest is the new carry. A report GOG didn't take gives the carry back.
//!
//! The store's lock is held for file work only, never across a report, and never
//! waited for: a store another is changing ends the pass.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use super::*;
use crate::auth::TokenProvider;
use crate::gog::endpoints::Endpoints;
use crate::gog::gameplay::{self, Posted};

/// A session older than this when its turn comes isn't sent (§8.6).
pub const LATE: i64 = 30 * 24 * 60 * 60;

/// How often, and how far apart, a settle tries for a busy store before it gives up
/// (the session is then `maybe_sent` once this process is gone).
const SETTLE_TRIES: u32 = 40;
const SETTLE_PAUSE: Duration = Duration::from_millis(50);

/// How long getting the token (maybe refreshing it) may take.
const BEARER_TIMEOUT: Duration = Duration::from_secs(10);

/// What a [`Sessions::send_pending`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reported {
    /// The products of the sessions GOG took, in the order sent (a product once per
    /// session).
    pub sent: Vec<u64>,
    /// Reports GOG may have taken: never sent again.
    pub maybe_sent: usize,
    /// Reports GOG rejected: never sent again.
    pub rejected: usize,
    /// Whether it stopped with sessions still waiting: GOG wasn't reached, said to
    /// try later, refused the token, the time ran out, or the store was busy.
    pub stopped: bool,
    /// What went wrong with the store, if it stopped the pass.
    pub failed: Option<String>,
}

/// Where reports go: GOG, or a mock server in tests.
pub(super) struct Target<'a> {
    pub base: &'a str,
    /// How long a report may take.
    pub timeout: Duration,
    /// When the pass must be over: a report starts only when all of its time fits.
    pub until: Option<Instant>,
}

impl Target<'_> {
    /// Whether a report may start now.
    pub(super) fn fits(&self) -> bool {
        self.until
            .is_none_or(|until| until.saturating_duration_since(Instant::now()) >= self.timeout)
    }

    /// The token for a report, within [`BEARER_TIMEOUT`] and what is left of the
    /// pass. `None` when there is none, or it took too long.
    pub(super) async fn bearer(&self, provider: &dyn TokenProvider) -> Option<String> {
        let limit = self.until.map_or(BEARER_TIMEOUT, |until| {
            BEARER_TIMEOUT.min(until.saturating_duration_since(Instant::now()))
        });
        tokio::time::timeout(limit, provider.bearer())
            .await
            .ok()?
            .ok()
    }
}

/// A session claimed for a report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Claim {
    pub(super) key: String,
    pub(super) gogid: u64,
    pub(super) started: i64,
    pub(super) minutes: u64,
}

/// A process's liveness: its pid and start time.
pub(super) type Alive = fn(u32, &str) -> bool;

impl Sessions {
    /// Send every session waiting in the store, for the account `provider` is signed
    /// in as, oldest first. Call it only while reporting is on, after an
    /// [`ingest`](Self::ingest). Nothing is sent where this process can't be told
    /// apart from another (not Linux).
    ///
    /// `budget`: a report starts only when its whole timeout fits in what is left (a
    /// CLI command waits on it); `None` for no limit but each report's own.
    pub async fn send_pending(
        &self,
        http: &reqwest::Client,
        provider: &dyn TokenProvider,
        budget: Option<Duration>,
    ) -> Reported {
        self.send_pending_via(http, provider, &Endpoints::default(), budget)
            .await
    }

    /// [`send_pending`](Self::send_pending), to the gameplay API `endpoints` name: GOG's,
    /// or a test's mock server.
    pub async fn send_pending_via(
        &self,
        http: &reqwest::Client,
        provider: &dyn TokenProvider,
        endpoints: &Endpoints,
        budget: Option<Duration>,
    ) -> Reported {
        let Some(holder) = Holder::this_process() else {
            return Reported::default();
        };
        let target = Target {
            base: endpoints.gameplay_base(),
            timeout: gameplay::REPORT_TIMEOUT,
            until: budget.map(|b| Instant::now() + b),
        };
        self.send_with(
            http,
            provider,
            &target,
            &holder,
            unix_now(),
            crate::linuxapp::game::alive_since,
        )
        .await
    }

    /// Read the launchers' files into the store, with reporting on or off as
    /// `report` says, then, when it is on, send what waits, as
    /// [`send_pending`](Self::send_pending) does: what a command that loads the
    /// account does first. Reading with reporting off is what makes turning it off
    /// take effect (nothing that waited is sent once it is on again), so it is done
    /// either way. The read's outcome comes with what was sent.
    pub async fn read_and_send(
        &self,
        http: &reqwest::Client,
        provider: &dyn TokenProvider,
        report: bool,
        budget: Option<Duration>,
    ) -> (anyhow::Result<()>, Reported) {
        let target = Target {
            base: gameplay::GAMEPLAY_BASE,
            timeout: gameplay::REPORT_TIMEOUT,
            until: budget.map(|b| Instant::now() + b),
        };
        self.read_and_send_with(
            http,
            provider,
            report,
            &target,
            Holder::this_process(),
            unix_now(),
            crate::linuxapp::game::alive_since,
        )
        .await
    }

    /// [`read_and_send`](Self::read_and_send), with its target, holder (`None`: none
    /// can be told, nothing is sent), clock and liveness given.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn read_and_send_with(
        &self,
        http: &reqwest::Client,
        provider: &dyn TokenProvider,
        report: bool,
        target: &Target<'_>,
        holder: Option<Holder>,
        now: i64,
        alive: Alive,
    ) -> (anyhow::Result<()>, Reported) {
        let signed = provider.user_id().map_or(Signed::Out, Signed::In);
        let me = self.clone();
        let read = tokio::task::spawn_blocking(move || me.ingest_with(signed, report, now, &alive))
            .await
            .map_err(|e| anyhow::anyhow!("reading the play sessions did not finish: {e}"))
            .and_then(|read| read.map(|_| ()));
        // What the store holds is sent even when the read failed.
        let sent = match holder {
            Some(holder) if report => {
                self.send_with(http, provider, target, &holder, now, alive)
                    .await
            }
            _ => Reported::default(),
        };
        (read, sent)
    }

    pub(super) async fn send_with(
        &self,
        http: &reqwest::Client,
        provider: &dyn TokenProvider,
        target: &Target<'_>,
        holder: &Holder,
        now: i64,
        alive: Alive,
    ) -> Reported {
        let mut out = Reported::default();
        let Some(user) = provider.user_id() else {
            return out;
        };
        // `now` moves on with the pass: each claim and each outcome has its own time, so
        // that a figure read after a report can be told from one read while it went.
        let began = Instant::now();
        let clock = || now.saturating_add(i64::try_from(began.elapsed().as_secs()).unwrap_or(0));
        // Each session is reported at most once a pass, whatever the store says.
        let mut claimed = BTreeSet::new();
        // Products GOG said to leave for now (403, 408).
        let mut held_back = BTreeSet::new();
        loop {
            // Before the claim: without a token nothing is claimed. Getting it (maybe
            // refreshing it) takes from the time a report needs, so the time is
            // looked at after.
            if target.bearer(provider).await.is_none() {
                out.stopped = true;
                break;
            }
            if !target.fits() {
                out.stopped = true;
                break;
            }
            let claim = {
                let (me, holder, skip) = (self.clone(), holder.clone(), held_back.clone());
                let now = clock();
                tokio::task::spawn_blocking(move || me.claim(user, &holder, now, alive, &skip))
                    .await
            };
            let claim = match claim {
                Ok(Ok(Some(claim))) => claim,
                Ok(Ok(None)) => break,
                Ok(Err(e)) => {
                    out.stopped = true;
                    if !e.is::<Busy>() {
                        out.failed = Some(format!("{e:#}"));
                    }
                    break;
                }
                Err(e) => {
                    out.stopped = true;
                    out.failed = Some(e.to_string());
                    break;
                }
            };
            if !claimed.insert(claim.key.clone()) {
                out.stopped = true;
                out.failed = Some("a play session was claimed twice in one pass".into());
                break;
            }
            let report = |bearer: String| {
                let claim = claim.clone();
                async move {
                    gameplay::report_at(
                        http,
                        &bearer,
                        user,
                        claim.gogid,
                        (claim.started, claim.minutes),
                        target.base,
                        target.timeout,
                    )
                    .await
                }
            };
            // The claim took time too: a report starts only when all of its time fits,
            // else the session waits (nothing went out). The token is asked for once
            // more just before: a provider that stopped giving one (signed out, the
            // account changed) sends nothing more.
            let bearer = match target.bearer(provider).await {
                Some(again) => again,
                None => {
                    if let Err(e) = self
                        .settle_soon(&claim.key, holder, Posted::Pending, clock())
                        .await
                    {
                        out.failed = Some(format!("{e:#}"));
                    }
                    out.stopped = true;
                    break;
                }
            };
            let mut posted = if target.fits() {
                report(bearer.clone()).await
            } else {
                Posted::Pending
            };
            if posted == Posted::Unauthorized {
                // Once more, only with another token and the time for it: the same
                // token would be refused again. A 401 wasn't taken, so this can't
                // count twice.
                posted = match target.bearer(provider).await {
                    Some(next) if next != bearer && target.fits() => report(next).await,
                    _ => Posted::Unauthorized,
                };
            }
            // Counted before it is written: what GOG took was taken, whatever the
            // store says.
            match posted {
                Posted::Sent => out.sent.push(claim.gogid),
                Posted::Rejected(_) => out.rejected += 1,
                Posted::MaybeSent => out.maybe_sent += 1,
                Posted::Held | Posted::Pending | Posted::Unauthorized => {}
            }
            if let Err(e) = self.settle_soon(&claim.key, holder, posted, clock()).await {
                out.stopped = true;
                out.failed = Some(format!("{e:#}"));
                break;
            }
            match posted {
                Posted::Sent | Posted::Rejected(_) => {}
                Posted::Held => {
                    held_back.insert(claim.gogid);
                }
                // GOG or the way to it is in trouble, or the time ran out: the rest
                // waits.
                Posted::MaybeSent | Posted::Pending | Posted::Unauthorized => {
                    out.stopped = true;
                    break;
                }
            }
        }
        out
    }

    /// [`settle`](Self::settle) off the async threads, trying again for a while when
    /// the store is busy.
    async fn settle_soon(
        &self,
        key: &str,
        holder: &Holder,
        posted: Posted,
        ended: i64,
    ) -> anyhow::Result<()> {
        for _ in 0..SETTLE_TRIES {
            let (me, key, holder) = (self.clone(), key.to_string(), holder.clone());
            let done = tokio::task::spawn_blocking(move || me.settle(&key, &holder, posted, ended))
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            match done {
                Err(e) if e.is::<Busy>() => tokio::time::sleep(SETTLE_PAUSE).await,
                other => return other,
            }
        }
        Err(anyhow::Error::new(Busy))
    }

    /// Claim the oldest session of `user` that can be sent now, settling on the way
    /// the claims of gone holders and sessions too old. A session of another account,
    /// or of a product in `skip`, is left for later. `None` when none is left. The
    /// claim is on disk, the folder synced, before this returns; [`Busy`] when another
    /// is changing the store.
    pub(super) fn claim(
        &self,
        user: u64,
        holder: &Holder,
        now: i64,
        alive: Alive,
        skip: &BTreeSet<u64>,
    ) -> anyhow::Result<Option<Claim>> {
        let how = How {
            wait: false,
            durable: true,
            ..How::default()
        };
        let mut made = None;
        let done = self.change_with(how, |stored| {
            let mut changed = false;
            let mut busy = BTreeSet::new();
            let mut waiting = Vec::new();
            for (key, raw) in &stored.sessions {
                let Ok(mut session) = serde_json::from_value::<Session>(raw.clone()) else {
                    continue;
                };
                match session.state {
                    State::Sending => {
                        if held(&session, holder, alive) {
                            busy.insert(session.gogid);
                        } else {
                            // Its holder is gone: the report may have gone out.
                            session.state = State::MaybeSent;
                            if let Some(send) = &mut session.send {
                                send.holder = None;
                            }
                            waiting.push((key.clone(), session, false));
                        }
                    }
                    State::Pending => waiting.push((key.clone(), session, true)),
                    _ => {}
                }
            }
            // The settled claims first, then the waiting sessions oldest first.
            waiting.sort_by(|a, b| (a.2, a.1.started, &a.0).cmp(&(b.2, b.1.started, &b.0)));
            let mut claimed = None;
            for (key, mut session, pending) in waiting {
                if !pending {
                    changed |= put(stored, &key, &session);
                    continue;
                }
                let passed = session.account != Some(user)
                    || session.account_inferred
                    || busy.contains(&session.gogid)
                    || skip.contains(&session.gogid);
                if claimed.is_some() || passed {
                    // Another account's waits for it to sign in again.
                    continue;
                }
                if now.saturating_sub(session.started) > LATE {
                    session.state = State::Skipped(Skip::TooLate);
                    changed |= put(stored, &key, &session);
                    continue;
                }
                let carry_key = format!("{user}/{}", session.gogid);
                let carry_in = stored.carry.get(&carry_key).copied().unwrap_or(0);
                let total = session.secs.saturating_add(carry_in);
                let minutes = total / 60;
                if minutes == 0 {
                    // Not from a launcher's record (they are a minute at least).
                    continue;
                }
                session.state = State::Sending;
                session.send = Some(Attempt {
                    minutes,
                    carry_in,
                    at: now,
                    claimed_ms: unix_now_ms(),
                    ended_ms: None,
                    holder: Some(holder.clone()),
                    status: None,
                });
                // The carry moves only with the claim written.
                if put(stored, &key, &session) {
                    set_carry(stored, &carry_key, total % 60);
                    changed = true;
                    claimed = Some(Claim {
                        key,
                        gogid: session.gogid,
                        started: session.started,
                        minutes,
                    });
                }
            }
            made.clone_from(&claimed);
            Ok((claimed, changed))
        });
        if let Err(e) = &done
            && e.is::<Unsynced>()
            && let Some(claim) = made
        {
            // The claim is in the file but maybe not on disk: nothing is sent on it.
            // It is taken back if it can be, else it becomes `maybe_sent` once this
            // process is gone (never sent twice).
            let _ = self.settle_blocking(&claim.key, holder, Posted::Pending, now);
        }
        done
    }

    /// [`settle`](Self::settle), trying again for a while when the store is busy, on
    /// this thread.
    fn settle_blocking(
        &self,
        key: &str,
        holder: &Holder,
        posted: Posted,
        ended: i64,
    ) -> anyhow::Result<()> {
        for _ in 0..SETTLE_TRIES {
            match self.settle(key, holder, posted, ended) {
                Err(e) if e.is::<Busy>() => std::thread::sleep(SETTLE_PAUSE),
                other => return other,
            }
        }
        Err(anyhow::Error::new(Busy))
    }

    /// Settle the claim of `key` with what the report gave, if it is still `holder`'s.
    /// A claim settled meanwhile as `maybe_sent` (its holder was taken for gone) only
    /// becomes `sent`, when GOG took it. [`Busy`] when another is changing the store.
    ///
    /// `ended`: when the report ended. A report that went out (or may have) is dated
    /// then, not at its claim, and its end is stamped in milliseconds as this runs,
    /// after GOG's answer: a figure GOG gave for a request made from then on holds it.
    pub(super) fn settle(
        &self,
        key: &str,
        holder: &Holder,
        posted: Posted,
        ended: i64,
    ) -> anyhow::Result<()> {
        let how = How {
            wait: false,
            ..How::default()
        };
        self.change_with(how, |stored| {
            let Some(mut session) = stored
                .sessions
                .get(key)
                .and_then(|raw| serde_json::from_value::<Session>(raw.clone()).ok())
            else {
                return Ok(((), false));
            };
            let ours = session.state == State::Sending
                && session.send.as_ref().and_then(|s| s.holder.as_ref()) == Some(holder);
            if !ours {
                if session.state == State::MaybeSent && posted == Posted::Sent {
                    session.state = State::Sent;
                    if let Some(send) = &mut session.send {
                        send.at = send.at.max(ended);
                        send.ended_ms = Some(send.ended_ms.unwrap_or(0).max(unix_now_ms()));
                    }
                    return Ok(((), put(stored, key, &session)));
                }
                return Ok(((), false));
            }
            let Some(mut send) = session.send.take() else {
                return Ok(((), false));
            };
            send.holder = None;
            if matches!(posted, Posted::Sent | Posted::MaybeSent) {
                send.at = send.at.max(ended);
                send.ended_ms = Some(unix_now_ms());
            }
            // GOG didn't take it: the carry it took goes back. No other claim of the
            // product was made meanwhile (it was busy).
            let give_back = match posted {
                Posted::Sent => {
                    session.state = State::Sent;
                    false
                }
                Posted::MaybeSent => {
                    session.state = State::MaybeSent;
                    false
                }
                Posted::Rejected(status) => {
                    session.state = State::Skipped(Skip::Rejected);
                    send.status = Some(status);
                    true
                }
                Posted::Pending | Posted::Held | Posted::Unauthorized => {
                    session.state = State::Pending;
                    true
                }
            };
            let carry_in = send.carry_in;
            if session.state != State::Pending {
                session.send = Some(send);
            }
            if !put(stored, key, &session) {
                return Ok(((), false));
            }
            if give_back && let Some(account) = session.account {
                set_carry(stored, &format!("{account}/{}", session.gogid), carry_in);
            }
            Ok(((), true))
        })
    }
}

impl Sessions {
    /// Settle every claim this process still holds as `maybe_sent`, dated `now`: what
    /// a pass that was cut off leaves (D5: its report may have gone out). The number
    /// settled; [`Busy`] when another is changing the store.
    pub fn give_up_claims(&self, now: i64) -> anyhow::Result<usize> {
        let Some(holder) = Holder::this_process() else {
            return Ok(0);
        };
        self.give_up_claims_of(&holder, now)
    }

    pub(super) fn give_up_claims_of(&self, holder: &Holder, now: i64) -> anyhow::Result<usize> {
        let how = How {
            wait: false,
            ..How::default()
        };
        self.change_with(how, |stored| {
            let mut ours = Vec::new();
            for (key, raw) in &stored.sessions {
                let Ok(session) = serde_json::from_value::<Session>(raw.clone()) else {
                    continue;
                };
                let held = session.state == State::Sending
                    && session.send.as_ref().and_then(|s| s.holder.as_ref()) == Some(holder);
                if held {
                    ours.push((key.clone(), session));
                }
            }
            let mut settled = 0;
            for (key, mut session) in ours {
                session.state = State::MaybeSent;
                if let Some(send) = &mut session.send {
                    send.holder = None;
                    send.at = send.at.max(now);
                    send.ended_ms = Some(unix_now_ms());
                }
                if put(stored, &key, &session) {
                    settled += 1;
                }
            }
            Ok((settled, settled > 0))
        })
    }
}

/// Is `session`'s claim held by a live process? One of another boot isn't: its pid
/// and start time are of another run of the machine.
fn held(session: &Session, me: &Holder, alive: Alive) -> bool {
    session
        .send
        .as_ref()
        .and_then(|s| s.holder.as_ref())
        .is_some_and(|h| h.boot == me.boot && alive(h.pid, &h.start))
}

/// Write `session` back at `key`; `false` when it can't be.
fn put(stored: &mut Stored, key: &str, session: &Session) -> bool {
    match serde_json::to_value(session) {
        Ok(value) => {
            stored.sessions.insert(key.to_string(), value);
            true
        }
        Err(_) => false,
    }
}

fn set_carry(stored: &mut Stored, key: &str, secs: u64) {
    if secs == 0 {
        stored.carry.remove(key);
    } else {
        stored.carry.insert(key.to_string(), secs);
    }
}
