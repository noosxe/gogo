//! Cloud saves (design 22) in the app: where the cloud is and how it is signed in to,
//! the setup every saves action starts from, `saves.check` and what it keeps for
//! `game.saves`, and the app's own wording for what goes wrong. Pull, push and sync
//! are in [`super::actions`].
//!
//! The core's futures here are not `Send`: they run on a blocking thread
//! ([`Engine::compare_saves`]).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gogo::auth::TokenProvider;
use gogo::cloud::auth::{CloudAuth, auth_error};
use gogo::cloud::build_files;
use gogo::cloud::classify::Action;
use gogo::cloud::error::CloudError;
use gogo::cloud::http::StorageClient;
use gogo::cloud::locations::{Game, Lane, Resolved, SkipReason};
use gogo::cloud::pull;
use gogo::cloud::record;
use gogo::cloud::remote_config::{self, Source};
use gogo::cloud::status::{self, Located, Plan};
use gogo::linuxapp::rollback::{self, FetchWant};
use gogo_contract::Value;
use gogo_gui_model::ErrorView;

use super::engine::Engine;
use super::values::{self, list, map, num, opt, str};
use super::{errors, lock, text};

/// Where the cloud is and how it is signed in to; tests answer with a mock.
pub(crate) trait Cloud: Send + Sync {
    /// The remote-config host.
    fn config_base(&self) -> String;
    /// The storage host's client.
    fn storage(&self) -> Result<StorageClient, CloudError>;
    /// Whether saves may be written to the cloud: the gate on push and sync (design 22
    /// D2, design 26 §4.9). Nothing in the app or a skin can change it.
    fn writes(&self) -> bool;
    /// Credentials and per-game tokens over the app's `session`.
    fn auth<'a>(&'a self, session: &'a dyn TokenProvider) -> Result<CloudAuth<'a>, CloudError>;
}

/// GOG's own.
pub(crate) struct Gog;

impl Cloud for Gog {
    fn config_base(&self) -> String {
        remote_config::BASE.to_string()
    }

    fn storage(&self) -> Result<StorageClient, CloudError> {
        StorageClient::new()
    }

    fn writes(&self) -> bool {
        pull::cloud_writes_enabled(std::env::var(pull::CLOUD_WRITES_ENV).ok().as_deref())
    }

    fn auth<'a>(&'a self, session: &'a dyn TokenProvider) -> Result<CloudAuth<'a>, CloudError> {
        // The app keeps the session itself, after the run (`Engine::persist`); the
        // token was refreshed and kept before this one began.
        CloudAuth::over(session, || Ok(())).ok_or(CloudError::NotLoggedIn)
    }
}

/// A game with cloud saves, and where they are.
pub(super) struct Found {
    pub game: Game,
    pub client_id: String,
    pub resolved: Resolved,
    pub source: Source,
}

/// What [`find`] says of a game.
pub(super) enum Setup {
    /// Cloud saves are off for it, or GOG has none.
    Off(Box<Plan>),
    On(Box<Found>),
}

/// The game `id` and its save locations, as `saves status` finds them: no account is
/// asked unless a location is in the game's files and the build's file list must be
/// fetched.
pub(super) async fn find(engine: &Arc<Engine>, id: u64) -> Result<Setup, CloudError> {
    let game = Game::find(&id.to_string(), Lane::host())?;
    let http = engine.http();
    let located = status::locate(
        &game,
        &http,
        &engine.cloud().config_base(),
        &gogo::state::cache::cache_dir(),
        &mut |_| {},
    )
    .await?;
    match located {
        Located::Off(plan) => Ok(Setup::Off(Box::new(plan))),
        Located::On {
            client_id,
            mut resolved,
            source,
        } => {
            if resolved.locations.iter().any(|l| l.in_game_files()) {
                let list =
                    build_files::build_list(build_files::lookup(&game), |want| fetch(engine, want))
                        .await;
                build_files::apply(&mut resolved, &game, list);
            }
            Ok(Setup::On(Box::new(Found {
                game,
                client_id,
                resolved,
                source,
            })))
        }
    }
}

/// The build's file list from its depot manifests; `None` signed out or offline.
async fn fetch(engine: &Arc<Engine>, want: FetchWant) -> Option<gogo::snapshot::saves::BuildFiles> {
    let session = session(engine).await.ok()?;
    rollback::fetch_build_files(session.gog_warp_core()?, &want).await
}

