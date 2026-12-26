//! [`CoreBackend`]: the app model over gogo-core (design 25 §2). Only this module and
//! its children speak to the engine.
//!
//! Every [`Backend`] method returns at once: it spawns on the runtime, and what comes
//! back is written to the source's slot, which wakes the UI. What it changes: downloads
//! ([`download`]), and Linux builds and set-up ([`install`]); the rest comes with later
//! PRs.

pub(crate) mod account;
mod actions;
#[cfg(test)]
pub(crate) use actions::skipped_warning;
pub(crate) mod art;
pub(crate) mod browser;
mod doctor;
mod download;
mod engine;
mod errors;
mod folders;
mod install;
mod installed;
mod local;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod local_tests;
#[cfg(all(test, target_os = "macos"))]
mod mac_tests;
#[cfg(test)]
mod machine_tests;
mod meter;
mod pages;
pub(crate) mod play;
mod playtime;
mod reads;
mod saves;
pub(crate) mod settings;
mod sign_out;
#[cfg(test)]
pub(crate) mod tests;
mod text;
mod update_check;
mod values;

pub(crate) use errors::log_line;
/// The wording of the error screen, for the sources the fictional data fails.
#[cfg(feature = "fixture")]
pub(crate) use errors::{Class, of_class};

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use gogo::config::{Config, Origins};
use gogo::gog::endpoints::Endpoints;
use gogo_contract::{Gates, PlanFacts};
use gogo_gui_model::{
    Backend, Call, ErrorView, Failures, Jobs, Plan, PlanHandle, PlanReply, Planned, PromptAnswer,
    PromptSpec, RevealReply, Run, Slot, SourceKey, Subscription, Wording,
};
use tokio::runtime::Handle;
use tokio::task::AbortHandle;
use zeroize::Zeroizing;

/// [`PlanReply::send`] that, in a test, first checks the plan's step words
/// ([`crate::dialog::assert_kind_said_once`]): every plan the core makes is checked, not
/// only the ones a test waits on.
pub(crate) trait SendChecked {
    fn send_checked(self, planned: Result<Planned, ErrorView>);
}

impl SendChecked for PlanReply {
    fn send_checked(self, planned: Result<Planned, ErrorView>) {
        #[cfg(test)]
        if let Ok(planned) = &planned {
            crate::dialog::assert_kind_said_once(&planned.plan);
        }
        self.send(planned);
    }
}

pub(crate) use actions::Actions;
pub(crate) use download::Downloads;
pub(crate) use engine::{Engine, Parts};
pub(crate) use install::Installs;
#[cfg(test)]
pub(crate) use install::NoPipelines;
#[cfg(test)]
pub(crate) use local::{Installed, Local, Machine, UnreadRecords, Unreadable};

/// How long an API call may take.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub(crate) enum SetupError {
    #[error("the configuration could not be read: {0}")]
    Config(String),
    #[error("the network client could not be set up")]
    Client,
}

/// Stop the app's work once its window is gone.
pub(crate) async fn shutdown(actions: &Actions, downloads: &Downloads, installs: &Installs) {
    // Installs close first: a download that stops frees its game, and an install
    // waiting for it must not take that as its turn.
    installs.close();
    actions.shutdown().await;
    downloads.shutdown().await;
    installs.wait().await;
}

/// The client for GOG's APIs. It sends the sign-in, so redirects are held to the
/// shared rule.
fn api_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("gogo/", env!("CARGO_PKG_VERSION")))
        .timeout(TIMEOUT)
        .redirect(gogo::gog::trust::redirect_policy())
        .build()
}

