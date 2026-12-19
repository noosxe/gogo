//! GOG's playtime of each game (design 25 §7, "As built: GOG's playtime"): read when
//! a game's page opens and the figure kept is older than [`FRESH`], kept in memory and
//! in core's playtime file, and shown as the game's `playtime` with the local play GOG
//! doesn't hold yet ([`local`]). Never asked for the whole library, and never awaited by
//! a page: the page shows what is kept and reads again once GOG answered.
//!
//! The play sessions are read, and sent when reporting is on, in passes
//! ([`Engine::sync_sessions`]): one at a time, off the UI thread, cut off after
//! [`PASS_LIMIT`].

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use gogo::auth::TokenProvider;
use gogo::gog::error::AuthError;
use gogo::state::playtime::Known;
use gogo::state::sessions::{Base, Busy, Reported, Sessions, Snapshot, State};

use super::engine::{Engine, lock};
use super::errors;

/// How long a figure GOG gave is shown without asking again.
pub(super) const FRESH: Duration = Duration::from_secs(60 * 60);

/// How long after a failed ask the next one waits, so that a page read again and
/// again doesn't ask each time.
pub(super) const RETRY: Duration = Duration::from_secs(5 * 60);

/// Orders the writes of the playtime file with its deletion: the count of deletions,
/// held while the file is written or deleted. A write the count moved under is not
/// made, so a sign-out or a sign-in can't be undone by a fetch that began before it.
pub(crate) type FileTurn = Arc<Mutex<u64>>;

/// How long a send pass may report for: a report starts only when its own timeout fits
/// in what is left.
pub(super) const PASS_BUDGET: Duration = Duration::from_secs(90);

/// When a send pass is cut off, whatever it is doing. A report cut off may have reached
/// GOG: its session is `maybe_sent` once the app is gone (D5).
pub(super) const PASS_LIMIT: Duration = Duration::from_secs(120);

/// How often, and how far apart, a cut-off pass tries to give up its claims while the
/// store is busy.
const GIVE_UP_TRIES: u32 = 20;
const GIVE_UP_PAUSE: Duration = Duration::from_millis(50);

/// The games `user` sent since `since` (Unix seconds), as the store says.
async fn sent_since(sessions: &Sessions, user: Option<u64>, since: i64) -> Vec<u64> {
    let Some(user) = user else {
        return Vec::new();
    };
    let me = sessions.clone();
    let Ok(snap) = tokio::task::spawn_blocking(move || me.snapshot()).await else {
        return Vec::new();
    };
    snap.sessions
        .values()
        .filter(|s| s.account == Some(user) && s.state == State::Sent)
        .filter(|s| s.send.as_ref().is_some_and(|a| a.at >= since))
        .map(|s| s.gogid)
        .collect()
}

/// Tells one ask from the next, across sign-ins: never reset.
static TICKETS: AtomicU64 = AtomicU64::new(0);

/// What is known of the signed-in account's playtime.
#[derive(Default)]
pub(crate) struct Playtimes {
    /// The account the figures are of; `None` until the file was read for one.
    user: Option<u64>,
    known: BTreeMap<u64, Known>,
    /// Games being asked about now, each with its ask's ticket.
    asking: HashMap<u64, u64>,
    /// When the last ask of a game failed.
    failed: HashMap<u64, Instant>,
}

/// The bases changed here: see [`Passes::unwritten`].
type Unwritten = BTreeMap<(u64, u64), (Option<Base>, bool)>;

/// The play sessions as last read, and the passes that read and send them.
pub(crate) struct Passes {
    /// The store as the last pass left it.
    seen: Mutex<Snapshot>,
    /// A pass is going.
    running: AtomicBool,
    /// A pass was asked for while one was going: it goes once more.
    again: AtomicBool,
    /// The reports' budget and the cut-off ([`PASS_BUDGET`], [`PASS_LIMIT`]).
    limits: Mutex<(Option<Duration>, Duration)>,
    /// How many passes have ended.
    ended: AtomicU64,
    /// Bases changed here, by account and game (`None`: dropped), with whether the store
    /// has it: a read of the store keeps them over what it read until it reads them
    /// there, and one not written is written again.
    unwritten: Mutex<Unwritten>,
}

impl Default for Passes {
    fn default() -> Self {
        Passes {
            seen: Mutex::default(),
            running: AtomicBool::new(false),
            again: AtomicBool::new(false),
            limits: Mutex::new((Some(PASS_BUDGET), PASS_LIMIT)),
            ended: AtomicU64::new(0),
            unwritten: Mutex::default(),
        }
    }
}

