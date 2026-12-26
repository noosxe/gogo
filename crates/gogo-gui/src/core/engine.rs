//! Reading gogo-core and shaping what it says into sources (design 25 §2). Every method
//! here runs on the runtime, never on the UI thread.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gogo::auth::sign_out::{self, Purged};
use gogo::auth::{Keep, OneRefresh, TokenProvider};
use gogo::config::Config;
use gogo::engine::FreeSpace;
use gogo::engine::select::{self, Filters};
use gogo::engine::task::Kind;
use gogo::gog::catalog::{Os, Product};
use gogo::gog::dlc::DlcInfo;
use gogo::gog::endpoints::Endpoints;
use gogo::gog::error::{ApiError, AuthError};
use gogo::gog::library::LibraryProduct;
use gogo::gog::overview::Overview;
use gogo::state::playtime::PlaytimeStore;
use gogo_contract::Value;
use gogo_gui_model::{ErrorView, Failures, Retry, SourceKey};
use tokio::sync::{OnceCell, watch};
use zeroize::Zeroizing;

use super::account::Account;
use super::browser;
use super::browser::Browser;
use super::download::Verdict;
use super::errors;
use super::folders;
use super::install::Pipelines;
use super::local::{Checks, Found, Installed, Local, Machine, Shelved, UnreadRecords, Unreadable};
use super::play::Launcher;
use super::playtime::{FileTurn, Playtimes};
use super::saves::{self, Cloud};
use super::text;
use super::values;
use super::values::{art, line, list, map, num, opt, os_word, str};

/// What the engine is made of; tests swap every part that reaches outside.
pub(crate) struct Parts {
    pub account: Arc<dyn Account>,
    pub local: Arc<dyn Local>,
    pub http: reqwest::Client,
    pub endpoints: Endpoints,
    /// The preferred installer language (config `gog.language`).
    pub language: String,
    pub download_dir: PathBuf,
    pub browser: Arc<dyn Browser>,
    pub launcher: Arc<dyn Launcher>,
    /// The configuration downloads run with; `download.dir` is [`Parts::download_dir`].
    pub config: Config,
    /// The `settings` source, as [`super::settings::rows`] makes it of `config`.
    pub settings: Value,
    /// The settings file, `settings.set` writes it and `settings.open_file` opens it.
    pub config_path: PathBuf,
    pub free_space: Arc<dyn FreeSpace>,
    /// The install pipelines.
    pub pipelines: Arc<dyn Pipelines>,
    /// GOG's cloud saves.
    pub cloud: Arc<dyn Cloud>,
    /// Where GOG's playtime of each game is kept between runs; `None` keeps it in
    /// memory only.
    pub playtime: Option<PlaytimeStore>,
    /// The play sessions the game launchers record, ingested after a game ends
    /// (`docs/24-gog-playtime.md` §8.5); `None` ingests nothing.
    pub sessions: Option<gogo::state::sessions::Sessions>,
    /// Whether play sessions can be sent: [`super::settings::SENDS_SESSIONS`], which
    /// tests set either way.
    pub sends_sessions: bool,
}

/// The owned games and what is set up of them.
struct Library {
    products: Vec<LibraryProduct>,
    machine: Machine,
}

/// Who is signed in, and their games.
struct Snapshot {
    username: Option<String>,
    signed_in: bool,
    library: Library,
    /// The title of the library's read failure, kept for `library.stats` until the
    /// next snapshot.
    library_error: Option<String>,
    /// What went wrong while reading, until a source takes it.
    failures: Mutex<Vec<ErrorView>>,
}

impl Snapshot {
    /// The first source to ask reports them: one screen, not one per source.
    fn take_failures(&self) -> Vec<ErrorView> {
        std::mem::take(&mut *lock(&self.failures))
    }
}

type Cell<T> = Arc<OnceCell<Arc<T>>>;

/// A snapshot, and whether it is being taken: a re-read of the records waits only for a
/// snapshot of its own cell, never one a forget left behind.
#[derive(Default)]
struct SnapshotCell {
    once: OnceCell<Arc<Snapshot>>,
    /// Reads taking it now.
    taking: AtomicUsize,
}

impl std::ops::Deref for SnapshotCell {
    type Target = OnceCell<Arc<Snapshot>>;

    fn deref(&self) -> &Self::Target {
        &self.once
    }
}

/// Counts a snapshot being taken, until it is taken or dropped half way.
struct Taking<'a>(&'a AtomicUsize);

impl<'a> Taking<'a> {
    fn new(count: &'a AtomicUsize) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Taking(count)
    }
}

impl Drop for Taking<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

type InstalledCell = Arc<OnceCell<Arc<Installed>>>;

/// The most whole pages kept. A page is read for a game that is opened, one at a time,
/// so this covers going back and forth among the last ones; at core's bounds on a page
/// they take about 10 MiB together.
pub(super) const PAGES_KEPT: usize = 32;

/// How long a page that could not be read is left alone before it is read again: on the
/// next request for that page or its pictures at least this long after the failure, and
/// not otherwise, so nothing retries on its own. A picture's own failure is stamped when
/// the art store gets the answer, so a retry can take up to about twice this.
pub(super) const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// A page, or the addresses of its pictures, read once; and when that failed.
struct Slot<T> {
    cell: Cell<Option<T>>,
    failed: OnceLock<Instant>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Slot {
            cell: Arc::default(),
            failed: OnceLock::new(),
        }
    }
}

impl<T> Slot<T> {
    /// A failed read that is due again at `now`. Compared as a deadline, so that a
    /// clock that is early cannot make it underflow.
    fn due(&self, now: Instant) -> bool {
        self.failed
            .get()
            .is_some_and(|at| at.checked_add(RETRY_AFTER).is_none_or(|due| due <= now))
    }
}

type Entry<T> = Arc<Slot<T>>;

/// What [`Engine::links`] reads from: the whole page when that is kept or being read,
/// else an entry of the pictures' addresses alone.
enum Source {
    Page(Entry<Overview>),
    Links(Entry<Links>),
}

/// The whole pages of the games last asked for, the oldest first.
#[derive(Default)]
struct Pages(VecDeque<(u64, Entry<Overview>)>);

impl Pages {
    /// The page of `id` if it is kept, or being read, and not a failure due again. It
    /// does not count as a use.
    fn kept(&self, id: u64, now: Instant) -> Option<Entry<Overview>> {
        let (_, slot) = self.0.iter().find(|(kept, _)| *kept == id)?;
        (!slot.due(now)).then(|| Arc::clone(slot))
    }

    /// The entry of `id`, which is now the last used. A failure due again is dropped
    /// for a new one.
    fn entry(&mut self, id: u64, now: Instant) -> Entry<Overview> {
        let at = self.0.iter().position(|(kept, _)| *kept == id);
        let slot = at
            .and_then(|at| self.0.remove(at))
            .map(|(_, slot)| slot)
            .filter(|slot| !slot.due(now))
            .unwrap_or_default();
        self.0.push_back((id, Arc::clone(&slot)));
        if self.0.len() > PAGES_KEPT {
            self.0.pop_front();
        }
        slot
    }
}

