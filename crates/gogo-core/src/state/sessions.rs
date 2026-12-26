//! Play sessions (`docs/24-gog-playtime.md` §8.5–§8.7, design 18 §7.3): what the
//! launcher records of each run of a game, and gogo's own state of each session.
//!
//! The launcher appends to `<logs>/<gogid>/sessions`, one `\n`-ended line per record,
//! each with one write, and nobody prunes or rewrites the file:
//!
//! - `S <run> <wall start> <pid> <pid start> <account|-> <clock>:<secs> <on|off|->`: the
//!   game is about to run. `<run>` is `<install id|->-<wall start>-<pid>`. The last
//!   field (launcher 21) says whether reporting was on at the start.
//! - `E <run> <clock>:<secs>`: it ended. The duration is the two clock readings apart.
//! - `X <run>`: it never ran (a wrapper that didn't start it).
//!
//! `<clock>` is `mono` (a clock that stops in suspend: CLOCK_MONOTONIC from `gogo __clock`
//! on Linux, CLOCK_UPTIME_RAW on macOS) or `boot` (Linux's `/proc/uptime`, which doesn't
//! stop), whichever the launcher could read. `<pid start>` is `/proc`'s start time on Linux
//! and `ps -o lstart=` on macOS, with `_` for each space.
//!
//! [`Sessions::ingest`] reads every set-up game's file into `<state_dir>/sessions.json`,
//! keyed by `<gogid>/<run>`. While reporting is off every session is ingested as
//! [`Skip::ReportingOff`] (D2: never sent later), or skipped by a check. While it is on,
//! a session recorded after the game's watermark (§8.4) is [`State::Pending`], and
//! [`Sessions::send_pending`] reports it to GOG (§8.3, the `send` module).
//!
//! Each game's file is read on from its settled offset (design 06 §3, `sessions.json`).
//! The checks on a session are plausibility checks, against clock trouble and crashes:
//! too short or too long, ending ahead of the clock, clocks that can't be compared, an
//! overlap with a session of the same game (two launchers at once), another install's
//! run.

use std::collections::BTreeMap;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::state::PrivateDir;

/// The session file's name, in a game's logs dir.
pub const SESSIONS: &str = "sessions";

/// The signed-in GOG user id, in the state dir, for the launcher's start record.
pub const ACCOUNT_FILE: &str = "account-id";

/// A game dir's own random id, written at setup (§8.7).
pub const INSTALL_ID: &str = ".install-id";

const STORE: &str = "sessions.json";

/// The most read of the store.
const MAX_STORE: usize = 32 * 1024 * 1024;

/// Room an ingest leaves in the store, so that a send's state changes always fit.
const SEND_ROOM: usize = 256 * 1024;

/// What one ingest reads of one game's file, from its settled offset; the rest is read
/// by the next.
const MAX_READ: usize = 4 * 1024 * 1024;

/// The most records one ingest looks at in one game's file.
const MAX_RECORDS: usize = 50_000;

/// A line longer than this is no record: it isn't split.
const MAX_LINE: usize = 256;

/// A session shorter than this is passed over: too short to count (an early exit).
const MIN_SECS: u64 = 60;

/// The longest run id taken: an install id, a time and a pid are about 60.
const MAX_RUN: usize = 96;

/// A session longer than this is not trusted (§8.6).
pub const MAX_SECS: u64 = 24 * 60 * 60;

/// How far ahead of the clock a session may end before it is not trusted.
const FUTURE_SLACK: i64 = 5 * 60;

/// Two sessions that share this much or less don't overlap: whole seconds truncate.
const OVERLAP_SLACK: i64 = 2;

/// A start with no end, of a launcher that is gone, is settled as an orphan once its
/// file has been still this long: a watchdog's end record comes within seconds.
const ORPHAN_AFTER: i64 = 10 * 60;

/// CLOCK_MONOTONIC in whole seconds: it doesn't count time suspended (Linux).
pub fn monotonic_secs() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(t.tv_sec).unwrap_or(0)
}

/// Why a session is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Skip {
    /// Recorded while reporting was off: never sent (D2). It counts as played.
    ReportingOff,
    /// Longer than [`MAX_SECS`]: not trusted, not counted.
    TooLong,
    /// Its two clock readings can't be compared: not counted.
    BadClock,
    /// It overlaps a session kept before: not counted.
    Overlaps,
    /// Its launcher is gone and it has no end: not counted (§8.5).
    Orphan,
    /// Its start record names no account: never sent. It counts as played.
    NoAccount,
    /// Timed by a clock that counts suspend: never sent. It counts as played.
    BootClock,
    /// Too old to send when its turn came (§8.6): it counts as played.
    TooLate,
    /// GOG rejected it (a 4xx): never sent again. It counts as played.
    Rejected,
}

/// A session's state in gogo (`docs/24-gog-playtime.md` §8.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "why")]
pub enum State {
    /// To be sent.
    Pending,
    /// Claimed by a sender ([`Attempt::holder`]); its report may be under way.
    Sending,
    /// GOG took it (201).
    Sent,
    /// GOG may have taken it: never sent again (D5).
    MaybeSent,
    Skipped(Skip),
}