/// The signed-in session, its token fresh and kept. Use it through
/// [`Engine::one_refresh`].
pub(super) async fn session(engine: &Engine) -> Result<Arc<dyn TokenProvider>, CloudError> {
    let session = engine
        .session()
        .await
        .map_err(auth_error)?
        .ok_or(CloudError::NotLoggedIn)?;
    let refreshed = engine.one_refresh(session.as_ref()).bearer().await;
    refreshed.map_err(auth_error)?;
    Ok(session)
}

/// What a check, or a run, found of a game's saves.
#[derive(Debug, Clone)]
struct Checked {
    value: Value,
    /// The sync record it was made against: another means the saves were synced since.
    last_sync: Option<f64>,
}

/// The checks of this session.
#[derive(Debug, Default)]
pub(super) struct Checks {
    going: HashSet<u64>,
    /// Bumped whenever what a check found of a game stops being so.
    stale: HashMap<u64, u64>,
    found: HashMap<u64, Checked>,
}

/// A check of one game is going: dropped, it is over.
pub(super) struct Checking {
    engine: Arc<Engine>,
    pub id: u64,
    mine: u64,
}

impl Drop for Checking {
    fn drop(&mut self) {
        lock(&self.engine.saves).going.remove(&self.id);
    }
}

impl Engine {
    /// Claim the one check of `id`; `None` while one is going.
    pub(super) fn start_saves_check(self: &Arc<Self>, id: u64) -> Option<Checking> {
        let mut checks = lock(&self.saves);
        if !checks.going.insert(id) {
            return None;
        }
        Some(Checking {
            engine: Arc::clone(self),
            id,
            mine: checks.stale.get(&id).copied().unwrap_or(0),
        })
    }

    /// Compare the saves of the claimed game with the cloud, as `saves status` does:
    /// reads only, no lock, nothing written to the cloud or the game. Call it off the
    /// runtime's workers.
    pub(super) fn compare_saves(
        self: &Arc<Self>,
        runtime: &tokio::runtime::Handle,
        check: &Checking,
    ) -> Result<(), CloudError> {
        let compared = async {
            let found = match find(self, check.id).await? {
                Setup::Off(plan) => return Ok(*plan),
                Setup::On(found) => found,
            };
            let session = session(self).await?;
            let provider = self.one_refresh(session.as_ref());
            let cloud = self.cloud();
            let auth = cloud.auth(&provider)?;
            let storage = cloud.storage()?;
            status::plan(
                &found.game,
                &found.client_id,
                &found.resolved,
                found.source,
                &auth,
                &storage,
                &record::default_dir(),
                &mut |_| {},
            )
            .await
        };
        let plan = runtime.block_on(async {
            let plan = compared.await;
            // On every way out: the calls to the content system refresh on their own.
            self.persist().await;
            plan
        })?;
        self.keep_check(check, &plan);
        Ok(())
    }

    /// Keep what `plan` says for `game.saves`, unless the game changed meanwhile.
    fn keep_check(&self, check: &Checking, plan: &Plan) {
        for skipped in &plan.skipped {
            tracing::debug!(
                "game {}: save location {:?} can't be synced: {}",
                check.id,
                location_name(&skipped.name).unwrap_or(UNNAMED.into()),
                errors::clean(&skipped.message)
            );
        }
        let mut checks = lock(&self.saves);
        if checks.stale.get(&check.id).copied().unwrap_or(0) != check.mine {
            return;
        }
        let now = jiff::Timestamp::now().as_second() as f64;
        checks.found.insert(
            check.id,
            Checked {
                value: check_value(plan, now),
                last_sync: time(plan.last_sync.as_deref()),
            },
        );
    }

    /// What was found of `id`'s saves, while the sync record still says `last_sync`.
    pub(super) fn checked_saves(&self, id: u64, last_sync: Option<f64>) -> Option<Value> {
        let mut checks = lock(&self.saves);
        if checks
            .found
            .get(&id)
            .is_some_and(|c| c.last_sync != last_sync)
        {
            checks.found.remove(&id);
        }
        checks.found.get(&id).map(|c| c.value.clone())
    }