/// The addresses of a game's pictures: all that is kept of a page read for them alone,
/// as that is done for every game of the library.
pub(super) struct Links {
    pub(super) cover: Option<String>,
    pub(super) background: Option<String>,
}

impl Links {
    fn of(page: &Overview) -> Self {
        Links {
            cover: page.cover.clone(),
            background: page.background.clone(),
        }
    }
}

/// How far a sign-out is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SigningOut {
    No,
    /// The store has not answered yet: nothing is deleted.
    Clearing,
    /// The sign-in is gone.
    SignedOut,
}

pub(crate) struct Engine {
    pub(super) parts: Parts,
    /// The runtime store, which takes no lock of its own (#653): installs and prunes
    /// hold it alone, jobs that may provision a runtime share it.
    pub(super) store: Arc<tokio::sync::RwLock<()>>,
    /// The `settings` source as it stands.
    pub(super) settings: Mutex<Value>,
    /// Held while the settings file is read or written and what was read is applied,
    /// so that an older read is never applied after a newer one.
    settings_turn: Mutex<()>,
    /// Replaced by [`Engine::forget`], and by [`Engine::reread_records`] with fresher
    /// records.
    snapshot: Mutex<Arc<SnapshotCell>>,
    /// One re-read of the records at a time, so that the newest is the one kept.
    rereading: tokio::sync::Mutex<()>,
    /// The games set up here, read once for the library and the lists of them.
    /// Replaced by [`Engine::forget`] and [`Engine::forget_installed`].
    installed: Mutex<InstalledCell>,
    /// What the last doctor run found, per game.
    pub(super) checks: Mutex<BTreeMap<u64, Checks>>,
    /// Games asked to start whose launcher hasn't registered yet. Until it has,
    /// nothing but this says the game is on its way, so whatever would change the
    /// game's files or settings asks here too.
    starting: Mutex<HashSet<u64>>,
    /// What the last check of each game's downloads found, for this session.
    verified: Mutex<HashMap<u64, Verdict>>,
    /// The games' sources that failed and were said to: nothing more is said about a
    /// game until all of them read again.
    pub(super) unread: Mutex<BTreeSet<(u64, &'static str)>>,
    /// A doctor run is going.
    pub(super) checking: AtomicBool,
    /// An update check is going.
    pub(super) updating: AtomicBool,
    /// What the checks of this session found of newer builds, per game.
    pub(super) found: Mutex<HashMap<u64, Found>>,
    overviews: Mutex<Pages>,
    links: Mutex<HashMap<u64, Entry<Links>>>,
    /// What a test moved the clock on by.
    #[cfg(test)]
    skew: Mutex<Duration>,
    /// What GOG last said of each game's DLC.
    dlc_catalog: Mutex<HashMap<u64, DlcCatalog>>,
    /// What the cloud-save checks of this session found.
    pub(super) saves: Mutex<saves::Checks>,
    /// GOG's playtime of the games.
    pub(super) playtimes: Mutex<Playtimes>,
    /// The playtime file's turn: see [`FileTurn`].
    pub(super) playtime_turn: FileTurn,
    /// The play sessions as last read, and the send passes.
    pub(super) passes: super::playtime::Passes,
    /// `gameplay.report_sessions` as the settings file says now: the Settings switch
    /// and an edit of the file change it without a restart.
    reporting: AtomicBool,
    /// One token refresh at a time: gog-warp has no lock of its own.
    refresh: tokio::sync::Mutex<()>,
    /// What the last read of the account found.
    signed_in: AtomicBool,
    /// Why a sign-in could not be kept.
    cannot_sign_in: Mutex<Option<ErrorView>>,
    /// How far a sign-out is.
    signing_out: watch::Sender<SigningOut>,
    /// Counts the purges. Held while one deletes and while a cover is written, so
    /// that a fetch a purge overtook keeps nothing.
    purges: Arc<Mutex<u64>>,
    /// Counts the sign-outs: what a check began to read before one is dropped.
    account_epoch: AtomicU64,
    /// Where errors go that no source or action reports: the model's, once attached.
    failures: Mutex<Option<Failures>>,
    /// Counts the sign-ins, which, with `account_epoch`, tell one sign-in from the next.
    sign_ins: AtomicU64,
    /// The sign-in the user was told could not be saved; `None` when it was saved or
    /// nothing was said. Held while that is checked and said.
    unsaved_told: Mutex<Option<(u64, u64)>>,
}

/// A game's DLC as GOG lists them, with who owns which. What is installed is not in
/// it: that is read from this machine each time.
#[derive(Clone)]
struct DlcCatalog {
    infos: Vec<DlcInfo>,
    /// Not to be asked again yet.
    fresh: bool,
}

/// A source's value, and what to tell the user if it could not be read.
pub(crate) type Read = (Value, Vec<ErrorView>);

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait::async_trait]
impl Keep for Engine {
    async fn keep(&self) {
        self.persist().await;
    }
}

impl Engine {
    /// [`Parts::sends_sessions`].
    pub(super) fn sends_sessions(&self) -> bool {
        self.parts.sends_sessions
    }

    pub(crate) fn new(parts: Parts) -> Self {
        let reporting = AtomicBool::new(parts.config.gameplay.report_sessions);
        Engine {
            store: Arc::default(),
            settings: Mutex::new(parts.settings.clone()),
            settings_turn: Mutex::new(()),
            parts,
            snapshot: Mutex::default(),
            rereading: tokio::sync::Mutex::const_new(()),
            installed: Mutex::default(),
            checks: Mutex::default(),
            starting: Mutex::default(),
            verified: Mutex::default(),
            unread: Mutex::default(),
            checking: AtomicBool::new(false),
            updating: AtomicBool::new(false),
            found: Mutex::default(),
            overviews: Mutex::default(),
            links: Mutex::default(),
            #[cfg(test)]
            skew: Mutex::default(),
            dlc_catalog: Mutex::default(),
            saves: Mutex::default(),
            playtimes: Mutex::default(),
            playtime_turn: FileTurn::default(),
            passes: super::playtime::Passes::default(),
            reporting,
            refresh: tokio::sync::Mutex::new(()),
            signed_in: AtomicBool::new(false),
            cannot_sign_in: Mutex::new(None),
            signing_out: watch::Sender::new(SigningOut::No),
            purges: Arc::default(),
            account_epoch: AtomicU64::new(0),
            failures: Mutex::new(None),
            sign_ins: AtomicU64::new(0),
            unsaved_told: Mutex::new(None),
        }
    }

    pub(super) fn local(&self) -> Arc<dyn Local> {
        Arc::clone(&self.parts.local)
    }

    /// The configuration of the download context.
    pub(super) fn config(&self) -> &Config {
        &self.parts.config
    }

    /// Whether the play sessions are reported to GOG, as the settings say now.
    pub(super) fn reporting(&self) -> bool {
        self.reporting.load(Ordering::Acquire)
    }

    pub(super) fn set_reporting(&self, on: bool) {
        self.reporting.store(on, Ordering::Release);
    }