/// The engine as the user has it configured, shared with the CLI.
pub(crate) fn parts() -> Result<Parts, SetupError> {
    // The message can quote a line of the file: name the problem by kind only.
    let loaded = Config::load().map_err(|e| {
        SetupError::Config(match e {
            gogo::config::ConfigError::Io(e) => e.kind().to_string(),
            _ => "`gogo config` shows what is wrong".to_string(),
        })
    })?;
    let origins = Origins::read(&loaded.path, |k| std::env::var(k).ok());
    let cfg = loaded.config;
    let settings = settings::rows(&cfg, &origins, &cfg, settings::SENDS_SESSIONS);
    let config_path = std::path::absolute(&loaded.path).unwrap_or(loaded.path);
    let store = gogo::auth::store::open(cfg.auth.token_store);
    let download_dir = PathBuf::from(cfg.download.dir.clone().unwrap_or_default());
    let http = api_client().map_err(|_| SetupError::Client)?;
    let pipelines = Arc::new(install::Core {
        snapshots: cfg.snapshots.auto,
        keep_auto: cfg.snapshots.keep_auto,
        library: cfg.library.dir.clone().map(PathBuf::from),
        download_dir: download_dir.clone(),
        free_space: Arc::new(gogo::engine::Fs4FreeSpace),
    });
    Ok(Parts {
        pipelines,
        cloud: Arc::new(saves::Gog),
        playtime: Some(gogo::state::playtime::PlaytimeStore::new()),
        sessions: Some(gogo::state::sessions::Sessions::new()),
        account: Arc::new(account::StoredAccount::new(
            store,
            Some(gogo::state::state_dir()),
        )),
        local: Arc::new(local::ThisMachine {
            download_dir: download_dir.clone(),
        }),
        http,
        endpoints: Endpoints::default(),
        language: cfg.gog.language.clone(),
        download_dir,
        browser: Arc::new(browser::SystemBrowser),
        launcher: Arc::new(play::SystemLauncher),
        config: cfg,
        settings,
        config_path,
        free_space: Arc::new(gogo::engine::Fs4FreeSpace),
        sends_sessions: settings::SENDS_SESSIONS,
    })
}

/// Where decoded covers are kept (design 25 §9).
pub(crate) fn cover_cache() -> Option<PathBuf> {
    // Core's path, so that a purge deletes from where covers are written.
    Some(gogo::auth::sign_out::cover_cache_dir())
}

/// A source being fed.
struct Fed {
    key: SourceKey,
    slot: Slot,
    /// Gone once the subscription is dropped.
    alive: Weak<Feed>,
}

/// What a subscription holds: dropping it stops the read.
#[derive(Default)]
struct Feed {
    task: Mutex<Option<AbortHandle>>,
}

