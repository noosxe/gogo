//! The actions that change one game's setup: gogo-core's own calls, as the CLI makes
//! them (design 26 §4.5).
//!
//! The setters take no lock in core, so every write goes through one queue, in the
//! order it was asked, and none runs while the game's set-up or build is in the
//! queue. A write lands in the game's override file; the next launch applies it.

mod cloud_backup;
mod dlc;
mod job;
mod leftovers;
mod prompts;
mod relocate;
mod remove;
mod runner;
mod saves;
#[cfg(test)]
pub(crate) use saves::skipped_warning;
mod shelf;
mod snapshots;
#[cfg(all(test, target_os = "linux"))]
pub(super) mod tests;
mod update;

use crate::core::SendChecked;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use gogo::gog::lay::Direction;
use gogo::linuxapp::{envargs, rollback};
use gogo::snapshot::saves::BuildFiles;

use gogo_contract::{PlanFacts, Value};
use gogo_gui_model::{
    Call, ErrorView, Jobs, Plan, PlanHandle, PlanReply, Planned, PromptAnswer, PromptSpec,
    RevealReply, Revealed, Run, Secret,
};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};

use self::runner::{Computed, Edit};
use super::download::{Downloads, Schedule};
use super::engine::Engine;
use super::install::{self, Installs};
use super::local::Installed;
use super::{errors, lock};

/// "1 file", "2 files".
fn counted(count: usize, noun: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{s}")
}

/// What a planned action runs.
enum Agreed {
    Write(Edit),
    Download(Box<install::Computed>),
    Snapshot {
        op: snapshots::Op,
        title: String,
        /// A rollback card's pinned time, forgotten when the plan is dropped.
        pin: Option<snapshots::PinGuard>,
    },
    Remove {
        targets: Vec<remove::Target>,
        keep_override: bool,
    },
    Move {
        agreed: Box<relocate::Move>,
        title: String,
    },
    Update(Box<update::Update>),
    Dlc(Box<dlc::Dlc>),
    Updates(Vec<(u64, Box<update::Update>)>),
    Saves(Box<saves::Run>),
    /// A full backup of the cloud saves of the game titled so.
    Backup {
        title: String,
        held: cloud_backup::Held,
    },
    Install(Box<shelf::Install>),
    Prune(Box<shelf::Prune>),
    /// The processes the card named.
    Stop(Vec<gogo::linuxapp::leftovers::Leftover>),
    SettleUpdate {
        agreed: Box<update::Settle>,
        title: String,
    },
}

/// One write, waiting its turn.
struct Write {
    id: u64,
    edit: Edit,
}

/// Hears of what a write changed, and of what failed.
struct Hears {
    changed: Arc<Changed>,
    failed: Arc<Failed>,
}

type Failed = dyn Fn(ErrorView) + Send + Sync;

type Changed = dyn Fn(u64) + Send + Sync;

/// What the app hears of: a game that changed, one that is gone or elsewhere, and a
/// failure no call waits for.
pub(super) struct Tells<C, R, S, P, F> {
    pub changed: C,
    pub reshaped: R,
    /// The runtime store changed.
    pub shelved: S,
    /// A game's leftover processes were stopped.
    pub stopped: P,
    pub failed: F,
}