/// The token of a send pass, while the pass may still send: none once the account
/// signs out or changes, or reporting is turned off. A report under way goes on; no
/// other starts.
struct Guarded<'a, P> {
    inner: P,
    engine: &'a Engine,
    /// The sign-in the pass is for.
    epoch: (u64, u64),
}

impl<P> Guarded<'_, P> {
    /// The pass's sign-in is still the one, and reporting still on.
    fn may_send(&self) -> bool {
        let e = self.engine;
        !e.signing_out() && e.account() == self.epoch && e.reporting()
    }
}

#[async_trait::async_trait]
impl<P: TokenProvider> TokenProvider for Guarded<'_, P> {
    async fn bearer(&self) -> Result<String, AuthError> {
        if !self.may_send() {
            return Err(AuthError::Unauthorized);
        }
        let bearer = self.inner.bearer().await?;
        // Getting it may have taken a while: asked again before it is used.
        if !self.may_send() {
            return Err(AuthError::Unauthorized);
        }
        Ok(bearer)
    }

    fn user_id(&self) -> Option<u64> {
        self.inner.user_id()
    }
}

/// Ends the pass going when dropped, however it ends.
struct Running<'a>(&'a Passes);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

impl Playtimes {
    /// Take the figures `known` the file holds for `user`, unless that account's are
    /// held already: another ask read the file first and may have added to them since.
    fn adopt(&mut self, user: u64, known: BTreeMap<u64, Known>) {
        if self.user != Some(user) {
            self.user = Some(user);
            self.known = known;
        }
    }

    /// The ask `ticket` of `id` ended: `id` is no longer being asked about, unless a
    /// later ask of it is under way.
    fn done(&mut self, id: u64, ticket: u64) {
        if self.asking.get(&id) == Some(&ticket) {
            self.asking.remove(&id);
        }
    }
}

/// Run `write` unless the file was deleted since `turn` was read: a sign-out or a
/// sign-in deleted it, and an ask begun before must not bring it back. `false` when
/// nothing was written.
fn in_turn<E>(
    file_turn: &Mutex<u64>,
    turn: u64,
    write: impl FnOnce() -> Result<(), E>,
) -> Result<bool, E> {
    let now = lock(file_turn);
    if *now != turn {
        return Ok(false);
    }
    write().map(|()| true)
}

impl Engine {
    /// The seconds `id` was played: GOG's figure and the local play it doesn't hold
    /// yet (`docs/24-gog-playtime.md` §8.2). `None` while GOG's figure is unknown or not
    /// read, and for none at all.
    pub(super) fn playtime(&self, id: u64) -> Option<u64> {
        if !self.config().gameplay.read_playtime {
            return None;
        }
        let kept = lock(&self.playtimes);
        let user = kept.user?;
        let known = kept.known.get(&id)?;
        let local = local::local_play(&lock(&self.passes.seen), user, id, known, unix_now());
        let secs = known.minutes.saturating_mul(60).saturating_add(local);
        (secs > 0).then_some(secs)
    }

    /// Whether GOG is to be asked for `id`'s figure now: then `id` is marked asked,
    /// and the ask's ticket returned for [`fetch_playtime`](Self::fetch_playtime).
    pub(super) fn playtime_due(&self, id: u64) -> Option<u64> {
        if !self.config().gameplay.read_playtime || self.signing_out() {
            return None;
        }
        let mut kept = lock(&self.playtimes);
        let stale = kept.user.is_none()
            || kept
                .known
                .get(&id)
                .is_none_or(|k| age(k.fetched_at()) >= FRESH);
        let resting = kept.failed.get(&id).is_some_and(|t| t.elapsed() < RETRY);
        if !stale || resting || kept.asking.contains_key(&id) {
            return None;
        }
        let ticket = TICKETS.fetch_add(1, Ordering::Relaxed);
        kept.asking.insert(id, ticket);
        Some(ticket)
    }

    /// Read `id`'s figure: from the file first, when it wasn't read yet for this
    /// account, then from GOG if what is kept is old. `true` when what shows changed.
    /// A failure keeps what was there and is said in the log only.
    pub(super) async fn fetch_playtime(&self, id: u64, ticket: u64) -> bool {
        // All that shows: GOG's part, and the local play it is confirmed against.
        let before = self.playtime(id);
        {
            // Not asked any more, however the ask ends.
            let _asked = Asking {
                engine: self,
                id,
                ticket,
            };
            self.ask_playtime(id, false).await;
        }
        self.playtime(id) != before
    }