    /// Whether a check of `id` is kept.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn any_check(&self, id: u64) -> bool {
        lock(&self.saves).found.contains_key(&id)
    }

    /// Drop what was found of `id`'s saves: they may have changed.
    pub(super) fn forget_saves(&self, id: u64) {
        let mut checks = lock(&self.saves);
        *checks.stale.entry(id).or_default() += 1;
        checks.found.remove(&id);
    }

    /// Drop every check: another account may be signed in.
    pub(super) fn forget_all_saves(&self) {
        let mut checks = lock(&self.saves);
        let ids: Vec<u64> = checks
            .found
            .keys()
            .chain(checks.going.iter())
            .copied()
            .collect();
        for id in ids {
            *checks.stale.entry(id).or_default() += 1;
        }
        checks.found.clear();
    }
}

fn time(text: Option<&str>) -> Option<f64> {
    text.and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .map(|at| at.as_second() as f64)
}

/// The `game.saves` value of a comparison made at `now`.
pub(super) fn check_value(plan: &Plan, now: f64) -> Value {
    let (mut pull, mut push, mut here, mut there, mut conflict, mut broken) = (0, 0, 0, 0, 0, 0);
    let mut files = Vec::new();
    for file in plan.files() {
        match file.action {
            Action::Nothing => continue,
            Action::Download => pull += 1,
            Action::Upload => push += 1,
            Action::DeleteLocal => here += 1,
            Action::DeleteCloud => there += 1,
            Action::Conflict(_) => conflict += 1,
            Action::Corrupt | Action::Unreadable => broken += 1,
            Action::Record | Action::Forget => {}
        }
        let local = file.local.as_ref().and_then(|l| time(Some(&l.mtime)));
        let cloud = file
            .cloud
            .as_ref()
            .and_then(|c| time(c.last_modified.as_deref().map(utc).as_deref()));
        files.push(map([
            (
                "display_path",
                str(text::shown(&file.name, errors::home().as_deref())),
            ),
            ("action", str(status::action_name(file.action))),
            (
                "conflict",
                Value::Bool(matches!(file.action, Action::Conflict(_))),
            ),
            ("local_time", opt(local.map(Value::Num))),
            ("cloud_time", opt(cloud.map(Value::Num))),
        ]));
    }
    // Files left out of the comparison: with nothing compared, "in sync" would be
    // a guess.
    let uncompared = !plan.skipped.is_empty() || !plan.unmapped.is_empty();
    let compared = plan.files().next().is_some();
    // One value for the whole game: what needs a decision first, then what the cloud
    // has for this machine.
    let state = if plan.no_remote_config {
        "no_remote_config"
    } else if !plan.enabled {
        "disabled"
    } else if conflict > 0 {
        "conflicts"
    } else if pull + here > 0 {
        "to_pull"
    } else if push + there > 0 || plan.pending_push {
        "to_push"
    } else if broken > 0 || (uncompared && !compared) {
        "unchecked"
    } else {
        "in_sync"
    };
    let mut value = values::nothing("game.saves");
    if let Value::Map(fields) = &mut value {
        let counts = map([
            ("pull", num(pull)),
            ("push", num(push)),
            ("delete", num(here + there)),
            ("conflict", num(conflict)),
        ]);
        for (name, field) in [
            ("state", str(state)),
            ("counts", counts),
            ("files", list(files)),
            (
                "quota",
                opt(plan.container.as_ref().and_then(|c| c.quota_bytes).map(num)),
            ),
            (
                "last_sync",
                opt(time(plan.last_sync.as_deref()).map(Value::Num)),
            ),
            ("checked_at", Value::Num(now)),
            ("notes", list(notes(plan).into_iter().map(str))),
            (
                "skipped",
                list(plan.skipped.iter().map(|s| {
                    map([
                        (
                            "name",
                            str(location_name(&s.name).unwrap_or(UNNAMED.into())),
                        ),
                        ("reason", str(skip_reason(&s.reason))),
                    ])
                })),
            ),
        ] {
            fields.insert(name.to_string(), field);
        }
    }
    value
}

/// What `saves status` notes beside its table, in the app's words.
fn notes(plan: &Plan) -> Vec<String> {
    if !plan.enabled {
        return Vec::new();
    }
    let mut notes = Vec::new();
    if plan.config_source == Source::StaleCache {
        notes.push("GOG's save locations couldn't be fetched: an older copy was used".into());
    }
    if plan.client_id_changed {
        notes.push(
            "The sync record is for another edition's client: the next sync sets it aside \
             and starts over"
                .into(),
        );
    }
    if plan.rolled_back {
        notes.push(
            "The game was rolled back since the last sync: every difference needs a decision"
                .into(),
        );
    }
    if plan.pending_push {
        notes.push("A push from an earlier run is still pending".into());
    }
    if !plan.unmapped.is_empty() {
        notes.push(format!(
            "Cloud files with no place on this computer: {}",
            plan.unmapped.len()
        ));
    }
    notes
}