pub(crate) struct Actions {
    /// What each args or wrapper field was last filled from, by game and action.
    filled: Mutex<HashMap<(u64, &'static str), u64>>,
    /// The folder time each game's rollback card named (see [`snapshots::Pins`]).
    pins: Arc<snapshots::Pins>,
    engine: Arc<Engine>,
    installs: Arc<Installs>,
    downloads: Arc<Downloads>,
    runtime: Handle,
    /// Gone once the app is closing.
    queue: Mutex<Option<mpsc::UnboundedSender<Write>>>,
    /// Writes asked and not yet done.
    writing: watch::Sender<usize>,
    /// Snapshot jobs asked.
    jobs: Mutex<Vec<job::Held>>,
    /// Runtime and renderer installs asked.
    installing: Mutex<Vec<shelf::Held>>,
    /// Snapshot jobs that haven't ended their run.
    going: watch::Sender<usize>,
    /// Update jobs run one at a time.
    updates: Schedule,
    closing: AtomicBool,
    /// Hears that something of a game changed.
    changed: Arc<Changed>,
    /// Hears that a game is gone or elsewhere.
    reshaped: Box<Changed>,
    /// Hears that the runtime store changed.
    shelved: Box<dyn Fn() + Send + Sync>,
    /// Hears that a game's leftover processes were stopped.
    stopped: Box<Changed>,
    /// Raises the error screen for what no call waits for.
    failed: Arc<Failed>,
}

impl Actions {
    pub(super) fn new(
        engine: Arc<Engine>,
        installs: Arc<Installs>,
        downloads: Arc<Downloads>,
        runtime: Handle,
        writing: watch::Sender<usize>,
        tells: Tells<
            impl Fn(u64) + Send + Sync + 'static,
            impl Fn(u64) + Send + Sync + 'static,
            impl Fn() + Send + Sync + 'static,
            impl Fn(u64) + Send + Sync + 'static,
            impl Fn(ErrorView) + Send + Sync + 'static,
        >,
    ) -> Arc<Self> {
        let (queue, mut writes) = mpsc::unbounded_channel::<Write>();
        let changed: Arc<Changed> = Arc::new(tells.changed);
        let failed: Arc<Failed> = Arc::new(tells.failed);
        let hears = Hears {
            changed: Arc::clone(&changed),
            failed: Arc::clone(&failed),
        };
        let (worker, done) = (Arc::clone(&engine), writing.clone());
        runtime.spawn(async move {
            while let Some(write) = writes.recv().await {
                make(&worker, &hears, write).await;
                done.send_modify(|n| *n -= 1);
            }
        });
        Arc::new(Actions {
            filled: Mutex::default(),
            pins: Arc::default(),
            engine,
            installs,
            downloads,
            runtime,
            queue: Mutex::new(Some(queue)),
            writing,
            jobs: Mutex::default(),
            installing: Mutex::default(),
            shelved: Box::new(tells.shelved),
            stopped: Box::new(tells.stopped),
            going: watch::Sender::new(0),
            updates: Schedule::with_slots(1),
            closing: AtomicBool::new(false),
            changed,
            reshaped: Box::new(tells.reshaped),
            failed,
        })
    }

    /// Whether `action` is one of these.
    pub(super) fn handles(action: &str) -> bool {
        [
            runner::ACTIONS,
            prompts::ACTIONS,
            snapshots::ACTIONS,
            remove::ACTIONS,
            relocate::ACTIONS,
            update::ACTIONS,
            shelf::ACTIONS,
            leftovers::ACTIONS,
            saves::ACTIONS,
            cloud_backup::ACTIONS,
            dlc::ACTIONS,
        ]
        .iter()
        .any(|actions| actions.contains(&action))
    }

    /// `Backend::prompt_for`: reads the game's override file, and nothing else.
    pub(super) fn prompt_for(&self, call: &Call) -> Result<PromptSpec, ErrorView> {
        let id = self.game(call)?;
        if call.name() == "snapshot.create" {
            return Ok(snapshots::prompt());
        }
        let (spec, filled_from) = prompts::prompt(&id.to_string(), call)?;
        if let Some(filled_from) = filled_from {
            lock(&self.filled).insert((id, call.name()), filled_from);
        }
        Ok(spec)
    }

    /// `Backend::reveal`: returns at once. Only a variable the CLI's rule calls secret
    /// is read, as only those are masked. A failure says so in fixed words: core's
    /// error can quote a line of the settings file.
    pub(super) fn reveal(&self, id: &str, name: &str, reply: RevealReply) {
        let Ok(id) = id.parse::<u64>() else {
            return reply.send(None);
        };
        // A name the settings refuse is not one to look up.
        if !cfg!(target_os = "linux")
            || envargs::check_key(name).is_err()
            || !envargs::is_secret(name)
        {
            return reply.send(None);
        }
        let (engine, failed) = (Arc::clone(&self.engine), Arc::clone(&self.failed));
        let name = name.to_string();
        self.runtime.spawn(async move {
            if let Err(e) = for_linux(&engine, id).await {
                return failed(e);
            }
            // The library's title, else the set-up record's. A value is not shown
            // without saying whose it is.
            let title = match engine.known_title(id) {
                Some(title) => Some(title),
                None => installed(&engine)
                    .await
                    .ok()
                    .and_then(|games| games.get(&id).and_then(|game| game.title.clone())),
            };
            if reply.is_abandoned() {
                return;
            }
            let Some(title) = title else {
                failed(ErrorView::failed(
                    "The value could not be read",
                    "The game has no title in the library or in its set-up record, so the value can't be shown with whose it is.",
                ));
                return reply.send(None);
            };
            let read =
                tokio::task::spawn_blocking(move || envargs::env_value(&id.to_string(), &name))
                    .await;
            let value = match read {
                Ok(Ok(found)) => found.map(|(mut value, source)| Revealed {
                    // Moved, not copied: the one buffer is wiped when dropped.
                    value: Secret::new(std::mem::take(&mut *value)),
                    source: super::reads::env_source(&source),
                    title: crate::plain::isolate(&crate::plain::line(&title)),
                }),
                Ok(Err(e)) => {
                    tracing::warn!("{}", errors::logged(&e));
                    failed(ErrorView::failed(
                        "The value could not be read",
                        "It stays hidden.",
                    ));
                    None
                }
                Err(_) => None,
            };
            reply.send(value);
        });
    }