impl State {
    /// Was it played on this machine? Every session but those a check doesn't trust:
    /// these are what a later one may not overlap.
    pub fn counts(&self) -> bool {
        !matches!(
            self,
            State::Skipped(Skip::TooLong | Skip::BadClock | Skip::Overlaps | Skip::Orphan)
        )
    }
}

/// Which clock timed a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockKind {
    /// CLOCK_MONOTONIC, or macOS's CLOCK_UPTIME_RAW: stops in suspend.
    Mono,
    /// CLOCK_BOOTTIME: counts suspend.
    Boot,
}

/// A process holding a claim: its pid and start time (field 22 of
/// `/proc/<pid>/stat`), so a reused pid isn't taken for it, and the machine's boot,
/// since both start again with each boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub pid: u32,
    pub start: String,
    /// `/proc/sys/kernel/random/boot_id`.
    #[serde(default)]
    pub boot: String,
}

impl Holder {
    /// This process, where its start time and the boot can be read (Linux).
    pub fn this_process() -> Option<Holder> {
        let pid = std::process::id();
        let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let boot = boot.trim();
        (!boot.is_empty()).then_some(())?;
        Some(Holder {
            pid,
            start: crate::linuxapp::game::proc_start(pid)?,
            boot: boot.to_string(),
        })
    }
}

/// A report of a session: what was or is being sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// The minutes reported: its seconds and the carry, in whole minutes.
    pub minutes: u64,
    /// The product's carry before this report took it.
    pub carry_in: u64,
    /// When it was claimed, Unix seconds; once it went out (or may have), when it
    /// ended. What the 30-day limit and the 24-hour count go by.
    pub at: i64,
    /// When it was claimed, Unix milliseconds: a figure asked for from then on may
    /// hold it or not. 0 in a store of a gogo before it was kept.
    #[serde(default)]
    pub claimed_ms: i64,
    /// When it ended, Unix milliseconds, taken once GOG's answer was in (or the claim
    /// was given up): a figure asked for from then on holds what GOG took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_ms: Option<i64>,
    /// Who claimed it, while it is `sending`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<Holder>,
    /// GOG's answer, when it rejected it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

/// One ingested session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub gogid: u64,
    /// Wall-clock start, Unix seconds: what GOG would get as `session_date`.
    pub started: i64,
    /// Played seconds, by the launcher's clock.
    pub secs: u64,
    /// The account it is played by: the start record's, else the one signed in when
    /// it was ingested (then `account_inferred`). The start record's tells an account
    /// switch between runs apart.
    pub account: Option<u64>,
    /// `account` is the one signed in at ingest, not the start record's.
    #[serde(default)]
    pub account_inferred: bool,
    pub state: State,
    /// The clock that timed it; `None` in a store of a gogo before reporting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<ClockKind>,
    /// Its report, once one was claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<Attempt>,
}

/// Who is signed in, for a session whose start record names no account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signed {
    In(u64),
    Out,
    /// Not known (the token store didn't answer): such sessions wait.
    Unknown,
}

/// gogo's state of one game's file.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Game {
    /// Every record before this byte of the file is settled.
    #[serde(default)]
    offset: u64,
    /// The file the offset is of (device, inode): another file is read from its start.
    #[serde(default)]
    file: (u64, u64),
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

/// Where reporting began in a game's file (§8.4): a start record before it is never
/// sent.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    /// The file it is of (device, inode); `None` while the game had no file: all of
    /// the first one is after it.
    #[serde(default)]
    file: Option<(u64, u64)>,
    #[serde(default)]
    offset: u64,
}

/// `<state_dir>/sessions.json`. What this gogo can't read (a newer one's states and
/// fields) is written back as it was.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    sessions: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    games: BTreeMap<u64, Game>,
    /// Each game's watermark while reporting is on; `None` while it is off, and in a
    /// new store: the next ingest with reporting on marks where every file ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marks: Option<BTreeMap<u64, Mark>>,
    /// Each product's seconds no report has taken yet, by `<account>/<gogid>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    carry: BTreeMap<String, u64>,
    /// Each product's [`Base`], by `<account>/<gogid>`, while a send after it is not
    /// confirmed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    base: BTreeMap<String, Base>,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

/// GOG's figure for a product that the sends after it are confirmed against
/// (`docs/24-gog-playtime.md` §8.2): the figure read last before the first send not yet
/// confirmed. The app keeps it; core only stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    /// GOG's `time_sum`, minutes.
    pub minutes: u64,
    /// When the request that read it was made, Unix milliseconds: the sends claimed
    /// after it count on top of it.
    pub asked_ms: i64,
}

/// What the store holds, as this gogo can read it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Every session, by `<gogid>/<run>`.
    pub sessions: BTreeMap<String, Session>,
    /// Each product's [`Base`], by `<account>/<gogid>`.
    pub bases: BTreeMap<String, Base>,
}