impl Feed {
    fn replace(&self, task: Option<AbortHandle>) {
        let mut held = lock(&self.task);
        if let Some(old) = std::mem::replace(&mut *held, task) {
            old.abort();
        }
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.replace(None);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the backend shares with the work it spawns.
struct Shared {
    engine: Arc<Engine>,
    runtime: Handle,
    art: Option<art::ArtStore>,
    failures: Mutex<Option<Failures>>,
    fed: Mutex<Vec<Fed>>,
    /// Bumped by a refresh: an older read may no longer write.
    generation: AtomicU64,
    signing_in: Arc<AtomicBool>,
}

/// The run [`Engine::start_checking`] claimed, on the runtime.
fn run_doctor(shared: &Arc<Shared>, only: Option<u64>) {
    let shared = Arc::clone(shared);
    shared.runtime.clone().spawn(async move {
        let all = |key: &SourceKey| matches!(key.name(), "doctor.all" | "game.doctor");
        let done = shared
            .engine
            .run_doctor(only, || shared.refresh_where(all))
            .await;
        // A game whose check no longer runs leaves the list.
        shared.refresh_where(all);
        if let Err(error) = done {
            tracing::warn!("{}: {}", error.title, errors::log_line(&error.message));
            shared.report(error);
        }
    });
}

impl Shared {
    fn report(&self, error: ErrorView) {
        if let Some(failures) = lock(&self.failures).as_ref() {
            failures.report(error);
        }
    }

    /// Read `key` on the runtime and write it to `slot`.
    fn feed(self: &Arc<Self>, key: SourceKey, slot: Slot, feed: &Feed) {
        let shared = Arc::clone(self);
        let mine = self.generation.load(Ordering::Acquire);
        let task = self.runtime.spawn(async move {
            let (value, errors) = shared.engine.read(&key).await;
            if shared.generation.load(Ordering::Acquire) != mine {
                return;
            }
            slot.set(value);
            for error in errors {
                shared.report(error);
            }
            shared.engine.persist().await;
        });
        feed.replace(Some(task.abort_handle()));
    }

    /// After a download, a repair or a check of `product` ended: read again what its
    /// files show, from this machine's records. The library is not fetched again.
    fn refresh_downloaded(self: &Arc<Self>, product: u64) {
        let shared = Arc::clone(self);
        self.runtime.spawn(async move {
            // Without a library read, there is nothing of it to show again.
            let library = shared.engine.reread_records().await;
            let product = product.to_string();
            shared.refresh_where(|key| {
                let this = key.args().first() == Some(&product);
                (key.name() == "game.files" && this)
                    || (library
                        && (matches!(key.name(), "library" | "library.stats")
                            || (key.name() == "game" && this)))
            });
        });
    }

    /// Read again what shows the setup of the game `id`, after it changed.
    fn refresh_setup(self: &Arc<Self>, id: u64) {
        self.engine.forget_installed();
        self.engine.forget_checks(id);
        self.engine.forget_saves(id);
        let id = id.to_string();
        self.refresh_where(|key| {
            key.name() == "apps"
                || (key.args().first() == Some(&id)
                    && (key.name() == "game" || pages::LOCAL_SOURCES.contains(&key.name())))
        });
    }

    /// Ask GOG for the playtime of the game `id` when it is due, then read its page
    /// again if the figure changed (design 25 §7, "As built: GOG's playtime"). The
    /// page never waits for it.
    fn ask_playtime(self: &Arc<Self>, id: u64) {
        let Some(ticket) = self.engine.playtime_due(id) else {
            return;
        };
        let shared = Arc::clone(self);
        self.runtime.spawn(async move {
            if shared.engine.fetch_playtime(id, ticket).await {
                let id = id.to_string();
                shared.refresh_where(|key| key.name() == "game" && key.args().first() == Some(&id));
            }
        });
    }

    /// Read the play sessions the launchers recorded, and send what waits when
    /// reporting is on, off the UI thread; then read the game pages again, as what they
    /// show as played may have changed. Never awaited by a page.
    fn sync_sessions(self: &Arc<Self>) {
        let shared = Arc::clone(self);
        self.runtime.spawn(async move {
            shared.engine.sync_sessions().await;
            shared.refresh_where(|key| key.name() == "game");
        });
    }

    /// [`Shared::ask_playtime`] of every game whose page is being fed.
    fn ask_playtime_of_pages(self: &Arc<Self>) {
        let ids: Vec<u64> = lock(&self.fed)
            .iter()
            .filter(|f| f.key.name() == "game" && f.alive.strong_count() > 0)
            .filter_map(|f| f.key.args().first()?.parse().ok())
            .collect();
        for id in ids {
            self.ask_playtime(id);
        }
    }

    /// Read again what is being fed and `wanted`.
    fn refresh_where(self: &Arc<Self>, wanted: impl Fn(&SourceKey) -> bool) {
        let mut fed = lock(&self.fed);
        fed.retain(|f| f.alive.strong_count() > 0);
        for f in fed.iter() {
            if wanted(&f.key)
                && let Some(feed) = f.alive.upgrade()
            {
                self.feed(f.key.clone(), f.slot.clone(), &feed);
            }
        }
    }

    /// Read everything that is being fed again.
    fn refresh(self: &Arc<Self>) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.engine.forget();
        if let Some(art) = &self.art {
            art.forget_failures();
        }
        let mut fed = lock(&self.fed);
        fed.retain(|f| f.alive.strong_count() > 0);
        for f in fed.iter() {
            if let Some(feed) = f.alive.upgrade() {
                self.feed(f.key.clone(), f.slot.clone(), &feed);
            }
        }
    }
}

pub(crate) struct CoreBackend {
    shared: Arc<Shared>,
    player: Arc<play::Player>,
    downloads: Arc<Downloads>,
    installs: Arc<Installs>,
    actions: Arc<Actions>,
    /// The settings file's watch, while there is one.
    settings_watch: Option<gogo_ui_shell::Watch>,
}

/// What the window needs of sign-in beside the model.
#[derive(Clone)]
pub(crate) struct SignIn {
    engine: Arc<Engine>,
    running: Arc<AtomicBool>,
}

impl SignIn {
    /// A code is being exchanged.
    pub(crate) fn running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// "Open the page again". What the dialog says now: the page's address when no
    /// browser could be started, as after the first open.
    pub(crate) fn open_page(&self) -> String {
        let opened = self.engine.open_sign_in_page();
        if !opened {
            tracing::warn!("no browser could be started");
        }
        sign_in_label(opened)
    }
}

/// Read the settings file again: the `settings` source shows it, and the queue takes
/// its rate limit. The rest of it waits for a restart, as each row's `restart` says.
/// `watched`: the watch saw a change, so a missing or empty file is passed over.
fn reload_settings(shared: &Arc<Shared>, downloads: &Downloads, watched: bool) {
    shared.engine.reload_settings(watched, |rate| {
        downloads.set_rate_limit(Some(rate));
    });
    shared.refresh_where(|key| key.name() == "settings");
}

/// What the sign-in dialog says. It holds the page's address only when no browser
/// could be started for it; that address holds no secret.
fn sign_in_label(opened: bool) -> String {
    let copy = "Then copy the whole address of the page you end on, and paste it here.";
    if opened {
        format!("Sign in on the GOG page that opened in your browser. {copy}")
    } else {
        format!(
            "No browser could be started. Open this address in one and sign in: {} {copy}",
            gogo::auth::browser::authorize_url()
        )
    }
}

impl CoreBackend {
    pub(crate) fn new(engine: Arc<Engine>, runtime: Handle, art: Option<art::ArtStore>) -> Self {
        let shared = Arc::new(Shared {
            engine: Arc::clone(&engine),
            runtime: runtime.clone(),
            art,
            failures: Mutex::default(),
            fed: Mutex::default(),
            generation: AtomicU64::new(0),
            signing_in: Arc::default(),
        });
        let files = Arc::clone(&shared);
        let downloads = Downloads::new(Arc::clone(&engine), runtime.clone(), move |product| {
            files.refresh_downloaded(product);
        });
        let installed = Arc::clone(&shared);
        let writing = tokio::sync::watch::Sender::new(0);
        let installs = Installs::new(
            Arc::clone(&engine),
            runtime.clone(),
            Arc::clone(&downloads),
            writing.clone(),
            move |id| {
                installed.engine.forget_checks(id);
                installed.engine.forget_saves(id);
                installed.refresh();
            },
        );
        let (changed, failed) = (Arc::clone(&shared), Arc::clone(&shared));
        let (shelved, stopped) = (Arc::clone(&shared), Arc::clone(&shared));
        let reshaped = Arc::clone(&shared);
        let actions = Actions::new(
            Arc::clone(&engine),
            Arc::clone(&installs),
            Arc::clone(&downloads),
            runtime.clone(),
            writing,
            actions::Tells {
                changed: move |id| changed.refresh_setup(id),
                reshaped: move |id| {
                    reshaped.engine.forget_checks(id);
                    reshaped.engine.forget_verdict(id);
                    reshaped.engine.forget_saves(id);
                    reshaped.refresh();
                },
                shelved: move || {
                    // Proton's place may just have been written to the settings.
                    shelved.engine.reload_settings(false, |_| {});
                    shelved.refresh_where(|key| {
                        matches!(
                            key.name(),
                            "runtimes" | "renderers" | "settings" | "game.runner"
                        )
                    });
                },
                stopped: move |id| {
                    // What the doctor found no longer holds: look again, unless a
                    // run is going, which will.
                    stopped.engine.forget_checks(id);
                    if stopped.engine.start_checking() {
                        run_doctor(&stopped, Some(id));
                    }
                    stopped.refresh_where(|key| matches!(key.name(), "doctor.all" | "game.doctor"));
                },
                failed: move |error| failed.report(error),
            },
        );
        let (played, failed) = (Arc::clone(&shared), Arc::clone(&shared));
        let player = play::Player::new(
            engine,
            runtime,
            Arc::clone(&installs),
            Arc::clone(&actions),
            move |id| {
                played.refresh_setup(id);
                played.sync_sessions();
            },
            move |error| failed.report(error),
        );
        let mut backend = CoreBackend {
            shared,
            player,
            downloads,
            installs,
            actions,
            settings_watch: None,
        };
        backend.watch_settings(false);
        // What was played while the app was closed.
        backend.shared.sync_sessions();
        backend
    }