    pub(super) fn free_space(&self) -> Arc<dyn FreeSpace> {
        Arc::clone(&self.parts.free_space)
    }

    /// The signed-in session.
    pub(super) async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError> {
        self.parts.account.session().await
    }

    /// The settings file's turn: see [`Engine::settings_turn`]'s field.
    pub(super) fn settings_turn(&self) -> MutexGuard<'_, ()> {
        lock(&self.settings_turn)
    }

    /// The settings file.
    pub(super) fn config_path(&self) -> &std::path::Path {
        &self.parts.config_path
    }

    pub(super) fn download_dir(&self) -> &std::path::Path {
        &self.parts.download_dir
    }

    /// Mark `id` as starting; `false` if it is already.
    pub(super) fn begin_start(&self, id: u64) -> bool {
        // The game writes its saves from here on.
        self.forget_saves(id);
        lock(&self.starting).insert(id)
    }

    /// Whether any game is on its way to starting.
    pub(super) fn any_starting(&self) -> bool {
        !lock(&self.starting).is_empty()
    }

    pub(super) fn end_start(&self, id: u64) {
        lock(&self.starting).remove(&id);
    }

    /// Why nothing of `id` can be changed while it is starting.
    pub(super) fn refuse_starting(&self, id: u64) -> Result<(), ErrorView> {
        if lock(&self.starting).contains(&id) {
            return Err(ErrorView::usage(
                "The game is starting",
                "Try again once it has ended.",
            ));
        }
        Ok(())
    }

    pub(super) fn launcher(&self) -> Arc<dyn Launcher> {
        Arc::clone(&self.parts.launcher)
    }

    pub(super) fn pipelines(&self) -> Arc<dyn Pipelines> {
        Arc::clone(&self.parts.pipelines)
    }

    /// A current access token of whoever is signed in.
    pub(super) async fn access_token(&self) -> Result<String, AuthError> {
        // A job resumed while the sign-out waits for the keychain gets nothing.
        if self.signing_out() {
            return Err(AuthError::Unauthorized);
        }
        let Some(session) = self.parts.account.session().await? else {
            return Err(AuthError::Unauthorized);
        };
        let _one = self.refresh.lock().await;
        session.bearer().await
    }

    /// `session` as everything else that refreshes it takes turns with it.
    pub(super) fn one_refresh<'a>(&'a self, session: &'a dyn TokenProvider) -> OneRefresh<'a> {
        OneRefresh {
            inner: session,
            lock: &self.refresh,
            keeper: self,
        }
    }

    pub(super) fn cloud(&self) -> Arc<dyn Cloud> {
        Arc::clone(&self.parts.cloud)
    }

    /// The owned product ids; none when signed out.
    pub(super) async fn owned_ids(&self) -> Result<Vec<u64>, ApiError> {
        let Some(session) = self.parts.account.session().await? else {
            return Ok(Vec::new());
        };
        let bearer = self.bearer(session.as_ref()).await?;
        self.parts
            .endpoints
            .owned_ids(&self.parts.http, &bearer)
            .await
    }

    /// The `GameSummary` a job about `id` shows, from what was last read.
    pub(super) fn job_game(&self, id: u64, title: &str) -> Value {
        self.game_as(id, title, "downloading")
    }

    /// [`job_game`](Self::job_game) for a set-up.
    pub(super) fn setup_game(&self, id: u64, title: &str) -> Value {
        self.game_as(id, title, "setting_up")
    }

    fn game_as(&self, id: u64, title: &str, status: &str) -> Value {
        let cell = Arc::clone(&lock(&self.snapshot));
        let none = Machine::default();
        let machine = cell.get().map_or(&none, |s| &s.library.machine);
        let mut fields = summary(id, title, machine);
        for (name, value) in &mut fields {
            if *name == "status" {
                *value = str(status);
            }
        }
        record(fields)
    }

    pub(crate) fn signed_in(&self) -> bool {
        self.signed_in.load(Ordering::Acquire)
    }

    pub(crate) fn cannot_sign_in(&self) -> Option<ErrorView> {
        lock(&self.cannot_sign_in).clone()
    }

    /// The store address of the game `id`, if its slug is known.
    pub(super) async fn store_page(&self, id: u64) -> Option<String> {
        let snapshot = self.snapshot().await;
        let owned = snapshot.library.products.iter().find(|p| p.id == id);
        let slug = match owned.and_then(|p| p.slug.clone()) {
            Some(slug) => Some(slug),
            None => self.overview(id).await.as_ref().as_ref()?.slug.clone(),
        };
        browser::store_page(&slug?)
    }

    /// Open one of the app's own pages, at an address the app made.
    pub(super) fn open_page(&self, url: &str) -> Result<(), ErrorView> {
        if self.parts.browser.open(url) {
            Ok(())
        } else {
            Err(ErrorView::failed(
                "The page could not be opened",
                "No browser could be started.",
            ))
        }
    }

    /// Opens the sign-in page. `false` when no browser could be started.
    pub(crate) fn open_sign_in_page(&self) -> bool {
        self.parts
            .browser
            .open(&gogo::auth::browser::authorize_url())
    }

    pub(super) fn verdict(&self, id: u64) -> Option<Verdict> {
        let mut verified = lock(&self.verified);
        if verified.get(&id).is_some_and(|v| !v.current()) {
            verified.remove(&id);
        }
        verified.get(&id).cloned()
    }

    pub(super) fn set_verdict(&self, id: u64, verdict: Verdict) {
        lock(&self.verified).insert(id, verdict);
    }

    /// Drop what was found of `id`'s files: they may have changed.
    pub(super) fn forget_verdict(&self, id: u64) {
        lock(&self.verified).remove(&id);
    }

    pub(super) fn http(&self) -> reqwest::Client {
        self.parts.http.clone()
    }

    /// The systems the last library listing names, for the games in `machine` whose
    /// installers no cached catalog entry says.
    pub(super) fn add_listed(&self, machine: &mut Machine) {
        let cell = Arc::clone(&lock(&self.snapshot));
        if let Some(snapshot) = cell.get() {
            listed_platforms(machine, &snapshot.library.products);
        }
    }

    /// [`job_game`](Self::job_game) with the status the game really has.
    pub(super) fn plain_game(&self, id: u64, title: &str) -> Value {
        let cell = Arc::clone(&lock(&self.snapshot));
        let none = Machine::default();
        let machine = cell.get().map_or(&none, |s| &s.library.machine);
        record(summary(id, title, machine))
    }

    /// Open `which` folder of the game `id`. Call it off the runtime's workers.
    pub(super) fn open_folder(&self, id: u64, which: folders::Which) -> Result<(), ErrorView> {
        let dir = folders::find(id, which, &self.parts.download_dir)?
            .ok_or_else(|| folders::missing(which))?;
        if self.parts.browser.open_dir(&dir) {
            Ok(())
        } else {
            Err(ErrorView::failed(
                "The folder could not be opened",
                "No file manager could be started.",
            ))
        }
    }

    /// Exchange `code` for a session, and drop what was read without one.
    pub(crate) async fn sign_in(&self, code: Zeroizing<String>) -> Result<(), ErrorView> {
        self.parts
            .account
            .login(code)
            .await
            .map_err(|e| errors::view("Sign-in failed", &e))?;
        self.signed_in.store(true, Ordering::Release);
        self.sign_ins.fetch_add(1, Ordering::AcqRel);
        self.forget_all_saves();
        lock(&self.dlc_catalog).clear();
        // It may be another account.
        self.forget_playtime().await;
        self.forget();
        Ok(())
    }

    pub(super) fn signing_out(&self) -> bool {
        *self.signing_out.borrow() != SigningOut::No
    }

    /// Claim the one sign-out; `false` while one is going.
    pub(super) fn start_sign_out(&self) -> bool {
        self.signing_out.send_if_modified(|phase| {
            let free = *phase == SigningOut::No;
            if free {
                *phase = SigningOut::Clearing;
            }
            free
        })
    }

    pub(super) fn end_sign_out(&self) {
        self.signing_out.send_replace(SigningOut::No);
    }

    /// Wait for a sign-out under way, so that closing the app doesn't cut its purge
    /// short. A store that hasn't answered within `unanswered` is given up on: a
    /// keychain nobody answers must not keep the app running, and nothing has been
    /// deleted yet.
    pub(super) async fn finish_sign_out(&self, unanswered: Duration) {
        let mut phase = self.signing_out.subscribe();
        let answered = phase.wait_for(|&p| p != SigningOut::Clearing);
        if tokio::time::timeout(unanswered, answered).await.is_err() {
            tracing::warn!("the token store didn't answer the sign-out in time");
            return;
        }
        // The sender lives as long as `self`.
        let _ = phase.wait_for(|&p| p == SigningOut::No).await;
    }

    /// The purges so far, to give to [`purges`](Self::purges)' holder later.
    pub(super) fn purge_count(&self) -> u64 {
        *lock(&self.purges)
    }

    pub(super) fn purges(&self) -> Arc<Mutex<u64>> {
        Arc::clone(&self.purges)
    }

    /// Changes with every sign-out.
    pub(super) fn account_epoch(&self) -> u64 {
        self.account_epoch.load(Ordering::Acquire)
    }

    /// Remove the stored sign-in, delete what the purge lists if `purge`, and drop
    /// what was read for the account. What could not be deleted is returned. When the
    /// sign-in can't be removed, nothing is deleted or dropped.
    pub(super) async fn sign_out(
        &self,
        purge: bool,
    ) -> Result<Vec<(Purged, std::io::Error)>, AuthError> {
        self.parts.account.sign_out().await?;
        self.signing_out.send_if_modified(|phase| {
            let claimed = *phase == SigningOut::Clearing;
            if claimed {
                *phase = SigningOut::SignedOut;
            }
            claimed
        });
        self.account_epoch.fetch_add(1, Ordering::AcqRel);
        self.signed_in.store(false, Ordering::Release);
        let mut left = Vec::new();
        if purge {
            let purges = self.purges();
            let deleting = tokio::task::spawn_blocking(move || {
                let mut count = lock(&purges);
                let failed = sign_out::purge();
                // After, so that a cover asked for meanwhile is not kept either.
                *count += 1;
                failed
            });
            match deleting.await {
                Ok(failed) => left = failed,
                Err(_) => left = vec![(Purged::DownloadRecords, std::io::Error::other("stopped"))],
            }
        }
        self.forget_all_saves();
        lock(&self.checks).clear();
        lock(&self.verified).clear();
        lock(&self.found).clear();
        // What the account owns is in it.
        lock(&self.dlc_catalog).clear();
        self.forget_playtime().await;
        self.forget();
        Ok(left)
    }

    /// Drop what was read, so that the next read asks again.
    pub(crate) fn forget(&self) {
        *lock(&self.snapshot) = Arc::default();
        self.forget_installed();
        *lock(&self.overviews) = Pages::default();
        lock(&self.links).clear();
        // Kept, to show if asking again fails.
        for catalog in lock(&self.dlc_catalog).values_mut() {
            catalog.fresh = false;
        }
        lock(&self.unread).clear();
    }

    /// Drop the games read as set up here: the CLI changes them behind the app's back.
    pub(crate) fn forget_installed(&self) {
        *lock(&self.installed) = Arc::default();
    }

    /// Read this machine's download records into the library again, after a download
    /// changed them. What GOG said and the games set up here are kept: a download
    /// changes neither. A snapshot being taken is waited for, as it may have read the
    /// records before the download wrote them; with none taken or being taken, nothing
    /// is read, and GOG is never asked. `true` when the library holds the records now.
    pub(crate) async fn reread_records(&self) -> bool {
        // One at a time: a later re-read read later records, and must be the one kept.
        let _one = self.rereading.lock().await;
        let cell = Arc::clone(&lock(&self.snapshot));
        if !cell.initialized() && cell.taking.load(Ordering::Acquire) == 0 {
            return false;
        }
        let old = self.snapshot_in(&cell).await;
        let ids = old.library.products.iter().map(|p| p.id).collect();
        // Unread: what the library holds stays, and the next refresh says why.
        let Ok(mut machine) = self.records(ids).await else {
            return false;
        };
        listed_platforms(&mut machine, &old.library.products);
        machine.built = old.library.machine.built.clone();
        let mut current = lock(&self.snapshot);
        // Forgotten meanwhile: the next read is a whole one.
        if !Arc::ptr_eq(&current, &cell) {
            return false;
        }
        let fresh = Snapshot {
            username: old.username.clone(),
            signed_in: old.signed_in,
            library: Library {
                products: old.library.products.clone(),
                machine,
            },
            library_error: old.library_error.clone(),
            // Not said yet: still to be said.
            failures: Mutex::new(old.take_failures()),
        };
        *current = Arc::new(SnapshotCell {
            once: OnceCell::new_with(Some(Arc::new(fresh))),
            taking: AtomicUsize::new(0),
        });
        true
    }

    pub(crate) async fn persist(&self) {
        // The sign-in is on its way out, and closing the app must not wait here on
        // a store that doesn't answer the sign-out.
        if self.signing_out() {
            return;
        }
        let account = self.account();
        let saved = self.parts.account.persist().await;
        // A sign-out or sign-in meanwhile: that save is not the user's concern now.
        let current = || !self.signing_out() && self.account() == account;
        if !current() {
            return;
        }
        let mut told = lock(&self.unsaved_told);
        match saved {
            Ok(()) => *told = None,
            Err(e) => {
                tracing::warn!(
                    "{}",
                    errors::log_line(&errors::view("The sign-in was not kept", &e).message)
                );
                // Every later save tries again: the user is told once, until one works.
                // Checked again here, so that it doesn't slip in as a sign-out starts.
                if *told != Some(account) && current() && self.report(unsaved(&e)) {
                    *told = Some(account);
                }
            }
        }
    }

    /// Which sign-in this is: it changes with every sign-out and sign-in.
    pub(super) fn account(&self) -> (u64, u64) {
        (self.account_epoch(), self.sign_ins.load(Ordering::Acquire))
    }

    /// Hand the model's error queue to the engine, for what nothing else reports.
    pub(crate) fn attach(&self, failures: Failures) {
        *lock(&self.failures) = Some(failures);
    }

    /// Take the error queue back, as before [`attach`](Self::attach).
    #[cfg(test)]
    pub(crate) fn detach(&self) -> Option<Failures> {
        lock(&self.failures).take()
    }

    /// Whether `error` is on its way to the user.
    fn report(&self, error: ErrorView) -> bool {
        lock(&self.failures)
            .as_ref()
            .is_some_and(|failures| failures.report(error))
    }

    async fn bearer(&self, session: &dyn TokenProvider) -> Result<String, ApiError> {
        let _one = self.refresh.lock().await;
        Ok(session.bearer().await?)
    }

    /// A product's public page, read once while it is among the [`PAGES_KEPT`] last
    /// asked for. `None` when it could not be read.
    pub(crate) async fn overview(&self, id: u64) -> Arc<Option<Overview>> {
        let slot = lock(&self.overviews).entry(id, self.now());
        self.page_in(id, &slot).await
    }

    /// The time, which a test can move on.
    pub(super) fn now(&self) -> Instant {
        #[cfg(test)]
        {
            Instant::now() + *lock(&self.skew)
        }
        #[cfg(not(test))]
        {
            Instant::now()
        }
    }

    /// Move the clock on, for the tests of what waits for a time.
    #[cfg(test)]
    pub(super) fn advance(&self, by: Duration) {
        *lock(&self.skew) += by;
    }

    /// The picture addresses of a product's page, taken from the whole page when that is
    /// kept; otherwise the page is read and only they are kept. `None` when it could not
    /// be read.
    pub(super) async fn links(&self, id: u64) -> Arc<Option<Links>> {
        let now = self.now();
        // Looked for and made under both locks, so that a page being made by `overview`
        // is either seen here or made after this: one read is not made twice between
        // the look and the making. Only this takes both, always in this order.
        let source = {
            let pages = lock(&self.overviews);
            match pages.kept(id, now) {
                Some(page) => Source::Page(page),
                None => {
                    let mut links = lock(&self.links);
                    // A failure due again is dropped, not kept beside the new read.
                    if links.get(&id).is_some_and(|slot| slot.due(now)) {
                        links.remove(&id);
                    }
                    Source::Links(Arc::clone(links.entry(id).or_default()))
                }
            }
        };
        let slot = match source {
            Source::Links(slot) => slot,
            Source::Page(page) => {
                let page = self.page_in(id, &page).await;
                return Arc::new(page.as_ref().as_ref().map(Links::of));
            }
        };
        let read = slot.cell.get_or_init(|| async {
            let links = self.read_page(id).await.as_ref().map(Links::of);
            if links.is_none() {
                let _ = slot.failed.set(self.now());
            }
            Arc::new(links)
        });
        Arc::clone(read.await)
    }

    async fn page_in(&self, id: u64, slot: &Slot<Overview>) -> Arc<Option<Overview>> {
        let read = slot.cell.get_or_init(|| async {
            let page = self.read_page(id).await;
            if page.is_none() {
                let _ = slot.failed.set(self.now());
            }
            Arc::new(page)
        });
        Arc::clone(read.await)
    }

    async fn read_page(&self, id: u64) -> Option<Overview> {
        let read = self.parts.endpoints.overview(&self.parts.http, id).await;
        if let Err(e) = &read {
            tracing::warn!(
                "{}",
                errors::log_line(&errors::view("A game's page could not be read", e).message)
            );
        }
        read.ok()
    }

    /// The games whose whole page is kept, and how many have only their pictures'
    /// addresses kept.
    #[cfg(test)]
    pub(super) fn pages_kept(&self) -> (Vec<u64>, usize) {
        let whole = lock(&self.overviews).0.iter().map(|(id, _)| *id).collect();
        (whole, lock(&self.links).len())
    }

    async fn snapshot(&self) -> Arc<Snapshot> {
        let cell = Arc::clone(&lock(&self.snapshot));
        self.snapshot_in(&cell).await
    }

    /// The snapshot of `cell`, taken now unless it has been or is being taken.
    async fn snapshot_in(&self, cell: &SnapshotCell) -> Arc<Snapshot> {
        let taken = cell.get_or_init(|| async {
            let _taking = Taking::new(&cell.taking);
            Arc::new(self.take_snapshot().await)
        });
        Arc::clone(taken.await)
    }

    async fn take_snapshot(&self) -> Snapshot {
        let mut failures = Vec::new();
        let mut cannot = None;
        let session = match self.parts.account.session().await {
            Ok(session) => session,
            Err(e) => {
                let view = errors::view("The sign-in could not be read", &e);
                failures.push(view.clone());
                cannot = Some(view);
                None
            }
        };
        self.signed_in.store(session.is_some(), Ordering::Release);
        if session.is_none() && cannot.is_none() {
            let account = Arc::clone(&self.parts.account);
            cannot = tokio::task::spawn_blocking(move || account.probe())
                .await
                .ok()
                .and_then(Result::err)
                .map(|e| errors::view("A sign-in could not be kept here", &e));
        }
        *lock(&self.cannot_sign_in) = cannot;
        let mut username = None;
        let mut products = Vec::new();
        let mut library_error = None;
        if let Some(session) = &session {
            match self.owned_games(session.as_ref()).await {
                Ok(games) => products = games,
                Err(e) => {
                    let view = errors::view("The library could not be read", &e)
                        .with_retry(Retry::new("library.refresh"));
                    library_error = Some(view.title.clone());
                    failures.push(view);
                }
            }
            match self.parts.account.username(session.as_ref()).await {
                Ok(name) => username = name,
                // The name is a nicety: no screen for it.
                Err(e) => tracing::warn!(
                    "{}",
                    errors::log_line(&errors::view("The user name could not be read", &e).message)
                ),
            }
        }
        let ids = products.iter().map(|p| p.id).collect();
        let (mut machine, unread) = self.records_or_none(ids).await;
        failures.extend(unread);
        listed_platforms(&mut machine, &products);
        machine.built = match self.installed().await {
            Ok(installed) => (*installed).clone(),
            Err(e) => {
                let view = unread_installed(&e);
                // The library's own failure is the one the page says.
                library_error.get_or_insert_with(|| view.title.clone());
                failures.push(view);
                Installed::new()
            }
        };
        Snapshot {
            username,
            signed_in: session.is_some(),
            library: Library { products, machine },
            library_error,
            failures: Mutex::new(failures),
        }
    }

    async fn owned_games(
        &self,
        session: &dyn TokenProvider,
    ) -> Result<Vec<LibraryProduct>, ApiError> {
        let bearer = self.bearer(session).await?;
        self.parts
            .endpoints
            .list_games(&self.parts.http, &bearer)
            .await
    }

    /// The title `id` has in the library, if that has been read.
    pub(super) fn known_title(&self, id: u64) -> Option<String> {
        let cell = Arc::clone(&lock(&self.snapshot));
        let products = &cell.get()?.library.products;
        products
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.title.clone())
    }

    /// The games set up here, as last read. A read that failed is not kept.
    pub(super) async fn installed(&self) -> Result<Arc<Installed>, Unreadable> {
        let cell = Arc::clone(&lock(&self.installed));
        cell.get_or_try_init(|| async { self.read_installed().await.map(Arc::new) })
            .await
            .map(Arc::clone)
    }

    async fn read_installed(&self) -> Result<Installed, Unreadable> {
        let local = Arc::clone(&self.parts.local);
        let mut installed = tokio::task::spawn_blocking(move || local.installed())
            .await
            .unwrap_or(Err(Unreadable))?;
        self.with_found(&mut installed);
        Ok(installed)
    }

    pub(super) async fn check(&self, id: u64, linux: bool, signed_in: bool) -> Option<Checks> {
        let local = Arc::clone(&self.parts.local);
        tokio::task::spawn_blocking(move || local.doctor(id, linux, signed_in))
            .await
            .ok()
            .flatten()
    }

    pub(super) async fn shelf(&self, renderers: bool) -> Vec<Shelved> {
        let local = Arc::clone(&self.parts.local);
        tokio::task::spawn_blocking(move || local.shelf(renderers))
            .await
            .unwrap_or_default()
    }

    /// What the download records and caches say about `ids`. Without the download
    /// records it can't say what is downloaded, so it is an error, not a machine with
    /// nothing downloaded.
    pub(super) async fn records(&self, ids: Vec<u64>) -> Result<Machine, ErrorView> {
        let local = Arc::clone(&self.parts.local);
        tokio::task::spawn_blocking(move || local.read(&ids))
            .await
            .unwrap_or(Err(UnreadRecords))
            .map_err(|e| unread_records(&e))
    }

    /// [`Engine::records`] for a page that is better listed without what was
    /// downloaded than not at all: an empty machine, and why it is.
    pub(super) async fn records_or_none(&self, ids: Vec<u64>) -> (Machine, Option<ErrorView>) {
        match self.records(ids).await {
            Ok(machine) => (machine, None),
            Err(view) => (Machine::default(), Some(view)),
        }
    }

    /// The games set up here, read now, for what has no use for the download records:
    /// they being unreadable is no reason for it to fail.
    pub(super) async fn here_installed(&self) -> Result<Arc<Installed>, ErrorView> {
        self.installed().await.map_err(|e| unread_installed(&e))
    }

    /// The games set up here as a machine, about `ids`. Without the install records
    /// the machine can't say what is installed, so it is an error, not a machine with
    /// nothing installed. The download records are no part of it.
    async fn machine(&self) -> Result<Machine, ErrorView> {
        let built = self
            .read_installed()
            .await
            .map_err(|e| unread_installed(&e))?;
        Ok(Machine {
            built,
            ..Machine::default()
        })
    }

    pub(super) async fn detail(&self, id: u64) -> Result<Option<Product>, ApiError> {
        let Some(session) = self.parts.account.session().await? else {
            return Ok(None);
        };
        let bearer = self.bearer(session.as_ref()).await?;
        let product = self
            .parts
            .endpoints
            .detail(&self.parts.http, &bearer, id)
            .await?;
        Ok(Some(product))
    }

    /// The value of `key`. A source this version reads nothing for, and one that
    /// could not be read, gets [`values::nothing`], so no screen waits for ever.
    pub(crate) async fn read(&self, key: &SourceKey) -> Read {
        let name = key.name();
        // The product a `game…` source is about; anything else is no product.
        let id: Option<u64> = key.args().first().and_then(|a| a.parse().ok());
        match (name, id) {
            ("app", _) => (values::app(), Vec::new()),
            ("account", _) => {
                let s = self.snapshot().await;
                (
                    values::account(s.signed_in, s.username.as_deref()),
                    s.take_failures(),
                )
            }
            ("library", _) => {
                let s = self.snapshot().await;
                (library(&s.library), s.take_failures())
            }
            ("library.stats", _) => {
                let s = self.snapshot().await;
                (
                    stats(&s.library, s.library_error.as_deref()),
                    s.take_failures(),
                )
            }
            ("apps", _) => or_nothing(name, APPS_UNREAD, self.apps().await),
            ("updates", _) => or_nothing(name, APPS_UNREAD, self.updates().await),
            ("runtimes", _) => self.catalog(false).await,
            ("renderers", _) => self.catalog(true).await,
            ("settings", _) => (lock(&self.settings).clone(), Vec::new()),
            ("doctor.all", _) => or_nothing(name, APPS_UNREAD, self.doctor_all().await),
            ("game", Some(id)) => self.game(id).await,
            ("game.doctor", Some(id)) => (self.game_doctor(id).await, Vec::new()),
            ("game.runner", Some(id)) => self.runner(id).await,
            ("game.saves", Some(id)) => self.saves(id).await,
            ("game.env", Some(id)) => self.env(id).await,
            ("game.snapshots", Some(id)) => self.snapshots(id).await,
            ("game.exes", Some(id)) => self.exes(id).await,
            ("game.compat", Some(id)) => self.compat(id).await,
            ("game.builds", Some(id)) => {
                let os = key.args().get(1).map(String::as_str);
                or_nothing(
                    name,
                    "The builds could not be read",
                    self.builds(id, os).await,
                )
            }
            ("game.dlc", Some(id)) => {
                or_nothing(name, "The DLC could not be read", self.dlc(id).await)
            }
            ("game.files", Some(id)) => {
                or_nothing(name, "The files could not be read", self.files(id).await)
            }
            _ => (values::nothing(name), Vec::new()),
        }
    }

    async fn game(&self, id: u64) -> Read {
        let snapshot = self.snapshot().await;
        let overview = self.overview(id).await;
        let mut machine = snapshot.library.machine.clone();
        let owned = snapshot.library.products.iter().find(|p| p.id == id);
        // The CLI builds and removes games behind the app's back.
        let mut unread_records_seen = None;
        let installed = match owned {
            None => {
                let (records, unread) = self.records_or_none(vec![id]).await;
                machine = records;
                unread_records_seen = unread;
                self.read_installed().await.map(std::sync::Arc::new)
            }
            Some(_) => self.installed().await,
        };
        // Taken after the last wait: a read dropped half way leaves them to the next.
        let mut failures = snapshot.take_failures();
        if let Some(view) = unread_records_seen
            && !failures.contains(&view)
        {
            failures.push(view);
        }
        match installed {
            Ok(installed) => {
                machine.built = (*installed).clone();
                // Read now after all: the snapshot's failure is no longer so.
                failures.retain(|f| f.title != APPS_UNREAD);
            }
            Err(e) => {
                let view = unread_installed(&e);
                if !failures.contains(&view) {
                    failures.push(view);
                }
            }
        }
        let page = overview.as_ref().as_ref();
        let title = owned
            .map(|p| p.title.clone())
            .or_else(|| page.and_then(|o| o.title.clone()))
            .unwrap_or_else(|| id.to_string());
        let played = self.playtime(id);
        (game(id, &title, owned, page, &machine, played), failures)
    }

    async fn builds(&self, id: u64, os: Option<&str>) -> Result<Value, ErrorView> {
        let title = "The builds could not be read";
        // One listing, of the system asked for. GOG lists builds of Windows and macOS
        // only: any other system has none.
        let Some(mac) = builds_for(os) else {
            return Ok(Value::List(Vec::new()));
        };
        let session = self.parts.account.session().await;
        let Some(session) = session.map_err(|e| errors::view(title, &e))? else {
            return Ok(Value::List(Vec::new()));
        };
        // Refresh under the lock before gog-warp's own calls.
        self.bearer(session.as_ref())
            .await
            .map_err(|e| errors::view(title, &e))?;
        let builds =
            gogo::gog::builds_report::list(session.as_ref(), id, mac, &self.parts.language)
                .await
                .map_err(|e| errors::view(title, &e))?;
        let machine = self.machine().await?;
        let here = machine
            .built
            .get(&id)
            .and_then(|b| b.installed_build.as_ref())
            .map(|(_, build_id)| build_id.as_str());
        Ok(list(builds.iter().map(|b| {
            map([
                ("version", line(&b.entry.version)),
                ("build_id", line(&b.entry.build_id)),
                ("date", Value::Num(b.entry.published.as_second() as f64)),
                ("size", num(b.download_size.unwrap_or(0))),
                ("generation", num(u64::from(b.entry.generation))),
                ("legacy", Value::Bool(b.entry.generation == 1)),
                ("newest", Value::Bool(b.newest)),
                (
                    "this_machine",
                    Value::Bool(here == Some(b.entry.build_id.as_str())),
                ),
            ])
        })))
    }

    /// The DLC GOG lists for `id`, asked once until [`forget`](Self::forget). When
    /// asking again fails, what it said before stays.
    async fn dlc_catalog(&self, id: u64) -> Result<Vec<DlcInfo>, ErrorView> {
        let title = "The DLC could not be read";
        let before = lock(&self.dlc_catalog).get(&id).cloned();
        if let Some(catalog) = &before
            && catalog.fresh
        {
            return Ok(catalog.infos.clone());
        }
        let epoch = self.account_epoch();
        let asked: Result<Vec<DlcInfo>, ApiError> = async {
            let Some(product) = self.detail(id).await? else {
                return Ok(Vec::new());
            };
            if product.expanded_dlcs.is_empty() {
                return Ok(Vec::new());
            }
            let owned = self.owned_ids().await?;
            Ok(gogo::gog::dlc::installer_infos(
                &product.expanded_dlcs,
                &owned,
                &self.parts.language,
            ))
        }
        .await;
        // What is kept from before a failed read is shown, but not taken as read: the
        // next ask goes to GOG again.
        let (infos, fresh) = match (asked, before) {
            (Ok(infos), _) => (infos, true),
            (Err(e), Some(before)) => {
                tracing::warn!(
                    "{title} again: {}",
                    errors::log_line(&errors::view(title, &e).message)
                );
                (before.infos, false)
            }
            (Err(e), None) => return Err(errors::view(title, &e)),
        };
        let mut kept = lock(&self.dlc_catalog);
        // A sign-out meanwhile: nothing of the account is kept.
        if self.account_epoch() == epoch {
            kept.insert(
                id,
                DlcCatalog {
                    infos: infos.clone(),
                    fresh,
                },
            );
        }
        Ok(infos)
    }

    async fn dlc(&self, id: u64) -> Result<Value, ErrorView> {
        let infos = self.dlc_catalog(id).await?;
        if infos.is_empty() {
            return Ok(Value::List(Vec::new()));
        }
        let machine = self.machine().await?;
        let installed = machine.built.get(&id).map(|b| b.dlcs.clone());
        Ok(list(infos.iter().map(|d| {
            let here = installed.as_ref().is_some_and(|ids| ids.contains(&d.id));
            map([
                ("id", str(d.id.to_string())),
                ("title", line(&d.title)),
                ("owned", Value::Bool(d.owned)),
                ("installed", Value::Bool(here)),
                ("download_size", num(d.download_size.unwrap_or(0))),
                ("disk_size", num(d.disk_size.unwrap_or(0))),
                ("in_this_build", Value::Bool(d.in_build)),
            ])
        })))
    }

    async fn files(&self, id: u64) -> Result<Value, ErrorView> {
        let title = "The files could not be read";
        let Some(product) = self.detail(id).await.map_err(|e| errors::view(title, &e))? else {
            return Ok(Value::List(Vec::new()));
        };
        let filters = Filters {
            os: None,
            language: None,
            kinds: vec![
                Kind::Installer,
                Kind::Patch,
                Kind::BonusContent,
                Kind::LanguagePack,
            ],
            with_dlcs: false,
            only_dlcs: None,
        };
        let tasks = select::for_product(&product, &filters, &self.parts.download_dir);
        // Only the download records: what is installed is no part of this tab.
        let machine = self.records(vec![id]).await?;
        let verdict = self.verdict(id);
        Ok(list(tasks.iter().map(|t| {
            let kind = match t.kind {
                Kind::Installer => "installer",
                Kind::Patch => "patch",
                Kind::BonusContent => "extra",
                Kind::LanguagePack => "lang_pack",
            };
            let lang = t.entry.language_full.as_deref();
            let downloaded =
                machine
                    .downloaded
                    .contains(&(t.product_id, t.dlc_id, t.file.id.clone()));
            map([
                ("kind", str(kind)),
                ("os", os_word(t.entry.os.unwrap_or(Os::Windows))),
                (
                    "lang",
                    line(lang.or(t.entry.language.as_deref()).unwrap_or_default()),
                ),
                ("name", line(t.entry.name.as_deref().unwrap_or(&t.file.id))),
                ("size", num(t.file.size)),
                ("downloaded", Value::Bool(downloaded)),
                // Only a check of this session says: nothing records one.
                (
                    "verified",
                    verdict
                        .as_ref()
                        .and_then(|v| v.of(t.dlc_id, &t.file.id))
                        .map_or(Value::Null, Value::Bool),
                ),
            ])
        })))
    }
}