    /// Ask GOG for `id`'s figure now, however fresh the one kept: after a send of it.
    async fn refetch_playtime(&self, id: u64) {
        if !self.config().gameplay.read_playtime || self.signing_out() {
            return;
        }
        let ticket = TICKETS.fetch_add(1, Ordering::Relaxed);
        lock(&self.playtimes).asking.insert(id, ticket);
        let _asked = Asking {
            engine: self,
            id,
            ticket,
        };
        self.ask_playtime(id, true).await;
    }

    /// Read the play sessions, and with reporting on send what waits, then ask GOG
    /// again for the figure of each game sent. One pass at a time: one asked for while
    /// another goes runs once more after it. A failure is logged, never shown.
    pub(crate) async fn sync_sessions(&self) {
        let passes = &self.passes;
        if passes.running.swap(true, Ordering::AcqRel) {
            passes.again.store(true, Ordering::Release);
            // The pass going may have ended before it saw `again`: then this takes it up.
            if passes.running.swap(true, Ordering::AcqRel) {
                return;
            }
        }
        loop {
            {
                let _running = Running(passes);
                passes.again.store(false, Ordering::Release);
                self.one_pass().await;
                passes.ended.fetch_add(1, Ordering::AcqRel);
            }
            // Asked for after this pass began, and no other has taken it up since.
            if !passes.again.load(Ordering::Acquire) || passes.running.swap(true, Ordering::AcqRel)
            {
                return;
            }
        }
    }

    async fn one_pass(&self) {
        // Which sign-in it is for: after a sign-out or another sign-in, it ends.
        let epoch = self.account();
        self.ingest_sessions().await;
        if !self.reporting() || self.signing_out() {
            return;
        }
        let Some(sessions) = self.parts.sessions.clone() else {
            return;
        };
        let Ok(Some(session)) = self.session().await else {
            return;
        };
        if self.account() != epoch {
            return;
        }
        let (budget, limit) = *lock(&self.passes.limits);
        let provider = Guarded {
            inner: self.one_refresh(&*session),
            engine: self,
            epoch,
        };
        // A claim a cut-off pass was still writing may have landed after it was given
        // up: no pass of this process is going now, so any it holds is such a one.
        self.give_up_claims(&sessions).await;
        let began = unix_now();
        let pass =
            sessions.send_pending_via(&self.parts.http, &provider, &self.parts.endpoints, budget);
        let reported = match tokio::time::timeout(limit, pass).await {
            Ok(reported) => reported,
            Err(_) => {
                tracing::warn!("sending the play sessions took too long: cut off");
                // The claim it held may have reached GOG: never sent again (D5).
                self.give_up_claims(&sessions).await;
                Reported {
                    stopped: true,
                    // What it sent before: their figures are asked for again too.
                    sent: sent_since(&sessions, session.user_id(), began).await,
                    ..Reported::default()
                }
            }
        };
        tracing::debug!(
            sent = reported.sent.len(),
            maybe_sent = reported.maybe_sent,
            rejected = reported.rejected,
            stopped = reported.stopped,
            "play sessions sent"
        );
        if let Some(why) = &reported.failed {
            tracing::warn!(
                "the play sessions could not all be sent: {}",
                errors::log_line(why)
            );
        }
        self.read_seen().await;
        let mut sent = reported.sent;
        sent.sort_unstable();
        sent.dedup();
        for id in sent {
            // Of an account no longer signed in: nothing more is asked for it.
            if self.account() != epoch {
                return;
            }
            self.refetch_playtime(id).await;
        }
    }

    /// Settle the claims a cut-off pass left as `maybe_sent`, trying again for a while
    /// when another is changing the store.
    async fn give_up_claims(&self, sessions: &Sessions) {
        for _ in 0..GIVE_UP_TRIES {
            let me = sessions.clone();
            let now = unix_now();
            match tokio::task::spawn_blocking(move || me.give_up_claims(now)).await {
                Ok(Ok(_)) => return,
                Ok(Err(e)) if e.is::<Busy>() => tokio::time::sleep(GIVE_UP_PAUSE).await,
                Ok(Err(e)) => {
                    tracing::warn!(
                        "a cut-off play session stays claimed: {}",
                        errors::log_line(&format!("{e:#}"))
                    );
                    return;
                }
                Err(_) => break,
            }
        }
        tracing::warn!("a cut-off play session stays claimed");
    }