    /// Read the settings file again whenever it changes, if its folder is there to
    /// watch. A folder missing now is watched once `settings.open_file` makes it, or
    /// at a refresh. `again` replaces a watch there is, as a refresh does: the folder
    /// may have been removed and made again, which ends a watch without a word.
    fn watch_settings(&mut self, again: bool) {
        if self.settings_watch.is_some() && !again {
            return;
        }
        let path = self.shared.engine.config_path().to_path_buf();
        if !path.parent().is_some_and(std::path::Path::is_dir) {
            self.settings_watch = None;
            return;
        }
        // One watch at a time: the old one's thread ends as it is dropped.
        self.settings_watch = None;
        let (shared, downloads) = (Arc::clone(&self.shared), Arc::clone(&self.downloads));
        match gogo_ui_shell::watch_file(&path, move || reload_settings(&shared, &downloads, true)) {
            Ok(watch) => self.settings_watch = Some(watch),
            // Library > Refresh still reads it again.
            Err(e) => tracing::warn!(
                "the settings file is not watched: {}",
                log_line(&e.to_string())
            ),
        }
    }

    /// The installs, for closing the app: [`Installs::shutdown`].
    pub(crate) fn installs(&self) -> Arc<Installs> {
        Arc::clone(&self.installs)
    }