const APPS_UNREAD: &str = "The installed games could not be read";
const RECORDS_UNREAD: &str = "The download records could not be read";

/// What the user is told when a refreshed sign-in could not be saved. Its words are
/// the app's own: a store's error can name a file or carry the keyring's text.
fn unsaved(e: &AuthError) -> ErrorView {
    let message = match e {
        AuthError::Store(_) => "The token store did not take the refreshed sign-in.",
        _ => "The refreshed sign-in could not be prepared for saving.",
    };
    ErrorView::new(
        "Auth",
        "The sign-in could not be saved",
        message,
        "You stay signed in until you quit. The app keeps trying to save it; if the \
         token store still can't take it, you'll have to sign in again at the next launch.",
        "3",
    )
}

/// What the user is told when the install records can't be read. Try again reads
/// them again with everything else.
pub(super) fn unread_installed(e: &Unreadable) -> ErrorView {
    errors::view(APPS_UNREAD, e).with_retry(Retry::new("library.refresh"))
}

/// What the user is told when the download records can't be read. Try again reads
/// them again with everything else.
pub(super) fn unread_records(e: &UnreadRecords) -> ErrorView {
    errors::view(RECORDS_UNREAD, e).with_retry(Retry::new("library.refresh"))
}

/// Whether the builds of `os` are the macOS ones (`Some(true)`) or the Windows ones, and
/// `None` for a system GOG lists no builds for. Without `os`, Windows: what a
/// compatibility app runs, on either system.
pub(super) fn builds_for(os: Option<&str>) -> Option<bool> {
    match os {
        None | Some("windows") => Some(false),
        Some("mac") => Some(true),
        Some(_) => None,
    }
}