/// A start record, at byte `at` of what was read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Start {
    at: usize,
    run: String,
    wall: i64,
    pid: u32,
    pid_start: String,
    account: Option<u64>,
    clock: Clock,
    /// Whether reporting was on when the game started: `None` when the launcher
    /// couldn't say, or is from before it said.
    reporting: Option<bool>,
}

/// A clock reading: its kind and seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Clock {
    kind: String,
    secs: u64,
}

impl Clock {
    fn kind(&self) -> ClockKind {
        if self.kind == "mono" {
            ClockKind::Mono
        } else {
            ClockKind::Boot
        }
    }

    fn parse(s: &str) -> Option<Clock> {
        let (kind, secs) = s.split_once(':')?;
        matches!(kind, "mono" | "boot").then_some(())?;
        Some(Clock {
            kind: kind.to_string(),
            secs: secs.parse().ok()?,
        })
    }
}

/// An end record.
#[derive(Debug, Clone, PartialEq, Eq)]
enum End {
    /// `E`: the clock reading, `None` when it isn't one.
    Ran(Option<Clock>),
    /// `X`.
    NotRun,
}

/// What one read of a game's file says.
#[derive(Debug, Default, PartialEq, Eq)]
struct Parsed {
    starts: Vec<Start>,
    ends: BTreeMap<String, End>,
    /// The bytes up to the end of the last line looked at.
    used: usize,
}

/// `<install id|->-<wall>-<pid>` as the launcher writes it: lowercase hex, then digits.
fn run_ok(run: &str) -> bool {
    let rest = match run.strip_prefix("--") {
        Some(rest) => rest,
        None => match run.split_once('-') {
            Some((id, rest))
                if !id.is_empty() && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                rest
            }
            _ => return false,
        },
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    run.len() <= MAX_RUN
        && rest
            .split_once('-')
            .is_some_and(|(w, p)| digits(w) && digits(p))
}

/// The complete lines of `raw`, at most [`MAX_RECORDS`]: an unended last line is a write
/// still under way, read next time. A line that isn't a record is skipped. The first end
/// of a run counts: a watchdog that outlived its launcher may add another.
fn parse(raw: &[u8]) -> Parsed {
    let mut out = Parsed::default();
    let mut at = 0;
    let mut records = 0;
    while let Some(len) = raw[at..].iter().position(|&b| b == b'\n') {
        if records == MAX_RECORDS {
            break;
        }
        records += 1;
        if len > MAX_LINE {
            at += len + 1;
            continue;
        }
        let line = String::from_utf8_lossy(&raw[at..at + len]);
        let f: Vec<&str> = line.splitn(8, ' ').collect();
        match f.as_slice() {
            ["S", run, wall, pid, pid_start, account, clock, stamp @ ..]
                if run_ok(run) && stamp.len() <= 1 =>
            {
                if let (Ok(wall), Ok(pid), Some(clock)) =
                    (wall.parse(), pid.parse(), Clock::parse(clock))
                {
                    out.starts.push(Start {
                        at,
                        run: run.to_string(),
                        wall,
                        pid,
                        pid_start: pid_start.chars().take(32).collect(),
                        account: account.parse().ok(),
                        clock,
                        reporting: match stamp {
                            ["on"] => Some(true),
                            ["off"] => Some(false),
                            _ => None,
                        },
                    });
                }
            }
            ["E", run, clock] if run_ok(run) => {
                out.ends
                    .entry(run.to_string())
                    .or_insert(End::Ran(Clock::parse(clock)));
            }
            ["X", run] if run_ok(run) => {
                out.ends.entry(run.to_string()).or_insert(End::NotRun);
            }
            _ => {}
        }
        at += len + 1;
    }
    out.used = at;
    out
}

/// A session that counts, for the overlap.
#[derive(Debug, Clone, Copy)]
struct Counted {
    gogid: u64,
    start: i64,
    secs: u64,
}

impl Counted {
    /// Of a stored session: one this gogo can't read counts, if it says when.
    fn of(raw: &serde_json::Value) -> Option<Counted> {
        if let Ok(s) = serde_json::from_value::<Session>(raw.clone()) {
            return s.state.counts().then_some(Counted {
                gogid: s.gogid,
                start: s.started,
                secs: s.secs,
            });
        }
        Some(Counted {
            gogid: raw.get("gogid")?.as_u64()?,
            start: raw.get("started")?.as_i64()?,
            secs: raw.get("secs")?.as_u64()?,
        })
    }
}

/// Does `[start, start + secs)` share more than [`OVERLAP_SLACK`] with a session
/// counted of the same game?
fn overlaps(counted: &[Counted], gogid: u64, start: i64, secs: u64) -> bool {
    let end = start.saturating_add(secs as i64);
    counted.iter().filter(|c| c.gogid == gogid).any(|c| {
        end.min(c.start.saturating_add(c.secs as i64)) - start.max(c.start) > OVERLAP_SLACK
    })
}