    /// `Backend::plan`: returns at once.
    pub(super) fn plan(
        self: &Arc<Self>,
        call: &Call,
        answer: Option<&PromptAnswer>,
        reply: PlanReply,
    ) {
        if remove::ACTIONS.contains(&call.name()) {
            return self.plan_removal(call, reply);
        }
        if relocate::ACTIONS.contains(&call.name()) {
            return self.plan_move(call, answer, reply);
        }
        if dlc::ACTIONS.contains(&call.name()) {
            return self.plan_dlc(call, answer, reply);
        }
        match call.name() {
            "saves.pull" | "saves.push" | "saves.sync" => {
                return self.plan_saves(call, answer, reply);
            }
            "saves.backup" => return self.plan_backup(call, reply),
            "runtimes.install" | "renderers.install" => {
                return self.plan_install(call, answer, reply);
            }
            "runtimes.prune" | "renderers.prune" => return self.plan_prune(call, reply),
            "doctor.stop_leftovers" => return self.plan_stop(call, reply),
            "game.update" => return self.plan_update(call, reply),
            "updates.apply_all" => return self.plan_updates(call, reply),
            "game.update_finish" => return self.plan_settle(call, Direction::Forward, reply),
            "game.update_undo" => return self.plan_settle(call, Direction::Back, reply),
            _ => {}
        }
        let planned = self.game(call).and_then(|id| {
            let edit = if runner::ACTIONS.contains(&call.name()) {
                Some(runner::edit(call)?)
            } else {
                None
            };
            Ok((id, edit))
        });
        let (id, edit) = match planned {
            Ok(planned) => planned,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        let given = reply.answers().to_vec();
        let action = call.name();
        let name = call
            .text("name")
            .or_else(|| call.text("stored"))
            .map(str::to_string);
        let filled_from = lock(&self.filled).get(&(id, action)).copied();
        let answers: Vec<PromptAnswer> = answer.cloned().into_iter().chain(given.clone()).collect();
        if snapshots::ACTIONS.contains(&action) {
            let call = call.clone();
            // The guard of the pinned time this plan takes, if it takes one: only a
            // rollback pins, and not the one that finishes an interrupted rollback.
            let pin: Arc<Mutex<Option<snapshots::PinGuard>>> = Arc::default();
            let stamp = (action == "snapshot.rollback").then(|| {
                let (pins, call, slot) = (Arc::clone(&self.pins), call.clone(), Arc::clone(&pin));
                Box::new(move || {
                    let (stamp, guard) = pins.stamp(id, &call);
                    *lock(&slot) = Some(guard);
                    stamp
                }) as StampFn
            });
            self.runtime.spawn(async move {
                let planned = snapshot_plan(&engine, &installs, id, call, answers, stamp).await;
                // A rollback may have renewed the sign-in to read the build's files.
                engine.persist().await;
                if reply.is_abandoned() {
                    return;
                }
                reply.send_checked(planned.map(|(planned, title)| gogo_gui_model::Planned {
                    plan: planned.plan,
                    facts: planned.facts,
                    inputs: planned.inputs,
                    handle: PlanHandle::new(Agreed::Snapshot {
                        op: planned.op,
                        title,
                        pin: lock(&pin).take(),
                    }),
                }));
            });
            return;
        }
        self.runtime.spawn(async move {
            let planned = match edit {
                Some(edit) => runner::plan(&engine, &installs, id, edit, given).await,
                None => prompted(&engine, &installs, id, action, name, answers, filled_from).await,
            };
            engine.persist().await;
            if reply.is_abandoned() {
                return;
            }
            let nothing = |edit| Planned {
                plan: Plan::default(),
                facts: PlanFacts::nothing_to_do(),
                inputs: 0,
                handle: PlanHandle::new(Agreed::Write(edit)),
            };
            match planned {
                Ok(Computed::Ask(question)) => reply.ask(question),
                Ok(Computed::Write(edit)) => reply.send_checked(Ok(nothing(edit))),
                Ok(Computed::Card { edit, plan, inputs }) => reply.send_checked(Ok(Planned {
                    plan: *plan,
                    facts: PlanFacts::changes(),
                    inputs,
                    handle: PlanHandle::new(Agreed::Write(edit)),
                })),
                Ok(Computed::Download(computed)) => reply.send_checked(Ok(Planned {
                    plan: computed.plan.clone(),
                    facts: computed.facts(),
                    inputs: computed.inputs,
                    handle: PlanHandle::new(Agreed::Download(computed)),
                })),
                Err(e) => reply.send_checked(Err(e)),
            }
        });
    }

    fn plan_update(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        let id = match self.game(call) {
            Ok(id) => id,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let build = call.text("build").map(str::to_string);
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        self.runtime.spawn(async move {
            let planned = async {
                built(&engine, id).await?;
                let title = installs.title(id).await;
                update::plan(&engine, id, title, build).await
            }
            .await;
            engine.persist().await;
            if reply.is_abandoned() {
                return;
            }
            reply.send_checked(planned.and_then(|computed| match computed {
                // Said: a press that did nothing would look broken.
                update::Computed::UpToDate => Err(ErrorView::usage(
                    "Already up to date",
                    "There is nothing to update.",
                )),
                update::Computed::Card {
                    agreed,
                    plan,
                    facts,
                    inputs,
                } => Ok(Planned {
                    plan: *plan,
                    facts,
                    inputs,
                    handle: PlanHandle::new(Agreed::Update(agreed)),
                }),
            }));
        });
    }

    /// One card for every game `ids` names, else every one known to have a newer
    /// build. Planned one after another.
    fn plan_updates(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        if !cfg!(target_os = "linux") {
            return reply.send_checked(Err(errors::unavailable()));
        }
        let ids = match call.arg("ids") {
            Some(Value::List(ids)) => {
                let mut seen = Vec::new();
                for id in ids.iter().filter_map(|id| id.as_str()?.parse::<u64>().ok()) {
                    // A game named twice is updated once.
                    if !seen.contains(&id) {
                        seen.push(id);
                    }
                }
                Some(seen)
            }
            _ => None,
        };
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let planned = this.updates_card(ids, &reply).await;
            this.engine.persist().await;
            if reply.is_abandoned() {
                return;
            }
            reply.send_checked(planned);
        });
    }

