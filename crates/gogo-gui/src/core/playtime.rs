//! GOG's playtime of each game (design 25 §7, "As built: GOG's playtime"): read when
//! a game's page opens and the figure kept is older than [`FRESH`], kept in memory and
//! in core's playtime file, and shown as the game's `playtime`. Never asked for the
//! whole library, and never awaited by a page: the page shows what is kept and reads
//! again once GOG answered.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use gogo::state::playtime::Known;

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
    /// The seconds GOG says `id` was played, `None` when unknown, 0, or not read.
    pub(super) fn playtime(&self, id: u64) -> Option<u64> {
        if !self.config().gameplay.read_playtime {
            return None;
        }
        lock(&self.playtimes).known.get(&id)?.seconds()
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
        let shown = |e: &Engine| lock(&e.playtimes).known.get(&id).and_then(Known::seconds);
        let before = shown(self);
        {
            // Not asked any more, however the ask ends.
            let _asked = Asking {
                engine: self,
                id,
                ticket,
            };
            self.ask_playtime(id).await;
        }
        shown(self) != before
    }

    /// Read the play sessions the launchers recorded into gogo's state, for the
    /// signed-in account, with reporting on or off as the settings say (a session
    /// recorded while it is off is never sent). The GUI doesn't send them yet: a
    /// command of the CLI does.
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
        let report = self.config().gameplay.report_sessions;
        match tokio::task::spawn_blocking(move || sessions.ingest(signed, report)).await {
            Ok(Ok(found)) => tracing::debug!(
                new = found.new,
                live = found.live,
                open = found.open,
                passed = found.passed,
                "play sessions read"
            ),
            Ok(Err(e)) => tracing::warn!("the play sessions could not be read: {e:#}"),
            Err(_) => tracing::warn!("reading the play sessions did not finish"),
        }
    }

    async fn ask_playtime(&self, id: u64) {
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
            if kept
                .known
                .get(&id)
                .is_some_and(|k| age(k.fetched_at()) < FRESH)
            {
                return;
            }
        }
        let asked = async {
            let bearer = self.access_token().await?;
            self.parts
                .endpoints
                .playtime(&self.parts.http, &bearer, user, id)
                .await
        }
        .await;
        let known = match asked {
            Ok(minutes) => Known::now(minutes),
            Err(e) => {
                let view = errors::view("A game's playtime could not be read", &e);
                tracing::warn!("{}", view.message);
                let mut kept = lock(&self.playtimes);
                // Of an account no longer signed in: the next one asks at once.
                if self.account_epoch() == epoch && *lock(&self.playtime_turn) == turn {
                    kept.failed.insert(id, Instant::now());
                }
                return;
            }
        };
        {
            let mut kept = lock(&self.playtimes);
            // A sign-out meanwhile: nothing of the account is kept.
            if self.account_epoch() != epoch
                || *lock(&self.playtime_turn) != turn
                || kept.user != Some(user)
            {
                return;
            }
            kept.failed.remove(&id);
            kept.known.insert(id, known);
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
            tracing::warn!("the playtime could not be kept: {e:#}");
        }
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
            tracing::warn!("the playtime file could not be deleted: {e:#}");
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

#[cfg(test)]
#[path = "playtime/tests.rs"]
mod tests;