    /// Take the store as it is now, for what [`playtime`](Self::playtime) adds, with
    /// the bases not written to it yet.
    async fn read_seen(&self) {
        let Some(sessions) = self.parts.sessions.clone() else {
            return;
        };
        self.write_bases().await;
        if let Ok(mut snap) = tokio::task::spawn_blocking(move || sessions.snapshot()).await {
            // In the order `rebase` takes them.
            let mut seen = lock(&self.passes.seen);
            let mut unwritten = lock(&self.passes.unwritten);
            unwritten.retain(|&(user, id), (base, written)| {
                let key = format!("{user}/{id}");
                // Read back as it was written: the store holds it now.
                if *written && snap.bases.get(&key) == base.as_ref() {
                    return false;
                }
                match base {
                    Some(b) => snap.bases.insert(key, *b),
                    None => snap.bases.remove(&key),
                };
                true
            });
            *seen = snap;
        }
    }

    /// Write the bases changed here to the store; one that fails stays to be written
    /// again.
    async fn write_bases(&self) {
        let Some(sessions) = self.parts.sessions.clone() else {
            return;
        };
        let todo: Vec<_> = lock(&self.passes.unwritten)
            .iter()
            .filter(|(_, (_, written))| !written)
            .map(|(k, (base, _))| (*k, *base))
            .collect();
        for ((user, id), base) in todo {
            let store = sessions.clone();
            let kept = tokio::task::spawn_blocking(move || store.set_base(user, id, base)).await;
            match kept {
                Ok(Ok(())) => {
                    // Unless it changed again meanwhile.
                    if let Some(entry) = lock(&self.passes.unwritten).get_mut(&(user, id))
                        && entry.0 == base
                    {
                        entry.1 = true;
                    }
                }
                Ok(Err(e)) => tracing::warn!(
                    "the playtime base could not be kept: {}",
                    errors::log_line(&format!("{e:#}"))
                ),
                Err(_) => tracing::warn!("the playtime base could not be kept"),
            }
        }
    }

    /// Change the reports' budget and the cut-off of the passes (tests; only those
    /// that send, on Linux).
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn set_pass_limits(&self, budget: Option<Duration>, limit: Duration) {
        *lock(&self.passes.limits) = (budget, limit);
    }

    /// How many passes have ended, and whether one is going or asked for (tests).
    #[cfg(test)]
    pub(super) fn passes_ended(&self) -> (u64, bool) {
        let p = &self.passes;
        let busy = p.running.load(Ordering::Acquire) || p.again.load(Ordering::Acquire);
        (p.ended.load(Ordering::Acquire), busy)
    }

    /// Read the play sessions the launchers recorded into gogo's state, for the
    /// signed-in account, with reporting on or off as the settings say (a session
    /// recorded while it is off is never sent), then take them for what `playtime`
    /// adds.
    pub(crate) async fn ingest_sessions(&self) {
        let Some(sessions) = self.parts.sessions.clone() else {
            return;
        };
        use gogo::state::sessions::Signed;
        // A store that didn't answer isn't "signed out": sessions that need the
        // account wait for a read that knows it.
        let signed = match self.session().await {
            Ok(Some(session)) => session.user_id().map_or(Signed::Out, Signed::In),
            Ok(None) => Signed::Out,
            Err(_) => Signed::Unknown,
        };
        let report = self.reporting();
        match tokio::task::spawn_blocking(move || sessions.ingest(signed, report)).await {
            Ok(Ok(found)) => tracing::debug!(
                new = found.new,
                live = found.live,
                open = found.open,
                passed = found.passed,
                "play sessions read"
            ),
            Ok(Err(e)) => tracing::warn!(
                "the play sessions could not be read: {}",
                errors::log_line(&format!("{e:#}"))
            ),
            Err(_) => tracing::warn!("reading the play sessions did not finish"),
        }
        self.read_seen().await;
    }