    async fn updates_card(
        &self,
        ids: Option<Vec<u64>>,
        reply: &PlanReply,
    ) -> Result<Planned, ErrorView> {
        let games = installed(&self.engine).await?;
        let by_title = self.engine.by_title(&games);
        let mut unchecked = 0;
        let targets: Vec<(u64, String)> = match &ids {
            Some(ids) => ids
                .iter()
                .map(|id| {
                    let named = by_title.iter().find(|g| g.id == *id);
                    (
                        *id,
                        named.map_or_else(|| id.to_string(), |g| g.title.clone()),
                    )
                })
                .collect(),
            None => {
                let linux = |id: &u64| games.get(id).filter(|g| g.linux);
                unchecked = games
                    .values()
                    .filter(|g| g.linux && !g.installer && g.unchecked.is_some())
                    .count();
                by_title
                    .iter()
                    // An offline-installer game is not updated in place.
                    .filter(|g| linux(&g.id).is_some_and(|b| b.update.is_some() && !b.installer))
                    .map(|g| (g.id, g.title.clone()))
                    .collect()
            }
        };
        let (mut cards, mut skipped) = (Vec::new(), Vec::new());
        for (id, title) in targets {
            if reply.is_abandoned() {
                break;
            }
            let card = async {
                self.refuse_busy(id)?;
                built(&self.engine, id).await?;
                update::plan(&self.engine, id, title.clone(), None).await
            }
            .await;
            match card {
                Ok(update::Computed::UpToDate) => {}
                Ok(update::Computed::Card {
                    agreed,
                    plan,
                    facts,
                    inputs,
                }) => cards.push(update::One {
                    id,
                    agreed,
                    plan,
                    facts,
                    inputs,
                }),
                Err(e) => skipped.push((title, e)),
            }
        }
        if cards.is_empty() {
            // Said, not silently nothing: why each game is left out.
            return match skipped.first() {
                None => Ok(Planned {
                    plan: Plan::default(),
                    facts: PlanFacts::nothing_to_do(),
                    inputs: 0,
                    handle: PlanHandle::new(()),
                }),
                Some(_) => Err(ErrorView::usage(
                    "Nothing can be updated",
                    skipped
                        .iter()
                        .map(|(title, e)| format!("{}: {}", errors::clean(title), e.message))
                        .collect::<Vec<_>>()
                        .join(" "),
                )),
            };
        }
        let skipped: Vec<String> = skipped
            .iter()
            .map(|(title, e)| format!("Not included: {}. {}", errors::clean(title), e.message))
            .collect();
        let (agreed, plan, facts, inputs) = update::combined(cards, &skipped, unchecked);
        Ok(Planned {
            plan,
            facts,
            inputs,
            handle: PlanHandle::new(Agreed::Updates(agreed)),
        })
    }