    /// The game's own changes, for closing the app.
    pub(crate) fn actions(&self) -> Arc<Actions> {
        Arc::clone(&self.actions)
    }

    /// The downloads, for closing the app: [`Downloads::shutdown`].
    pub(crate) fn downloads(&self) -> Arc<Downloads> {
        Arc::clone(&self.downloads)
    }

    pub(crate) fn sign_in(&self) -> SignIn {
        SignIn {
            engine: Arc::clone(&self.shared.engine),
            running: Arc::clone(&self.shared.signing_in),
        }
    }

    /// Run the doctor on the runtime; `doctor.all` and `game.doctor` are read again
    /// after each game.
    fn start_doctor(&mut self, only: Option<u64>) -> Result<(), ErrorView> {
        if !self.shared.engine.start_checking() {
            return Err(ErrorView::usage(
                "The doctor is already running",
                "Its results show as it finds them.",
            ));
        }
        run_doctor(&self.shared, only);
        Ok(())
    }

    fn start_update_check(&mut self) -> Result<(), ErrorView> {
        if !self.shared.engine.start_update_check() {
            return Err(ErrorView::usage(
                "A check is already running",
                "Its results show as it finds them.",
            ));
        }
        let shared = Arc::clone(&self.shared);
        self.shared.runtime.spawn(async move {
            let lists =
                |key: &SourceKey| matches!(key.name(), "updates" | "apps" | "game" | "game.builds");
            let done = shared
                .engine
                .check_updates(|| shared.refresh_where(lists))
                .await;
            // The library's chips and counts come from what is read as a whole.
            shared.refresh();
            if let Err(error) = done {
                tracing::warn!("{}: {}", error.title, errors::log_line(&error.message));
                shared.report(error);
            }
        });
        Ok(())
    }

    /// `saves.check`: compare one game's saves with the cloud, off the UI thread.
    fn start_saves_check(&mut self, call: &Call) -> Result<(), ErrorView> {
        if !cfg!(target_os = "linux") {
            return Err(errors::unavailable());
        }
        let id = call
            .text("id")
            .and_then(|id| id.parse::<u64>().ok())
            .ok_or_else(|| ErrorView::usage("This action can't run", "the game is unknown"))?;
        self.actions.refuse_busy(id)?;
        let Some(check) = self.shared.engine.start_saves_check(id) else {
            return Err(ErrorView::usage(
                "The saves are already being checked",
                "The result shows when it is done.",
            ));
        };
        let shared = Arc::clone(&self.shared);
        self.shared.runtime.spawn_blocking(move || {
            let done = shared.engine.compare_saves(&shared.runtime, &check);
            drop(check);
            let id = id.to_string();
            shared
                .refresh_where(|key| key.name() == "game.saves" && key.args().first() == Some(&id));
            if let Err(error) = done {
                shared.report(saves::view("The saves could not be checked", &error));
            }
        });
        Ok(())
    }