/// What became of a start record.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// It ended, or it is an orphan to settle: a session.
    Kept(Session),
    /// Settled without being kept: the game never ran, or it is out of bounds.
    Passed,
    /// Not settled: the game is being played, it may still end, or the account isn't
    /// known yet.
    Open { live: bool },
}

/// What one ingest knows of the moment and the game.
struct Context<'a> {
    gogid: u64,
    signed_in: Signed,
    now: i64,
    /// Whether a start with no end of a dead launcher is settled now.
    settle_orphans: bool,
    alive: &'a dyn Fn(u32, &str) -> bool,
}

/// What became of `start`. `sendable`: it was recorded after its game's watermark,
/// while reporting is on.
fn outcome(
    cx: &Context,
    start: &Start,
    end: Option<&End>,
    counted: &[Counted],
    sendable: bool,
) -> Outcome {
    if start.wall > cx.now + FUTURE_SLACK {
        return Outcome::Passed;
    }
    let (account, inferred) = match (start.account, cx.signed_in) {
        (Some(a), _) => (Some(a), false),
        (None, Signed::In(a)) => (Some(a), true),
        (None, Signed::Out) => (None, false),
        (None, Signed::Unknown) => return Outcome::Open { live: false },
    };
    let session = |secs, state: State| {
        Outcome::Kept(Session {
            gogid: cx.gogid,
            started: start.wall,
            secs,
            account,
            account_inferred: inferred,
            state,
            clock: Some(start.clock.kind()),
            send: None,
        })
    };
    let end = match end {
        Some(End::Ran(end)) => end.as_ref(),
        Some(End::NotRun) => return Outcome::Passed,
        None if (cx.alive)(start.pid, &start.pid_start) => return Outcome::Open { live: true },
        None if cx.settle_orphans => return session(0, State::Skipped(Skip::Orphan)),
        None => return Outcome::Open { live: false },
    };
    let secs = end
        .filter(|end| end.kind == start.clock.kind)
        .and_then(|end| end.secs.checked_sub(start.clock.secs));
    let Some(secs) = secs else {
        return session(0, State::Skipped(Skip::BadClock));
    };
    let to = start.wall.saturating_add(secs as i64);
    let skip = if secs > MAX_SECS {
        Skip::TooLong
    } else if to > cx.now + FUTURE_SLACK || secs < MIN_SECS {
        // Ending ahead of the clock, or too short to count (an early exit).
        return Outcome::Passed;
    } else if overlaps(counted, cx.gogid, start.wall, secs) {
        Skip::Overlaps
    } else if !sendable {
        Skip::ReportingOff
    } else if start.account.is_none() {
        // Signed out at launch, or an older launcher: whose play it was isn't known
        // well enough to tell GOG.
        Skip::NoAccount
    } else if start.clock.kind() == ClockKind::Boot {
        // It counted any time suspended.
        Skip::BootClock
    } else {
        return session(secs, State::Pending);
    };
    session(secs, State::Skipped(skip))
}

/// What an [`Sessions::ingest`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ingested {
    /// Sessions new to gogo's state.
    pub new: usize,
    /// Games being played now.
    pub live: usize,
    /// Starts left for a later read: no end yet, or the account isn't known.
    pub open: usize,
    /// Sessions passed over: another install's run (a copied game dir), too short, or
    /// ending ahead of the clock.
    pub passed: usize,
    /// Whether a read budget stopped it before the end; the next ingest goes on.
    pub capped: bool,
}

/// Where the set-up games are.
#[derive(Debug, Clone)]
enum Games {
    /// Where gogo has each (design 18 §6.1).
    Gogo,
    /// `<dir>/<gogid>` (tests).
    In(PathBuf),
}

/// The session store and where the launchers' files are.
#[derive(Debug, Clone)]
pub struct Sessions {
    /// `<state_dir>/sessions.json`.
    store: PathBuf,
    /// The logs root: a dir per game holding its `sessions` file.
    logs: PathBuf,
    games: Games,
}

impl Default for Sessions {
    fn default() -> Self {
        Self::new()
    }
}

impl Sessions {
    pub fn new() -> Self {
        Self {
            store: crate::state::state_dir().join(STORE),
            logs: crate::state::logs_root(),
            games: Games::Gogo,
        }
    }

    /// The store in `state_dir`, the launchers' files under `logs`, the games where gogo
    /// has them (`doctor`, from its host).
    pub fn in_state(state_dir: &Path, logs: impl Into<PathBuf>) -> Self {
        Self {
            store: state_dir.join(STORE),
            logs: logs.into(),
            games: Games::Gogo,
        }
    }

    /// Explicit paths (tests): the games are `<games>/<gogid>`.
    pub fn at(
        store: impl Into<PathBuf>,
        logs: impl Into<PathBuf>,
        games: impl Into<PathBuf>,
    ) -> Self {
        Self {
            store: store.into(),
            logs: logs.into(),
            games: Games::In(games.into()),
        }
    }