    /// `force`: ask GOG even when what is kept is fresh.
    async fn ask_playtime(&self, id: u64, force: bool) {
        let epoch = self.account_epoch();
        let turn = *lock(&self.playtime_turn);
        let Ok(Some(session)) = self.session().await else {
            return;
        };
        let Some(user) = session.user_id() else {
            return;
        };
        if lock(&self.playtimes).user != Some(user) {
            let known = match self.parts.playtime.clone() {
                Some(file) => tokio::task::spawn_blocking(move || file.load(user))
                    .await
                    .unwrap_or_default(),
                None => BTreeMap::new(),
            };
            let mut kept = lock(&self.playtimes);
            if self.account_epoch() != epoch || *lock(&self.playtime_turn) != turn {
                return;
            }
            kept.adopt(user, known);
            if !force
                && kept
                    .known
                    .get(&id)
                    .is_some_and(|k| age(k.fetched_at()) < FRESH)
            {
                return;
            }
        }
        let asked = async {
            let bearer = self.access_token().await?;
            // What GOG had taken before the request is in its answer: the time is
            // taken just before it goes, the token got.
            let asked_at = SystemTime::now();
            let minutes = self
                .parts
                .endpoints
                .playtime(&self.parts.http, &bearer, user, id)
                .await?;
            Ok::<_, gogo::gog::error::ApiError>(Known::asked_at(minutes, asked_at))
        }
        .await;
        let known = match asked {
            Ok(known) => known,
            Err(e) => {
                let view = errors::view("A game's playtime could not be read", &e);
                tracing::warn!("{}", crate::core::errors::log_line(&view.message));
                let mut kept = lock(&self.playtimes);
                // Of an account no longer signed in: the next one asks at once.
                if self.account_epoch() == epoch && *lock(&self.playtime_turn) == turn {
                    kept.failed.insert(id, Instant::now());
                }
                return;
            }
        };
        let rebased = {
            let mut kept = lock(&self.playtimes);
            // A sign-out meanwhile: nothing of the account is kept.
            if self.account_epoch() != epoch
                || *lock(&self.playtime_turn) != turn
                || kept.user != Some(user)
            {
                return;
            }
            kept.failed.remove(&id);
            // An ask that began before the one that gave the figure kept is older news.
            if kept
                .known
                .get(&id)
                .is_some_and(|k| k.asked_ms > known.asked_ms)
            {
                return;
            }
            let old = kept.known.insert(id, known);
            self.rebase(user, id, old.as_ref(), &known)
        };
        if rebased {
            self.write_bases().await;
        }
        let Some(file) = self.parts.playtime.clone() else {
            return;
        };
        let file_turn = Arc::clone(&self.playtime_turn);
        let kept = tokio::task::spawn_blocking(move || {
            in_turn(&file_turn, turn, || file.keep(user, id, known))
        })
        .await;
        if let Ok(Err(e)) = kept {
            tracing::warn!(
                "the playtime could not be kept: {}",
                errors::log_line(&format!("{e:#}"))
            );
        }
    }

    /// `new` replaces `old` as `user`'s figure of `id`: the base the sends are
    /// confirmed against ([`local::rebase`]), changed here at once and kept to be
    /// written to the store. `true` when it changed.
    fn rebase(&self, user: u64, id: u64, old: Option<&Known>, new: &Known) -> bool {
        let mut seen = lock(&self.passes.seen);
        let Some(base) = local::rebase(&seen, user, id, old, new, unix_now()) else {
            return false;
        };
        let key = format!("{user}/{id}");
        match base {
            Some(b) => seen.bases.insert(key, b),
            None => seen.bases.remove(&key),
        };
        lock(&self.passes.unwritten).insert((user, id), (base, false));
        true
    }

    /// At a sign-out or a sign-in: nothing of the account's playtime stays, here or
    /// in the file, and no ask begun before writes it again.
    pub(super) async fn forget_playtime(&self) {
        let file = self.parts.playtime.clone();
        let file_turn = Arc::clone(&self.playtime_turn);
        let deleted = tokio::task::spawn_blocking(move || {
            let mut turn = lock(&file_turn);
            *turn += 1;
            file.map_or(Ok(()), |f| f.forget())
        })
        .await;
        *lock(&self.playtimes) = Playtimes::default();
        if let Ok(Err(e)) = deleted {
            tracing::warn!(
                "the playtime file could not be deleted: {}",
                errors::log_line(&format!("{e:#}"))
            );
        }
    }
}

/// Ends the ask `ticket` of `id` when dropped ([`Playtimes::done`]).
struct Asking<'a> {
    engine: &'a Engine,
    id: u64,
    ticket: u64,
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        lock(&self.engine.playtimes).done(self.id, self.ticket);
    }
}

/// How long ago `t` was. A time ahead of the clock was read when the clock was
/// wrong: it counts as long ago, so that it is read again.
fn age(t: SystemTime) -> Duration {
    SystemTime::now().duration_since(t).unwrap_or(Duration::MAX)
}

/// Now, Unix seconds.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[path = "playtime/local.rs"]
pub(crate) mod local;

#[cfg(test)]
#[path = "playtime/tests.rs"]
mod tests;