    /// A job for every agreed game. Once one is queued nothing is returned as the
    /// run's failure, which would drop the jobs: it is raised on its own.
    fn queue_updates(
        self: &Arc<Self>,
        games: Vec<(u64, Box<update::Update>)>,
        jobs: &mut Jobs<'_>,
    ) -> Result<(), ErrorView> {
        let (mut queued, mut failed) = (0, None);
        for (id, agreed) in games {
            let title = agreed.title.clone();
            let one = self
                .refuse_busy(id)
                .and_then(|()| self.queue_job(id, &title, snapshots::Op::Update(agreed), jobs));
            match one {
                Ok(()) => queued += 1,
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        match failed {
            Some(e) if queued == 0 => Err(e),
            Some(e) => {
                (self.failed)(e);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn plan_settle(self: &Arc<Self>, call: &Call, way: Direction, reply: PlanReply) {
        let id = match self.game(call) {
            Ok(id) => id,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        self.runtime.spawn(async move {
            let planned = async {
                built(&engine, id).await?;
                let title = installs.title(id).await;
                let named = title.clone();
                tokio::task::spawn_blocking(move || update::plan_settle(id, &named, way))
                    .await
                    .unwrap_or_else(|_| Err(ErrorView::failed("Can't be done now", "it stopped")))
                    .map(|planned| (planned, title))
            }
            .await;
            if reply.is_abandoned() {
                return;
            }
            reply.send_checked(
                planned.map(|((agreed, plan, facts, inputs), title)| Planned {
                    plan,
                    facts,
                    inputs,
                    handle: PlanHandle::new(Agreed::SettleUpdate {
                        agreed: Box::new(agreed),
                        title,
                    }),
                }),
            );
        });
    }

    /// Whether the game is held by a job or about to run, so nothing may remove it.
    fn busy_game(&self, id: u64) -> bool {
        self.installs.live(id) || self.working_on(id) || self.engine.refuse_starting(id).is_err()
    }

    pub(super) fn refuse_busy(&self, id: u64) -> Result<(), ErrorView> {
        self.engine.refuse_starting(id)?;
        if self.busy_game(id) {
            return Err(ErrorView::usage(
                "The game is busy",
                "Try again once the queue has finished with it.",
            ));
        }
        Ok(())
    }

    fn plan_removal(self: &Arc<Self>, call: &Call, reply: PlanReply) {
        let keep_override = call.bool("keep_override").unwrap_or(false);
        // `game.remove` names one game; a prune takes what it finds.
        let id = match call.name() {
            "game.remove" => match self.game(call).and_then(|id| {
                self.refuse_busy(id)?;
                Ok(id)
            }) {
                Ok(id) => Some(id),
                Err(e) => return reply.send_checked(Err(e)),
            },
            _ if !cfg!(target_os = "linux") => {
                return reply.send_checked(Err(errors::unavailable()));
            }
            _ => None,
        };
        let this = Arc::clone(self);
        self.runtime.spawn(async move {
            let planned = tokio::task::spawn_blocking(move || match id {
                Some(id) => remove::plan_remove(&id.to_string(), keep_override),
                None => remove::plan_prune(keep_override, &|id| this.busy_game(id)),
            })
            .await
            .unwrap_or_else(|_| Err(ErrorView::failed("Can't be done now", "it stopped")));
            if reply.is_abandoned() {
                return;
            }
            reply.send_checked(planned.map(|p| Planned {
                plan: p.plan,
                facts: PlanFacts::changes(),
                inputs: p.inputs,
                handle: PlanHandle::new(Agreed::Remove {
                    targets: p.targets,
                    keep_override,
                }),
            }));
        });
    }

    fn plan_move(self: &Arc<Self>, call: &Call, answer: Option<&PromptAnswer>, reply: PlanReply) {
        let id = match self.game(call) {
            Ok(id) => id,
            Err(e) => return reply.send_checked(Err(e)),
        };
        let chosen = call.text("target") == Some("chosen");
        let answers: Vec<PromptAnswer> = answer
            .cloned()
            .into_iter()
            .chain(reply.answers().to_vec())
            .collect();
        let (engine, installs) = (Arc::clone(&self.engine), Arc::clone(&self.installs));
        self.runtime.spawn(async move {
            let planned = async {
                built(&engine, id).await?;
                let title = installs.title(id).await;
                let (pipelines, named) = (engine.pipelines(), title.clone());
                let downloads = engine.download_dir().to_path_buf();
                tokio::task::spawn_blocking(move || {
                    let (backends, _) = pipelines.snapshots();
                    relocate::plan(
                        &id.to_string(),
                        &named,
                        chosen,
                        &answers,
                        &downloads,
                        &backends,
                        pipelines.move_faults(),
                    )
                })
                .await
                .unwrap_or_else(|_| Err(ErrorView::failed("Can't be moved", "it stopped")))
                .map(|computed| (computed, title))
            }
            .await;
            if reply.is_abandoned() {
                return;
            }
            match planned {
                Ok((relocate::Computed::Ask(question), _)) => reply.ask(question),
                Ok((
                    relocate::Computed::Card {
                        agreed,
                        plan,
                        facts,
                        inputs,
                    },
                    title,
                )) => reply.send_checked(Ok(Planned {
                    plan: *plan,
                    facts,
                    inputs,
                    handle: PlanHandle::new(Agreed::Move {
                        agreed: Box::new(agreed),
                        title,
                    }),
                })),
                Err(e) => reply.send_checked(Err(e)),
            }
        });
    }

    /// `Backend::run`: queue the write or the job.
    pub(super) fn run(self: &Arc<Self>, run: Run, jobs: &mut Jobs<'_>) -> Result<(), ErrorView> {
        if remove::ACTIONS.contains(&run.call().name()) {
            let Some(Agreed::Remove {
                targets,
                keep_override,
            }) = run.into_plan().and_then(PlanHandle::take::<Agreed>)
            else {
                return Err(ErrorView::failed("This action can't run", "it has no plan"));
            };
            // A job each: one that can't be queued doesn't stop the rest.
            return each(targets, |target| {
                let (id, title) = (target.id, target.title.clone());
                self.refuse_busy(id)?;
                let op = snapshots::Op::Remove {
                    target,
                    keep_override,
                };
                self.queue_job(id, &title, op, jobs)
            });
        }
        if shelf::ACTIONS.contains(&run.call().name()) {
            return match run.into_plan().and_then(PlanHandle::take::<Agreed>) {
                Some(Agreed::Install(agreed)) => self.queue_install(*agreed, jobs),
                Some(Agreed::Prune(agreed)) => self.queue_prune(*agreed, jobs),
                _ => Err(ErrorView::failed("This action can't run", "it has no plan")),
            };
        }
        if run.call().name() == "updates.apply_all" {
            let Some(Agreed::Updates(games)) = run.into_plan().and_then(PlanHandle::take::<Agreed>)
            else {
                return Err(ErrorView::failed("This action can't run", "it has no plan"));
            };
            return self.queue_updates(games, jobs);
        }
        // It only reads, so a running game doesn't refuse it.
        if cloud_backup::ACTIONS.contains(&run.call().name()) {
            let id = self.free_game(run.call())?;
            let Some(Agreed::Backup { title, held }) =
                run.into_plan().and_then(PlanHandle::take::<Agreed>)
            else {
                return Err(ErrorView::failed("This action can't run", "it has no plan"));
            };
            return self.queue_job(id, &title, snapshots::Op::Backup(held), jobs);
        }
        let id = self.game(run.call())?;
        let name = run.call().name();
        // A planned action runs what was planned.
        let call = run.call().clone();
        let edit = match run.into_plan() {
            Some(plan) => match plan.take::<Agreed>() {
                Some(Agreed::Write(edit)) => edit,
                Some(Agreed::Stop(agreed)) => return self.stop_leftovers(id, agreed),
                Some(Agreed::Saves(run)) => {
                    let title = run.title.clone();
                    return self.queue_job(id, &title, snapshots::Op::Saves(run), jobs);
                }
                Some(Agreed::Download(computed)) => {
                    return self.installs.queue(id, *computed, jobs);
                }
                Some(Agreed::Update(agreed)) => {
                    let title = agreed.title.clone();
                    return self.queue_job(id, &title, snapshots::Op::Update(agreed), jobs);
                }
                Some(Agreed::Dlc(agreed)) => {
                    let title = agreed.title.clone();
                    return self.queue_job(id, &title, snapshots::Op::Dlc(agreed), jobs);
                }
                Some(Agreed::SettleUpdate { agreed, title }) => {
                    let op = snapshots::Op::SettleUpdate(agreed);
                    return self.queue_job(id, &title, op, jobs);
                }
                Some(Agreed::Move { agreed, title }) => {
                    return self.queue_job(id, &title, snapshots::Op::Move(agreed), jobs);
                }
                // Taken above, before there is a single game to speak of.
                Some(
                    Agreed::Backup { .. }
                    | Agreed::Remove { .. }
                    | Agreed::Updates(_)
                    | Agreed::Install(_)
                    | Agreed::Prune(_),
                ) => {
                    return Err(ErrorView::failed("This action can't run", "it has no plan"));
                }
                // Turning it off waits for nothing but the writes before it.
                Some(Agreed::Snapshot {
                    op: snapshots::Op::Auto { on: false, .. },
                    ..
                }) => Edit::AutoOff,
                Some(Agreed::Snapshot { op, title, pin }) => {
                    // The card is answered: a later rollback names a current time.
                    if let Some(pin) = pin {
                        pin.clear();
                    }
                    return self.queue_job(id, &title, op, jobs);
                }
                None => {
                    return Err(ErrorView::failed("This action can't run", "it has no plan"));
                }
            },
            None if !runner::ACTIONS.contains(&name) => {
                return Err(ErrorView::failed("This action can't run", "it has no plan"));
            }
            None => runner::edit(&call)?,
        };
        let queue = lock(&self.queue);
        let Some(queue) = queue.as_ref() else {
            return Ok(());
        };
        self.writing.send_modify(|n| *n += 1);
        if queue.send(Write { id, edit }).is_err() {
            self.writing.send_modify(|n| *n -= 1);
        }
        Ok(())
    }

    /// The game `call` is about, where its settings can be changed now.
    fn game(&self, call: &Call) -> Result<u64, ErrorView> {
        let id = self.free_game(call)?;
        self.engine.refuse_starting(id)?;
        Ok(id)
    }

    /// The game `call` is about, where nothing else is working on it; it may be
    /// running.
    fn free_game(&self, call: &Call) -> Result<u64, ErrorView> {
        if !cfg!(target_os = "linux") {
            return Err(errors::unavailable());
        }
        let id = call
            .text("id")
            .and_then(|id| id.parse::<u64>().ok())
            .ok_or_else(|| refused("the game is unknown"))?;
        if self.installs.live(id) {
            return Err(ErrorView::usage(
                "The game is being set up",
                "Try again once the queue has finished with it.",
            ));
        }
        if self.working_on(id) {
            return Err(ErrorView::usage(
                "The game is busy",
                "Try again once the queue has finished with it.",
            ));
        }
        Ok(id)
    }

    /// Whether a write is asked and not yet done.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn busy(&self) -> bool {
        *self.writing.borrow() > 0 || *self.going.borrow() > 0
    }

    /// The count of writes asked and not yet done.
    #[cfg(test)]
    pub(crate) fn writes(&self) -> &watch::Sender<usize> {
        &self.writing
    }

    /// Take nothing more, cancel the jobs that wait, and wait for what was asked to
    /// be written and for a running job.
    pub(crate) async fn shutdown(&self) {
        lock(&self.queue).take();
        self.close_jobs();
        self.close_installs();
        for mut count in [self.writing.subscribe(), self.going.subscribe()] {
            // The senders live as long as `self`, so this only ends at zero.
            let _ = count.wait_for(|&n| n == 0).await;
        }
    }
}

/// Do `one` for every item, whatever fails; the first failure is what is returned.
fn each<T>(
    items: Vec<T>,
    mut one: impl FnMut(T) -> Result<(), ErrorView>,
) -> Result<(), ErrorView> {
    let mut failed = None;
    for item in items {
        if let Err(e) = one(item) {
            failed.get_or_insert(e);
        }
    }
    failed.map_or(Ok(()), Err)
}

/// An argument the app can't take. The message never quotes it.
fn refused(why: &str) -> ErrorView {
    ErrorView::usage("This action can't run", why)
}

/// Takes a rollback card's pinned time, once the plan knows it needs one.
type StampFn = Box<dyn FnOnce() -> String + Send>;

/// A snapshot action's plan, off the runtime's workers, and the game's title.
async fn snapshot_plan(
    engine: &Arc<Engine>,
    installs: &Installs,
    id: u64,
    call: Call,
    answers: Vec<PromptAnswer>,
    stamp: Option<StampFn>,
) -> Result<(snapshots::Planned, String), ErrorView> {
    built(engine, id).await?;
    let title = installs.title(id).await;
    let files = if call.name() == "snapshot.rollback" {
        build_files(engine, id).await
    } else {
        None
    };
    let (pipelines, named) = (engine.pipelines(), title.clone());
    tokio::task::spawn_blocking(move || {
        let (backends, keep_auto) = pipelines.snapshots();
        let gogid = id.to_string();
        if call.name() == "snapshot.rollback" {
            snapshots::plan_rollback(&gogid, &named, &backends, &call, keep_auto, files, || {
                stamp.map(|f| f())
            })
        } else {
            snapshots::plan(&gogid, &named, &backends, &call, &answers)
        }
    })
    .await
    .unwrap_or_else(|_| Err(ErrorView::failed("Can't be done now", "it stopped")))
    .map(|planned| (planned, title))
}

/// The build's file list for a rollback, as the CLI fetches it when the depot
/// cache lacks the game's build. `None`, signed out or offline, and the card then
/// says it checked without a list.
async fn build_files(engine: &Engine, id: u64) -> Option<BuildFiles> {
    let want = tokio::task::spawn_blocking(move || rollback::depot_fetch_wanted(&id.to_string()))
        .await
        .ok()
        .flatten()?;
    engine.access_token().await.ok()?;
    let session = engine.session().await.ok()??;
    rollback::fetch_build_files(session.gog_warp_core()?, &want).await
}

/// What a prompted action comes to, off the runtime's workers.
async fn prompted(
    engine: &Engine,
    installs: &Installs,
    id: u64,
    action: &'static str,
    name: Option<String>,
    answers: Vec<PromptAnswer>,
    filled_from: Option<u64>,
) -> Result<Computed, ErrorView> {
    if action.starts_with("env.") {
        for_linux(engine, id).await?;
    } else {
        built(engine, id).await?;
    }
    let title = installs.title(id).await;
    tokio::task::spawn_blocking(move || {
        let name = name.as_deref();
        prompts::plan(&id.to_string(), &title, action, name, &answers, filled_from)
    })
    .await
    .unwrap_or_else(|_| Err(ErrorView::failed("Not changed", "it stopped")))
}

/// A game's environment can be set before it is set up, but not for a Mac build,
/// which never reads Linux keys.
async fn for_linux(engine: &Engine, id: u64) -> Result<(), ErrorView> {
    let installed = installed(engine).await?;
    if installed.get(&id).is_some_and(|game| !game.linux) {
        return Err(ErrorView::usage(
            "Not a Linux build",
            "This game is set up as a Mac app.",
        ));
    }
    Ok(())
}

async fn installed(engine: &Engine) -> Result<Arc<Installed>, ErrorView> {
    engine
        .installed()
        .await
        .map_err(|e| ErrorView::failed("The game could not be read", errors::clean(&e.to_string())))
}

/// Only a game set up for Linux here has these settings.
pub(super) async fn built(engine: &Engine, id: u64) -> Result<(), ErrorView> {
    built_for(engine, id, true).await
}

/// A game set up here, for Linux or as a Mac app.
pub(super) async fn built_for(engine: &Engine, id: u64, linux: bool) -> Result<(), ErrorView> {
    if installed(engine)
        .await?
        .get(&id)
        .is_some_and(|game| game.linux == linux)
    {
        Ok(())
    } else {
        Err(ErrorView::usage(
            "Not set up on this machine",
            "Set the game up first.",
        ))
    }
}

async fn make(engine: &Engine, hears: &Hears, write: Write) {
    let Write { id, edit } = write;
    // Nothing to write, so nothing to refuse and nothing to read again.
    if matches!(edit, Edit::Nothing) {
        return;
    }
    // The environment is the one thing set before a game is.
    let allowed = if matches!(
        edit,
        Edit::SetEnv { .. } | Edit::UnsetEnv(_) | Edit::RemoveEnv(_)
    ) {
        for_linux(engine, id).await
    } else {
        built(engine, id).await
    };
    if let Err(e) = allowed {
        return (hears.failed)(e);
    }
    let secretive = edit.secretive();
    let pipelines = engine.pipelines();
    let done = tokio::task::spawn_blocking(move || edit.apply(&id.to_string(), pipelines.as_ref()))
        .await
        .unwrap_or_else(|_| Err(ErrorView::failed("Not changed", "it stopped")));
    match done {
        // Nothing shows them yet (#817). Those about words or values may quote
        // them, and their cards said what mattered.
        Ok(warnings) if secretive => {
            tracing::debug!("{} warnings", warnings.len());
        }
        Ok(warnings) => {
            for warning in warnings {
                tracing::warn!("{}", errors::log_line(&warning));
            }
        }
        Err(e) => (hears.failed)(e),
    }
    // Also after a failure: part of it may be written.
    (hears.changed)(id);
}

#[cfg(test)]
mod each_tests {
    use super::*;

    #[test]
    fn one_that_fails_does_not_stop_the_rest() {
        let mut done = Vec::new();
        let result = each(vec![1, 2, 3], |n| {
            done.push(n);
            if n == 2 { Err(refused("two")) } else { Ok(()) }
        });
        assert_eq!(done, [1, 2, 3]);
        assert!(result.is_err());
    }
}