    /// The store moved aside as unreadable: while it is there, nothing is ingested.
    /// Removing it (after a look) lets ingest start a new store.
    pub fn quarantined(&self) -> PathBuf {
        self.store
            .with_file_name(format!("{}.bad", self.store_name()))
    }

    /// The game dir of `gogid`, when it is a set-up Linux game.
    fn game_root(&self, gogid: u64) -> Option<PathBuf> {
        let root = match &self.games {
            Games::Gogo => {
                crate::macapp::launch::GameDirs::for_game(&gogid.to_string())
                    .ok()?
                    .root
            }
            Games::In(dir) => dir.join(gogid.to_string()),
        };
        root.join("launch.conf").is_file().then_some(root)
    }

    fn store_dir(&self, create: bool) -> anyhow::Result<Option<PrivateDir>> {
        PrivateDir::open(self.store.parent().unwrap_or(Path::new("")), create)
    }

    fn store_name(&self) -> String {
        self.store
            .file_name()
            .map_or_else(|| STORE.into(), |n| n.to_string_lossy().into_owned())
    }

    /// The store as it is; none is empty.
    fn read_store(&self, dir: &PrivateDir) -> Result<Stored, StoreError> {
        let raw = match dir.read_head(&self.store_name(), MAX_STORE + 1) {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(Stored::default()),
            Err(e) => return Err(StoreError::Io(e.kind().to_string())),
        };
        if raw.len() > MAX_STORE {
            return Err(StoreError::Bad("too large".into()));
        }
        serde_json::from_slice(&raw)
            .map_err(|e| StoreError::Bad(format!("not readable ({:?})", e.classify())))
    }

    /// Run `change` on the store under its lock, and write it when `change` says so. A
    /// store that can't be read is moved aside and nothing more is done, now or later,
    /// until that is removed: rebuilt from the launchers' files, it would hold every
    /// session again.
    #[cfg(test)]
    fn change<T>(
        &self,
        change: impl FnOnce(&mut Stored) -> anyhow::Result<(T, bool)>,
    ) -> anyhow::Result<T> {
        self.change_with(How::default(), change)
    }

    /// [`change`](Self::change), as `how` says.
    fn change_with<T>(
        &self,
        how: How,
        change: impl FnOnce(&mut Stored) -> anyhow::Result<(T, bool)>,
    ) -> anyhow::Result<T> {
        let Some(dir) = self.store_dir(true)? else {
            anyhow::bail!("{} could not be made", self.store.display());
        };
        let lock = dir.lock_file(&format!("{}.lock", self.store_name()))?;
        if how.wait {
            lock.lock()?;
        } else if let Err(e) = lock.try_lock() {
            return Err(match e {
                std::fs::TryLockError::WouldBlock => anyhow::Error::new(Busy),
                std::fs::TryLockError::Error(e) => e.into(),
            });
        }
        let bad = self.quarantined();
        if bad.symlink_metadata().is_ok() {
            anyhow::bail!(
                "the play sessions are not read while {} is there. {RECOVER}",
                bad.display()
            );
        }
        let mut stored = match self.read_store(&dir) {
            Ok(stored) => stored,
            // Not the file's fault: it stays, and the next ingest tries again.
            Err(StoreError::Io(why)) => anyhow::bail!("the sessions file can't be read: {why}"),
            Err(StoreError::Bad(why)) => match std::fs::rename(&self.store, &bad) {
                Ok(()) => anyhow::bail!(
                    "the sessions file is {why}: moved to {}. {RECOVER}",
                    bad.display()
                ),
                Err(e) => anyhow::bail!(
                    "the sessions file is {why}, and can't be moved: {}",
                    e.kind()
                ),
            },
        };
        let (out, write) = change(&mut stored)?;
        if write {
            let bytes = serde_json::to_vec(&stored)?;
            // Never written so large that the next read would move it aside.
            if bytes.len() > how.limit.min(MAX_STORE) {
                anyhow::bail!("the sessions file would be too large: not written");
            }
            dir.write_atomic(&self.store_name(), &bytes)?;
            if how.durable {
                dir.sync().map_err(Unsynced)?;
            }
        }
        Ok(out)
    }

    /// Every session ingested that this gogo can read, by `<gogid>/<run>`. Read only: a
    /// store that can't be read is said in the log and is empty here.
    pub fn all(&self) -> BTreeMap<String, Session> {
        self.snapshot().sessions
    }

    /// The sessions and the bases. Read only: a store that can't be read is said in
    /// the log and is empty here.
    pub fn snapshot(&self) -> Snapshot {
        let stored = match self.store_dir(false) {
            Ok(Some(dir)) => match self.read_store(&dir) {
                Ok(stored) => stored,
                Err(StoreError::Io(why) | StoreError::Bad(why)) => {
                    tracing::warn!("the sessions file is not used: {why}");
                    return Snapshot::default();
                }
            },
            _ => return Snapshot::default(),
        };
        Snapshot {
            sessions: stored
                .sessions
                .into_iter()
                .filter_map(|(k, v)| Some((k, serde_json::from_value(v).ok()?)))
                .collect(),
            bases: stored.base,
        }
    }