    /// `game.open_folder`: find the folder off the UI thread, then open it.
    fn open_folder(&self, call: &Call) -> Result<(), ErrorView> {
        let unknown = || ErrorView::usage("This action can't run", "the game is unknown");
        let id = call
            .text("id")
            .and_then(|id| id.parse::<u64>().ok())
            .ok_or_else(unknown)?;
        let which = call
            .text("which")
            .and_then(folders::Which::from_word)
            .ok_or_else(unknown)?;
        if !which.supported() {
            return Err(errors::unavailable());
        }
        let shared = Arc::clone(&self.shared);
        self.shared.runtime.spawn(async move {
            let engine = Arc::clone(&shared.engine);
            let opened = tokio::task::spawn_blocking(move || engine.open_folder(id, which))
                .await
                .unwrap_or_else(|_| Err(folders::missing(which)));
            if let Err(error) = opened {
                shared.report(error);
            }
        });
        Ok(())
    }

    /// `settings.set` of a key the window doesn't keep itself. The model passes only
    /// skin-settable keys (S21), so this is `download.limit`.
    fn set_setting(&self, call: &Call) -> Result<(), ErrorView> {
        let value = call.arg("value").map(gogo_contract::Value::display);
        match (call.text("key"), value) {
            (Some("download.limit"), Some(value)) => self.store_limit(&value),
            _ => Err(errors::unavailable()),
        }
    }

    /// `gameplay.report_sessions`, from the app's own switch: saved in the settings
    /// file, then the sessions are read at once with it (turned on, the watermarks are
    /// set before another game starts; turned off, what waits is skipped), and sent
    /// when it is on. Turned on only by the Turn on of the app's own question, which a
    /// press of the switch opens (the model's `set_app_setting`); turned off at once.
    fn store_reporting(&self, on: bool) -> Result<(), ErrorView> {
        self.shared.engine.store_report_sessions(on)?;
        self.shared.refresh_where(|key| key.name() == "settings");
        self.shared.sync_sessions();
        Ok(())
    }

    /// `download.limit`, from Settings or the queue: saved in the settings file, taken
    /// by the queue at once, and shown by `settings`. Refused while `GOGO_LIMIT` sets
    /// it for this run.
    fn store_limit(&self, value: &str) -> Result<(), ErrorView> {
        self.shared.engine.store_download_limit(value, |rate| {
            self.downloads.set_rate_limit(Some(rate));
        })?;
        self.shared.refresh_where(|key| key.name() == "settings");
        Ok(())
    }

    /// `app.open_url`: the pages are fixed by kind (S3).
    fn open_url(&self, call: &Call) -> Result<(), ErrorView> {
        let url = match call.text("kind") {
            Some("login") => gogo::auth::browser::authorize_url(),
            Some("docs") => browser::DOCS.to_string(),
            Some("support") => browser::SUPPORT.to_string(),
            Some("store_page") => {
                let id = call.text("id").and_then(|id| id.parse::<u64>().ok());
                let id = id.ok_or_else(|| {
                    ErrorView::usage("This action can't run", "no game was named")
                })?;
                // The slug may have to be read first.
                let shared = Arc::clone(&self.shared);
                self.shared.runtime.spawn(async move {
                    let opened = match shared.engine.store_page(id).await {
                        Some(url) => shared.engine.open_page(&url),
                        None => Err(ErrorView::usage(
                            "No store page",
                            "The game's store address is not known.",
                        )),
                    };
                    if let Err(error) = opened {
                        shared.report(error);
                    }
                });
                return Ok(());
            }
            _ => return Err(errors::unavailable()),
        };
        self.shared.engine.open_page(&url)
    }