/// The longest save location name shown, in characters.
const NAME_MAX: usize = 60;

/// What stands for a save location whose name is empty once made plain.
const UNNAMED: &str = "a save location";

/// A save location's name from GOG's configuration, fit for a skin:
/// one plain line without direction marks or invisible characters, which could turn the
/// app's own sentence around it; an address is hidden, and a long name is cut. `None`
/// when nothing is left.
pub(super) fn location_name(name: &str) -> Option<String> {
    let visible: String = name
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{200b}'..='\u{200f}' | '\u{061c}' | '\u{2060}' | '\u{feff}'
            )
        })
        .collect();
    let plain = crate::plain::name(&visible, NAME_MAX);
    if plain.contains("://") {
        return Some(text::HIDDEN.to_string());
    }
    (!plain.is_empty()).then_some(plain)
}

/// Why a save location can't be synced, in the app's words. Core's message names
/// variables and the prefix, so it only goes to the log.
pub(super) fn skip_reason(reason: &SkipReason) -> &'static str {
    match reason {
        SkipReason::NotAVariable(_)
        | SkipReason::UnknownVariable(_)
        | SkipReason::BadPath(_)
        | SkipReason::BadName(_) => "GOG gives a path gogo can't use",
        SkipReason::NotForWindowsBuild => "Only for the macOS version of the game",
        SkipReason::DuplicateName => "Another save location has the same name",
        SkipReason::Ambiguous(_) => "Two folders match, differing only in upper and lower case",
        SkipReason::EscapesPrefix => "Points outside the game and its Wine prefix",
        SkipReason::BuildFilesUnknown(_) => {
            "In the game's own folder, and gogo couldn't get the list that tells saves from game files"
        }
    }
}

/// The listing writes its times in UTC without saying so.
fn utc(text: &str) -> String {
    if text.ends_with('Z') || text.contains('+') {
        text.to_string()
    } else {
        format!("{text}Z")
    }
}

/// The app's screen for `error`, under `title`. The core's own words name commands and
/// folders, so they go to the log alone.
pub(super) fn view(title: &str, error: &CloudError) -> ErrorView {
    tracing::warn!("{title}: {}", errors::clean(&error.to_string()));
    use CloudError as E;
    let (class, message, hint) = match error {
        E::NotBuilt(_) | E::Game(_) => ("Usage", "The game isn't set up here.", ""),
        E::NoClientId(_)
        | E::NoCredentials { .. }
        | E::ClientIdMismatch { .. }
        | E::Info { .. }
        | E::ObjectName { .. } => (
            "Error",
            "The game's cloud-save details can't be used.",
            "gogo's log says why.",
        ),
        E::NotLoggedIn
        | E::InvalidSession
        | E::Auth(_)
        | E::ExchangeRejected { .. }
        | E::Exchange { .. } => ("Auth", "GOG did not accept the sign-in.", "Sign in again."),
        E::NoLicense { .. } => ("Auth", "This account has no license for this game.", ""),
        E::RemoteConfig(_)
        | E::Network(_)
        | E::ExchangeStatus { .. }
        | E::Manifest { .. }
        | E::Storage { .. }
        | E::Listing(_)
        | E::ListingTruncated { .. } => (
            "Network",
            "GOG's cloud saves could not be read or written.",
            "Check the connection and try again.",
        ),
        E::Corrupt { .. } => (
            "Error",
            "A cloud save is damaged.",
            "gogo's log says which.",
        ),
        E::Io { .. } | E::Disk { .. } => (
            "Error",
            "A save file or gogo's record of it could not be read or written.",
            "gogo's log says which.",
        ),
        E::Refused(_) => (
            "Usage",
            "Nothing was changed.",
            "The game may be running, or something else is working on it.",
        ),
        E::Quota(_) => (
            "Error",
            "The saves would not fit in the game's cloud space.",
            "",
        ),
    };
    ErrorView::new(class, title, message, hint, error.exit_code().to_string())
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod tests;