    /// Keep `base` as `account`'s base for `gogid`, or drop it (`None`). Nothing is
    /// written when it is already so.
    pub fn set_base(&self, account: u64, gogid: u64, base: Option<Base>) -> anyhow::Result<()> {
        let key = format!("{account}/{gogid}");
        self.change_with(How::default(), |stored| {
            let changed = match base {
                Some(base) => stored.base.insert(key, base) != Some(base),
                None => stored.base.remove(&key).is_some(),
            };
            Ok(((), changed))
        })
    }

    /// The gogids with a dir in the logs root; none when there is no root. An error
    /// when it can't be listed whole.
    fn logged_games(&self) -> std::io::Result<Vec<u64>> {
        let entries = match std::fs::read_dir(&self.logs) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut ids = Vec::new();
        for entry in entries {
            if let Some(id) = entry?.file_name().to_str().and_then(|n| n.parse().ok()) {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Read every set-up game's session file into gogo's state, from where the last
    /// read settled it: each session not there yet is added, once. `signed_in` is for a
    /// session whose start record names no account. `report`: whether reporting is on
    /// (§8.4). With it on, the first read marks where each file ends, and only what
    /// comes after is sent; with it off, the marks go and so does every session still
    /// waiting to be sent (D2). Sessions are otherwise never changed here.
    pub fn ingest(&self, signed_in: Signed, report: bool) -> anyhow::Result<Ingested> {
        self.ingest_with(signed_in, report, unix_now(), &launcher_alive)
    }

    fn ingest_with(
        &self,
        signed_in: Signed,
        report: bool,
        now: i64,
        alive: &dyn Fn(u32, &str) -> bool,
    ) -> anyhow::Result<Ingested> {
        let listed = self.logged_games();
        if let Err(e) = &listed {
            tracing::warn!("the play session folders can't be listed: {e}");
        }
        let games = listed.as_deref().unwrap_or_default().to_vec();
        if games.is_empty() && !report {
            return Ok(Ingested::default());
        }
        // A send's state changes always find room.
        let how = How {
            limit: MAX_STORE - SEND_ROOM,
            ..How::default()
        };
        self.change_with(how, |stored| {
            let mut found = Ingested::default();
            let mut marked = match (report, &listed) {
                // Marks of a partial listing would miss games: next time.
                (true, Err(_)) => false,
                (true, Ok(_)) => self.mark(stored, &games),
                (false, _) => unmark(stored),
            };
            let mut counted: Vec<Counted> =
                stored.sessions.values().filter_map(Counted::of).collect();
            let mut moved = false;
            for gogid in games {
                let cx = Context {
                    gogid,
                    signed_in,
                    now,
                    settle_orphans: false,
                    alive,
                };
                if let Some(next) =
                    self.ingest_game(stored, &mut counted, &mut found, cx, &mut marked)
                {
                    let g = stored.games.entry(gogid).or_default();
                    if (g.offset, g.file) != next {
                        (g.offset, g.file) = next;
                        moved = true;
                    }
                }
            }
            if found.capped {
                tracing::warn!("the play sessions are read in parts: the rest goes next time");
            }
            let write = found.new > 0 || moved || marked;
            Ok((found, write))
        })
    }

    /// Reporting is on: mark where each game's file ends unless the marks are there.
    /// `true` when they weren't. A new store has none, so a rebuilt one never sends
    /// what was in the files before (D5).
    fn mark(&self, stored: &mut Stored, games: &[u64]) -> bool {
        if stored.marks.is_some() {
            return false;
        }
        let marks = games
            .iter()
            .map(|&gogid| {
                let file = self.logs.join(gogid.to_string()).join(SESSIONS);
                let mark = match read_launcher_file(&file, ((0, 0), 0), 0) {
                    Ok(Some(read)) => Mark {
                        file: Some(read.file),
                        offset: read.len,
                    },
                    Ok(None) => Mark::default(),
                    // A file it won't read now is marked at its end when it does.
                    Err(_) => Mark {
                        file: Some((0, 0)),
                        offset: 0,
                    },
                };
                (gogid, mark)
            })
            .collect();
        stored.marks = Some(marks);
        true
    }

    /// One game's file, from its settled offset: its new offset and file id, or `None`
    /// when it wasn't read.
    fn ingest_game(
        &self,
        stored: &mut Stored,
        counted: &mut Vec<Counted>,
        found: &mut Ingested,
        mut cx: Context,
        marked: &mut bool,
    ) -> Option<(u64, (u64, u64))> {
        let gogid = cx.gogid;
        let root = self.game_root(gogid)?;
        let game = stored.games.get(&gogid).cloned().unwrap_or_default();
        let file = self.logs.join(gogid.to_string()).join(SESSIONS);
        let read = match read_launcher_file(&file, (game.file, game.offset), MAX_READ) {
            Ok(Some(read)) => read,
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!("game {gogid}'s session file is not read: {e}");
                return None;
            }
        };
        let parsed = parse(&read.raw);
        // A window full of one line with no end: past it, so the file goes on.
        let used = if parsed.used == 0 && read.raw.len() == MAX_READ {
            read.raw.len()
        } else {
            parsed.used
        };
        // Read to the end of the file, and every complete line looked at.
        // `>=`: the file may have grown since its length was taken.
        let to_end =
            read.from + read.raw.len() as u64 >= read.len && !read.raw[used..].contains(&b'\n');
        found.capped |= !to_end;
        cx.settle_orphans = to_end && read.still_since < cx.now - ORPHAN_AFTER;
        let install = install_id(&root);
        // Where sending begins in this file, while reporting is on.
        let send_from = stored.marks.as_mut().map(|marks| {
            let mark = marks.entry(gogid).or_insert_with(|| {
                // No file when reporting began: all of it is after.
                *marked = true;
                Mark::default()
            });
            match mark.file {
                Some(file) if file == read.file => {}
                None => {
                    mark.file = Some(read.file);
                    *marked = true;
                }
                // Another file than the one marked (replaced, restored): only what
                // comes after now is sent.
                Some(_) => {
                    *mark = Mark {
                        file: Some(read.file),
                        offset: read.len,
                    };
                    *marked = true;
                }
            }
            mark.offset
        });
        let mut first_open: Option<usize> = None;
        for start in &parsed.starts {
            let key = format!("{gogid}/{}", start.run);
            if stored.sessions.contains_key(&key) {
                continue;
            }
            // `<install id|->-…`: a run without an install id starts with `--`.
            let of = match start.run.strip_prefix("--") {
                Some(_) => "-",
                None => start.run.split('-').next().unwrap_or(""),
            };
            if of != install.as_deref().unwrap_or("-") {
                found.passed += 1;
                continue;
            }
            // Past the mark, and reporting was on when it started (D2): a mark alone
            // doesn't know of a time reporting was off with no read in between.
            let at = read.from + start.at as u64;
            let sendable =
                start.reporting == Some(true) && send_from.is_some_and(|from| at >= from);
            match outcome(&cx, start, parsed.ends.get(&start.run), counted, sendable) {
                Outcome::Kept(session) => {
                    if session.state.counts() {
                        counted.push(Counted {
                            gogid,
                            start: session.started,
                            secs: session.secs,
                        });
                    }
                    let Ok(value) = serde_json::to_value(&session) else {
                        continue;
                    };
                    stored.sessions.insert(key, value);
                    found.new += 1;
                }
                Outcome::Passed => found.passed += 1,
                Outcome::Open { live } => {
                    found.live += usize::from(live);
                    found.open += 1;
                    first_open.get_or_insert(start.at);
                }
            }
        }
        Some((read.from + first_open.unwrap_or(used) as u64, read.file))
    }
}

/// Is the launcher of a start record, process `pid` started at `start`, still running?
/// Each launcher says when it started as its system does.
fn launcher_alive(pid: u32, start: &str) -> bool {
    if cfg!(target_os = "macos") {
        crate::macapp::doctor::alive_since(pid, start.replace('_', " ").trim())
    } else {
        crate::linuxapp::game::alive_since(pid, start)
    }
}

/// Reporting is off: no marks, no carry, and nothing waits to be sent (D2). `true` when that
/// changed anything.
fn unmark(stored: &mut Stored) -> bool {
    let mut changed = stored.marks.take().is_some();
    // A carry is the rest of what was sent: none is sent while reporting is off, and a
    // carry from before would go with sessions it doesn't belong to.
    if !stored.carry.is_empty() {
        stored.carry.clear();
        changed = true;
    }
    for raw in stored.sessions.values_mut() {
        let Ok(mut session) = serde_json::from_value::<Session>(raw.clone()) else {
            continue;
        };
        if session.state == State::Pending {
            session.state = State::Skipped(Skip::ReportingOff);
            if let Ok(value) = serde_json::to_value(&session) {
                *raw = value;
                changed = true;
            }
        }
    }
    changed
}

/// The wall clock, Unix milliseconds.
pub fn unix_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The wall clock, Unix seconds.
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// How the store is changed.
#[derive(Debug, Clone, Copy)]
struct How {
    /// The most it is written at.
    limit: usize,
    /// Wait for the lock; else [`Busy`] when another holds it.
    wait: bool,
    /// The folder synced too, or an error: the change must be on disk.
    durable: bool,
}

impl Default for How {
    fn default() -> Self {
        Self {
            limit: MAX_STORE,
            wait: true,
            durable: false,
        }
    }
}

/// A durable change was written, but its folder couldn't be synced: it may not be on
/// disk yet.
#[derive(Debug, thiserror::Error)]
#[error("the play sessions' folder can't be synced: {0}")]
pub(crate) struct Unsynced(#[source] std::io::Error);

/// The store is being changed by another: try again later.
#[derive(Debug, thiserror::Error)]
#[error("the play sessions are busy")]
pub struct Busy;

/// Why the store can't be used.
enum StoreError {
    /// Reading it failed: nothing is wrong with the file itself.
    Io(String),
    /// It is too large or can't be parsed.
    Bad(String),
}

/// How to start again after the store was moved aside.
pub const RECOVER: &str = "No play session is read until it is removed: look at it, then \
    remove it, and the launchers' files are read again into a new one.";

/// What a read of a launcher's file gave.
struct LauncherRead {
    raw: Vec<u8>,
    /// Where the read began: the offset asked for, or 0 for another file or one now
    /// shorter.
    from: u64,
    /// The file read (device, inode).
    file: (u64, u64),
    /// The file's length.
    len: u64,
    /// When it last changed, Unix seconds.
    still_since: i64,
}

/// A file a launcher wrote, from byte `offset` of the file `of` (device, inode), up to
/// `max` bytes; from its start when it is another file or shorter now (the keys keep a
/// re-read session from being taken twice). `None` when there is none. Not through a
/// link, and only a regular file of this user's that no one else can write: the logs
/// dirs may be group-writable (umask 002), so they aren't held to the private dirs'
/// rules.
fn read_launcher_file(
    path: &Path,
    (of, offset): ((u64, u64), u64),
    max: usize,
) -> Result<Option<LauncherRead>, String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} (a link?)", e.kind())),
    };
    let meta = file.metadata().map_err(|e| e.kind().to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.uid() != rustix::process::geteuid().as_raw() {
        return Err("another user's file".into());
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "others can write it (mode {:o})",
            meta.mode() & 0o777
        ));
    }
    let len = meta.len();
    let file_id = (meta.dev(), meta.ino());
    let from = if file_id != of || offset > len {
        0
    } else {
        offset
    };
    file.seek(std::io::SeekFrom::Start(from))
        .map_err(|e| e.kind().to_string())?;
    let mut raw = Vec::new();
    file.take(max as u64)
        .read_to_end(&mut raw)
        .map_err(|e| e.kind().to_string())?;
    Ok(Some(LauncherRead {
        raw,
        from,
        file: file_id,
        len,
        still_since: meta.mtime(),
    }))
}