    fn refuse_sign_in(&self) -> Option<ErrorView> {
        let busy = |title: &str| Some(ErrorView::usage(title, "There is nothing to do."));
        // Whoever asks, a sign-in may not begin while a sign-out is still clearing or
        // purging: the purge would delete what the new account has just read.
        if self.shared.engine.signing_out() {
            Some(sign_out::going())
        } else if self.shared.signing_in.load(Ordering::Acquire) {
            busy("A sign-in is already running")
        } else if self.shared.engine.signed_in() {
            busy("Already signed in")
        } else {
            self.shared.engine.cannot_sign_in()
        }
    }

    /// Exchange the pasted code on the runtime. What fails comes back as a failure.
    fn start_sign_in(&mut self, answer: Option<&PromptAnswer>) -> Result<(), ErrorView> {
        let Some(PromptAnswer::Secret(code)) = answer else {
            return Err(errors::unavailable());
        };
        if let Some(refused) = self.refuse_sign_in() {
            return Err(refused);
        }
        let code = Zeroizing::new(code.expose().to_string());
        let shared = Arc::clone(&self.shared);
        shared.signing_in.store(true, Ordering::Release);
        self.shared.runtime.spawn(async move {
            let done = shared.engine.sign_in(code).await;
            shared.signing_in.store(false, Ordering::Release);
            match done {
                Ok(()) => shared.refresh(),
                Err(error) => {
                    tracing::warn!("{}: {}", error.title, errors::log_line(&error.message));
                    shared.report(error);
                }
            }
        });
        Ok(())
    }
}

impl Backend for CoreBackend {
    /// Nothing starts under a sign-out, a stopped job included.
    fn restart_refused(&self) -> Option<ErrorView> {
        self.shared.engine.signing_out().then(sign_out::going)
    }

    fn attach(&mut self, failures: Failures) {
        self.shared.engine.attach(failures.clone());
        *lock(&self.shared.failures) = Some(failures);
    }

    fn subscribe(&mut self, key: &SourceKey, slot: Slot) -> Subscription {
        let feed = Arc::new(Feed::default());
        self.shared.feed(key.clone(), slot.clone(), &feed);
        if key.name() == "game"
            && let Some(id) = key.args().first().and_then(|a| a.parse().ok())
        {
            self.shared.ask_playtime(id);
        }
        let mut fed = lock(&self.shared.fed);
        fed.retain(|f| f.alive.strong_count() > 0);
        fed.push(Fed {
            key: key.clone(),
            slot,
            alive: Arc::downgrade(&feed),
        });
        drop(fed);
        Box::new(feed)
    }

    /// The routes that list installed games, and the game page, read this machine
    /// again: nothing tells the app when the CLI changed it.
    fn opened(&mut self, route: &str) {
        if matches!(route, "apps" | "saves" | "updates") {
            self.shared.engine.forget_installed();
            self.shared
                .refresh_where(|key| matches!(key.name(), "apps" | "updates" | "game.saves"));
        }
        if route == "doctor" {
            self.shared.engine.forget_installed();
            self.shared
                .refresh_where(|key| matches!(key.name(), "doctor.all" | "game.doctor"));
        }
        if route == "game" {
            self.shared.engine.forget_installed();
            // `game` too: its `lane` says which of the page's cards there are.
            // `game.dlc` too: what is installed goes with `game.dlc_state`.
            self.shared.refresh_where(|key| {
                matches!(key.name(), "game" | "game.dlc")
                    || pages::LOCAL_SOURCES.contains(&key.name())
            });
            self.shared.ask_playtime_of_pages();
        }
    }

    fn gates(&self) -> Gates {
        Gates {
            cloud_writes: self.shared.engine.cloud().writes(),
        }
    }

    fn rate_limit(&self) -> Option<u64> {
        self.downloads.rate_limit()
    }