fn or_nothing(source: &str, title: &str, read: Result<Value, ErrorView>) -> Read {
    match read {
        Ok(value) => (value, Vec::new()),
        Err(error) => {
            tracing::warn!("{title}: {}", errors::log_line(&error.message));
            (values::nothing(source), vec![error])
        }
    }
}

/// The systems the library listing names, for each of `products` whose installers
/// no cached catalog entry says.
pub(super) fn listed_platforms(machine: &mut Machine, products: &[LibraryProduct]) {
    for p in products.iter().filter(|p| !p.works_on.is_empty()) {
        let known = machine.platforms.entry(p.id).or_default();
        if known.is_empty() {
            known.clone_from(&p.works_on);
        }
    }
}

/// The `GameSummary` fields of an owned product.
pub(super) fn summary(id: u64, title: &str, machine: &Machine) -> [(&'static str, Value); 12] {
    let mut fields = plain_summary(id, title, machine);
    let built = machine.built.get(&id);
    if let Some((from, to)) = built.and_then(|b| b.update.as_ref()) {
        let found = built.and_then(|b| b.found.as_ref());
        let hint = record([
            ("game", record(fields.clone())),
            ("from", line(from)),
            ("to", line(to)),
            ("state", str("available")),
            ("size", opt(found.map(|f| num(f.size)))),
            (
                "removes_dlc",
                Value::Bool(found.is_some_and(|f| f.removes_dlc)),
            ),
        ]);
        fields[10] = ("update", hint);
    }
    fields
}

/// [`summary`] without its update hint, which names the game itself.
fn plain_summary(id: u64, title: &str, machine: &Machine) -> [(&'static str, Value); 12] {
    let built = machine.built.get(&id);
    let status = match built {
        Some(b) if b.running => "running",
        Some(b) if b.update.is_some() => "update_available",
        Some(_) => "ready",
        None => "not_installed",
    };
    let bytes = built
        .map(|b| b.bytes)
        .or_else(|| machine.downloaded_bytes.get(&id).copied());
    let platforms = machine.platforms.get(&id).map(Vec::as_slice);
    [
        ("id", str(id.to_string())),
        ("title", line(title)),
        ("art", art(id)),
        ("status", str(status)),
        (
            "platforms",
            list(platforms.unwrap_or_default().iter().map(|&o| os_word(o))),
        ),
        (
            "runs_via",
            opt(built.and_then(|b| b.runtime.as_deref()).map(line)),
        ),
        ("size_on_disk", opt(bytes.map(num))),
        ("playtime", Value::Null),
        (
            "last_played",
            opt(built.and_then(|b| b.last_played).map(Value::Num)),
        ),
        ("progress", Value::Null),
        ("update", Value::Null),
        (
            "update_state",
            str(built.and_then(|b| b.stopped_update).unwrap_or("none")),
        ),
    ]
}

pub(super) fn record<'a>(fields: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::Map(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn library(library: &Library) -> Value {
    list(
        library
            .products
            .iter()
            .map(|p| record(summary(p.id, &p.title, &library.machine))),
    )
}

fn stats(library: &Library, error: Option<&str>) -> Value {
    let machine = &library.machine;
    let here = |id: &u64| {
        machine.built.contains_key(id)
            || machine.depot_cache.contains(id)
            || machine.downloaded_bytes.contains_key(id)
    };
    let ids = || library.products.iter().map(|p| &p.id);
    let disk: u64 = ids()
        .map(|id| {
            machine.built.get(id).map_or(0, |b| b.bytes)
                + machine.downloaded_bytes.get(id).copied().unwrap_or(0)
        })
        .sum();
    let updates = ids()
        .filter(|id| machine.built.get(id).is_some_and(|b| b.update.is_some()))
        .count();
    map([
        ("count", num(library.products.len() as u64)),
        ("installed", num(ids().filter(|id| here(id)).count() as u64)),
        ("disk_bytes", num(disk)),
        ("updates", num(updates as u64)),
        ("error", opt(error.map(str))),
    ])
}

fn game(
    id: u64,
    title: &str,
    owned: Option<&LibraryProduct>,
    page: Option<&Overview>,
    machine: &Machine,
    playtime: Option<u64>,
) -> Value {
    let built = machine.built.get(&id);
    let first = |v: &[String]| {
        v.first()
            .map(String::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let year = page
        .and_then(|o| o.release_date.as_deref())
        .and_then(|d| d.get(..4)?.parse::<u64>().ok())
        .unwrap_or(0);
    let lane = match built {
        Some(b) if b.linux => "linux_app",
        Some(_) => "mac_app",
        None if machine.depot_cache.contains(&id) => "depot",
        None if machine.downloaded_bytes.contains_key(&id) => "installer",
        None => "none",
    };
    let installed = built.and_then(|b| b.installed_build.as_ref());
    let slug = owned
        .and_then(|p| p.slug.clone())
        .or_else(|| page.and_then(|o| o.slug.clone()))
        .unwrap_or_default();
    let mut summary = summary(id, title, machine);
    for (name, value) in &mut summary {
        if *name == "playtime" {
            *value = opt(playtime.map(num));
        }
    }
    let mut fields: Vec<(&str, Value)> = summary.into();
    fields.extend([
        ("slug", line(&slug)),
        (
            "genre",
            line(&page.map(|o| first(&o.genres)).unwrap_or_default()),
        ),
        ("year", num(year)),
        (
            "developer",
            line(&page.map(|o| o.developers.join(", ")).unwrap_or_default()),
        ),
        (
            "publisher",
            line(&page.map(|o| o.publishers.join(", ")).unwrap_or_default()),
        ),
        (
            "description",
            str(page
                .and_then(|o| o.description.as_deref())
                .map(text::description)
                .unwrap_or_default()),
        ),
        (
            "languages",
            list(
                page.map(|o| o.languages.as_slice())
                    .unwrap_or_default()
                    .iter()
                    .map(|l| line(l)),
            ),
        ),
        (
            "installed_build",
            opt(installed.map(|(version, build_id)| {
                map([("version", line(version)), ("build_id", line(build_id))])
            })),
        ),
        ("lane", str(lane)),
        ("running", Value::Bool(built.is_some_and(|b| b.running))),
        (
            "dlc_state",
            str(built
                .and_then(|b| b.stopped_dlc)
                .map_or("none", |d| d.state)),
        ),
        (
            "dlc_abandonable",
            Value::Bool(
                built
                    .and_then(|b| b.stopped_dlc)
                    .is_some_and(|d| d.abandonable),
            ),
        ),
    ]);
    record(fields)
}