/// Why gogo won't read the session file at `path`, if it won't (for `doctor`); `None`
/// when it will, or there is none.
pub fn rejected(path: &Path) -> Option<String> {
    read_launcher_file(path, ((0, 0), 0), 0).err()
}

/// The install id of the game dir `root`, if it has a valid one.
fn install_id(root: &Path) -> Option<String> {
    let read = read_launcher_file(&root.join(INSTALL_ID), ((0, 0), 0), 128).ok()??;
    let id = String::from_utf8(read.raw).ok()?;
    let id = id.trim();
    valid_install_id(id).then(|| id.to_string())
}

/// Note the signed-in account for the launcher (§8.7): its GOG user id, no token, in
/// `<state_dir>/account-id`.
pub fn note_account(user_id: u64) -> anyhow::Result<()> {
    note_account_in(&crate::state::state_dir(), user_id)
}

/// Remove the note of [`note_account`], at a sign-out. No note is no error.
pub fn forget_account() -> anyhow::Result<()> {
    forget_account_in(&crate::state::state_dir())
}

/// [`note_account`] in `state_dir`, unless it holds that already.
pub fn note_account_in(state_dir: &Path, user_id: u64) -> anyhow::Result<()> {
    let Some(dir) = PrivateDir::open(state_dir, true)? else {
        anyhow::bail!("{} could not be made", state_dir.display());
    };
    let note = format!("{user_id}\n");
    if dir.read_head(ACCOUNT_FILE, 64).ok().flatten().as_deref() == Some(note.as_bytes()) {
        return Ok(());
    }
    dir.write_atomic(ACCOUNT_FILE, note.as_bytes())?;
    Ok(())
}

/// [`forget_account`] in `state_dir`.
pub fn forget_account_in(state_dir: &Path) -> anyhow::Result<()> {
    if let Some(dir) = PrivateDir::open(state_dir, false)? {
        dir.remove_file(ACCOUNT_FILE)?;
    }
    Ok(())
}

/// Give the game dir `root` its install id, unless it has one.
pub fn ensure_install_id(root: &Path) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if install_id(root).is_some() {
        return Ok(());
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let tmp = root.join(format!("{INSTALL_ID}.tmp"));
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .mode(0o644)
        .open(&tmp)?;
    file.write_all(format!("{id}\n").as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, root.join(INSTALL_ID))?;
    // Best effort: the id is there either way.
    let _ = std::fs::File::open(root).and_then(|d| d.sync_all());
    Ok(())
}

/// What the launcher takes as an install id: lowercase hex.
fn valid_install_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[path = "sessions/records.rs"]
mod records;
pub(crate) use records::RECORDS_SH;

#[path = "sessions/send.rs"]
mod send;
pub use send::{LATE, Reported};

#[cfg(test)]
#[path = "sessions/tests.rs"]
mod tests;