    fn plan(&mut self, call: &Call, answer: Option<&PromptAnswer>, reply: PlanReply) {
        // Cards, questions and errors name games, files and versions: all made plain
        // here (design 26 §3.7).
        let reply = reply.map_text(crate::plain::sentence);
        if self.shared.engine.signing_out() {
            return reply.send_checked(Err(sign_out::going()));
        }
        match call.name() {
            "account.sign_out" => return self.plan_sign_out(call, reply),
            "game.download" => return self.downloads.plan(call, reply),
            "game.verify_fix" => return self.downloads.plan_repair(call, reply),
            "game.setup" | "game.build" => return self.installs.plan(call, reply),
            name if Actions::handles(name) => return self.actions.plan(call, answer, reply),
            "account.sign_in" => {}
            _ => return reply.send_checked(Err(errors::unavailable())),
        }
        // Nothing to show on a card: facts that report a change would make the model
        // ask for a confirmation, and the user has just given the answer.
        reply.send_checked(Ok(Planned {
            plan: Plan {
                verb: "Sign in".to_string(),
                title: "Sign in".to_string(),
                subject: String::new(),
                steps: Vec::new(),
                download: None,
                disk_delta: None,
                free: None,
                warnings: Vec::new(),
                reversible: true,
            },
            facts: PlanFacts::nothing_to_do(),
            inputs: 0,
            handle: PlanHandle::new(()),
        }));
    }

    fn reveal(&mut self, id: &str, name: &str, reply: RevealReply) {
        self.actions.reveal(id, name, reply);
    }

    fn offers_app_setting(&self, key: &str) -> bool {
        key != "gameplay.report_sessions" || self.shared.engine.sends_sessions()
    }

    /// `settings.set_app`, from the app's own switch.
    fn set_app_setting(&mut self, key: &str, on: bool) -> Result<(), ErrorView> {
        if self.shared.engine.signing_out() {
            return Err(sign_out::going());
        }
        match key {
            "gameplay.report_sessions" if self.offers_app_setting(key) => self.store_reporting(on),
            _ => Err(errors::unavailable()),
        }
    }

    fn prompt_for(&mut self, call: &Call) -> Result<PromptSpec, ErrorView> {
        if self.shared.engine.signing_out() {
            return Err(sign_out::going());
        }
        if Actions::handles(call.name()) {
            return self.actions.prompt_for(call);
        }
        if call.name() != "account.sign_in" {
            return Err(errors::unavailable());
        }
        if let Some(refused) = self.refuse_sign_in() {
            return Err(refused);
        }
        let opened = self.shared.engine.open_sign_in_page();
        Ok(PromptSpec::Secret {
            wording: Wording::SIGN_IN,
            label: sign_in_label(opened),
        })
    }

    fn run(&mut self, run: Run, jobs: &mut Jobs<'_>) -> Result<(), ErrorView> {
        // Nothing starts under a sign-out: no job may outlive it.
        if self.shared.engine.signing_out() {
            return Err(sign_out::going());
        }
        // Job lines, their errors and what they ask, as plan cards are.
        jobs.map_text(crate::plain::sentence);
        match run.call().name() {
            "account.sign_out" => self.run_sign_out(run),
            "game.download" | "game.verify_fix" => self.downloads.run(run, jobs),
            "game.verify" => self.downloads.verify(run.call(), jobs),
            "game.setup" | "game.build" => self.installs.run(run, jobs),
            name if Actions::handles(name) => self.actions.run(run, jobs),
            "queue.set_rate_limit" => {
                let rate = download::rate_arg(run.call()).unwrap_or(0);
                self.store_limit(&rate.to_string())
            }
            "game.open_folder" => self.open_folder(run.call()),
            "settings.set" => self.set_setting(run.call()),
            "settings.open_file" => {
                let opened = self.shared.engine.open_settings_file();
                // The file, and so its folder, may be new.
                self.watch_settings(false);
                opened
            }
            "app.open_url" => self.open_url(run.call()),
            "game.play" | "exe.run" => self.player.run(run.call()),
            "library.refresh" => {
                // Watched first, so that no change falls between the read and the watch.
                self.watch_settings(true);
                reload_settings(&self.shared, &self.downloads, false);
                self.shared.refresh();
                Ok(())
            }
            "account.sign_in" => self.start_sign_in(run.answer()),
            "updates.check" => self.start_update_check(),
            "saves.check" => self.start_saves_check(run.call()),
            "doctor.run" => {
                let only = run.call().text("id").and_then(|id| id.parse().ok());
                self.start_doctor(only)
            }
            _ => Err(errors::unavailable()),
        }
    }
}
