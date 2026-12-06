//! The DLC actions over core's planning on a made-up GOG ([`dc::MadeUp`]) and runs
//! that only edit the made-up home. Each test runs its body in a child process.

use std::time::{Duration, Instant};

use std::sync::Arc;

use gogo::app::AppContext;
use gogo::config::{Config, UmuMode};
use gogo::engine::events::ProgressEvent;
use gogo::engine::job::JobScope;
use gogo::gog::content::{self, Lane};
use gogo::gog::depot::{DepotError, DepotEvent};
use gogo::gog::lay::Direction;
use gogo::linuxapp::dlc::{AddError, Game};
use gogo::linuxapp::dlc_change::{self as dc, PlanError, PlanOptions, Planned, RunError};
use gogo::linuxapp::dlc_installer::InstallerDlc;
use gogo::linuxapp::umu;
use gogo_contract::{Value, actions};
use gogo_gui_model::{
    HOLD, Invocation, JobKind, JobState, Modal, PromptAnswer, PromptSpec, SourceKey, Strength,
};
use tokio::runtime::Handle;

use super::super::super::install::{DlcAsk, DlcDepotRun, DlcInstallerRun};
use super::super::super::local_tests::{ID, build_game, isolated_in, root};
use super::super::super::tests::{NoCloud, SignedIn, field};
use super::{Driven, TREE, first_job, game_file, job_is, marker, on_b1, run, type_title};

const EPISODE: u64 = 777_001;
const SECOND: u64 = 777_002;

fn made_up() -> dc::MadeUp {
    dc::MadeUp {
        product: ID.parse().expect("a number"),
        tree: TREE.to_string(),
        dlcs: vec![
            (EPISODE, "Extra Pack".to_string()),
            (SECOND, "Second Pack".to_string()),
        ],
        owned: vec![EPISODE, SECOND],
    }
}

pub(super) fn plan(
    ctx: &Arc<AppContext>,
    game: &Game,
    ask: &DlcAsk,
    opts: &PlanOptions,
) -> Result<Planned, PlanError> {
    if marker("offline").is_file() {
        return Err(PlanError::Depot(DepotError::Library(
            "https://secret.example/token".to_string(),
        )));
    }
    let source = made_up();
    Handle::current().block_on(async {
        match ask {
            DlcAsk::Add(wanted) => dc::plan_add(&source, ctx, game, wanted, opts).await,
            DlcAsk::Remove(ids) => dc::plan_remove(&source, game, ids, opts).await,
            DlcAsk::Finish => dc::plan_finish(&source, ctx, game, opts).await,
        }
    })
}

/// Waits while `name` is there; bounded, so a failed test ends.
fn wait_while(name: &str, mut stop: impl FnMut() -> bool) -> bool {
    let given_up = Instant::now() + Duration::from_secs(30);
    while marker(name).is_file() && Instant::now() < given_up {
        if stop() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Write the DLC the game has now.
fn record(game: &Game, ids: &[u64], add: bool) {
    let mut now = content::load(&game.dirs.root)
        .expect("content.toml")
        .expect("there");
    now.dlc.retain(|d| !ids.contains(&d.id));
    if add {
        now.dlc.extend(ids.iter().map(|&id| content::DlcRow {
            id,
            title: format!("DLC {id}"),
            build_id: None,
            version: None,
            added: None,
        }));
    }
    content::write(&game.dirs.root, &now).expect("written");
}

/// `slow` waits for the cancel in the download, which leaves an add's record, and
/// `fail` fails.
pub(super) fn depot_run(run: DlcDepotRun<'_>) -> Result<Vec<String>, RunError> {
    let DlcDepotRun {
        game,
        planned,
        cancel,
        limit,
        fetched,
        progress,
        emit,
        ..
    } = run;
    std::fs::write(marker("limit"), format!("{limit:?}")).expect("recorded");
    let (ids, add): (Vec<u64>, bool) = match planned {
        Planned::DepotAdd(a) => (
            a.plan
                .dlcs
                .iter()
                .filter_map(|d| d.id.parse().ok())
                .collect(),
            true,
        ),
        Planned::DepotRemove(r) => (r.plan.removing.iter().map(|d| d.id).collect(), false),
        other => panic!("{other:?}"),
    };
    if add && marker("slow").is_file() {
        // Past the pace, so that the job reports it.
        std::thread::sleep(Duration::from_millis(250));
        progress(&DepotEvent::Downloading {
            downloaded: 5,
            written: 5,
            total_download: 20,
            total_size: 20,
        });
    }
    std::fs::write(marker("downloading"), b"").expect("a marker");
    if !wait_while("slow", || cancel.is_cancelled()) {
        if add {
            let record = download_record(game, &ids);
            std::fs::write(game.dirs.root.join("dlc-download.json"), record).expect("written");
        }
        return Err(RunError::Depot(DepotError::Library("cancelled".into())));
    }
    if marker("fail").is_file() {
        return Err(RunError::Depot(DepotError::Library(
            "https://secret.example/token".to_string(),
        )));
    }
    fetched();
    emit(&ProgressEvent::GameFilesStarted {
        method: "copy".into(),
        bytes: 1,
        dir: game.dirs.game.clone(),
        kind: Some("dlc".into()),
        files: Some(1),
    });
    wait_while("laying", || false);
    record(game, &ids, add);
    Ok(Vec::new())
}

/// An add's download record, fetching into the game's own staging dir.
fn download_record(game: &Game, ids: &[u64]) -> String {
    let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
    format!(
        r#"{{"source":"{}","adding":[{}]}}"#,
        game.dirs.root.join(".dlc-staging").display(),
        ids.join(",")
    )
}

pub(super) fn installers(
    scope: &JobScope,
    add: &dc::InstallerAdd,
) -> Result<Vec<InstallerDlc>, dc::InstallersError> {
    std::fs::write(marker("downloading"), b"").expect("a marker");
    if !wait_while("slow", || scope.cancel_token().is_cancelled()) {
        return Err(dc::InstallersError::Cancelled);
    }
    Ok(add
        .dlcs
        .iter()
        .map(|d| InstallerDlc {
            id: d.id,
            title: d.title.clone(),
            setup: root().join("setup.exe"),
            version: Some("1.0".to_string()),
        })
        .collect())
}

/// The journal of an installer-lane change of `ids`.
fn journal(ids: &[u64], remove: bool) -> String {
    let dlcs: Vec<String> = ids
        .iter()
        .map(|id| format!(r#"{{"id":{id},"title":"DLC {id}"}}"#))
        .collect();
    let dlcs = dlcs.join(",");
    let which = if remove {
        format!(r#""adding":[],"kind":"remove","removing":[{dlcs}]"#)
    } else {
        format!(r#""adding":[{dlcs}]"#)
    };
    format!(
        r#"{{"gogid":"{ID}","lane":"installer","buildId":"","language":"en",{which},
        "source":"/nowhere","sourceIsCache":false,"moves":false,"files":[],"replaced":[],
        "dirs":[]}}"#
    )
}

/// One "installer" at a time, each waiting while `installing` is there.
pub(super) fn installer_add(
    installers: Vec<InstallerDlc>,
    run: DlcInstallerRun<'_>,
) -> Result<Vec<String>, AddError> {
    let ids: Vec<u64> = installers.iter().map(|d| d.id).collect();
    for (n, id) in ids.iter().enumerate() {
        if (run.stop)() {
            std::fs::write(
                run.game.dirs.root.join("dlc-journal.json"),
                journal(&ids, false),
            )?;
            return Err(AddError::Interrupted("installers", "stopped".into()));
        }
        (run.starting)(ids.len() - n - 1);
        std::fs::write(marker(&format!("running-{id}")), b"")?;
        wait_while("installing", || false);
        wait_while(&format!("installing-{id}"), || false);
    }
    record(run.game, &ids, true);
    Ok(Vec::new())
}

/// Drops the records, as uninstallers that did their work would.
pub(super) fn installer_remove(
    remove: &dc::InstallerRemove,
    run: DlcInstallerRun<'_>,
) -> Result<Vec<String>, AddError> {
    let ids: Vec<u64> = remove.plan.removing.iter().map(|d| d.id).collect();
    (run.starting)(0);
    record(run.game, &ids, false);
    match std::fs::remove_file(run.game.dirs.root.join("dlc-journal.json")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    Ok(Vec::new())
}

pub(super) fn recover(game: &mut Game) -> Result<Option<Direction>, AddError> {
    std::fs::remove_file(game.dirs.root.join("dlc-journal.json"))?;
    std::fs::write(marker("recovered"), b"")?;
    Ok(Some(Direction::Forward))
}

fn isolated(test: &str) -> bool {
    isolated_in("core::actions::tests::dlc", test, false)
}

/// A built depot-lane game with no DLC.
fn depot_game(dlc: bool) {
    build_game();
    on_b1(ID, dlc);
}

/// A built offline-installer game with no recorded language.
fn installer_game() {
    build_game();
    on_b1(ID, false);
    let dir = game_file("");
    let mut now = content::load(&dir).expect("content.toml").expect("there");
    (now.lane, now.build_id, now.language) = (Lane::Installer, None, None);
    content::write(&dir, &now).expect("written");
    umu::store_at(&Config::path(), UmuMode::System).expect("the config");
}

/// An offline-installer game with the DLC `ids` recorded.
fn installer_game_with(ids: &[u64]) {
    installer_game();
    let dir = game_file("");
    let mut now = content::load(&dir).expect("content.toml").expect("there");
    now.dlc = ids
        .iter()
        .map(|&id| content::DlcRow {
            id,
            title: format!("DLC {id}"),
            build_id: None,
            version: None,
            added: None,
        })
        .collect();
    content::write(&dir, &now).expect("written");
}

/// Whether `game.dlc` says that DLC `id` is installed.
fn row_installed(d: &Driven, key: &SourceKey, id: u64) -> Option<bool> {
    let Value::List(rows) = d.model.value(key)? else {
        return None;
    };
    let row = rows
        .iter()
        .find(|row| field(row, "id") == &Value::str(id.to_string()))?;
    Some(field(row, "installed") == &Value::Bool(true))
}

async fn signed_out() -> Driven {
    Driven::over(Arc::new(SignedIn(false)), Arc::new(NoCloud)).await
}

fn installed() -> Vec<u64> {
    content::load(&game_file(""))
        .expect("content.toml")
        .expect("there")
        .dlc
        .iter()
        .map(|d| d.id)
        .collect()
}

/// The card now asked: its text.
async fn card(app: &mut Driven) -> (gogo_gui_model::Ticket, String) {
    app.until("a plan card", |d| {
        matches!(d.model.modal(), Some(Modal::PlanCard { .. }))
    })
    .await;
    let Some(Modal::PlanCard { ticket, plan, .. }) = app.model.modal() else {
        unreachable!("just seen");
    };
    (ticket, format!("{plan:?}"))
}

async fn cancel_card(app: &mut Driven) -> String {
    let (ticket, said) = card(app).await;
    app.model.cancel(ticket);
    app.model.pump();
    said
}

/// Confirm the card and hold its button.
async fn confirm_and_hold(app: &mut Driven) -> String {
    let said = app.confirm().await;
    app.until("the hold", |d| {
        matches!(d.model.modal(), Some(Modal::Strong { .. }))
    })
    .await;
    let Some(Modal::Strong {
        ticket, strength, ..
    }) = app.model.modal()
    else {
        unreachable!("just seen");
    };
    assert_eq!(strength, &Strength::Hold);
    let press = app.press(ticket);
    app.model.hold_start(ticket, press);
    app.model.tick(press.at + HOLD);
    app.model.pump();
    said
}

/// Close the hold of a card after confirming it. The card's text.
async fn cancel_strong(app: &mut Driven) -> String {
    let said = app.confirm().await;
    app.until("the hold", |d| {
        matches!(d.model.modal(), Some(Modal::Strong { .. }))
    })
    .await;
    let ticket = app.model.modal().expect("the screen").ticket();
    app.model.cancel(ticket);
    app.model.pump();
    said
}

fn last_job(d: &Driven) -> Option<gogo_gui_model::JobStatus> {
    let id = d.model.jobs().ids().last()?.clone();
    d.model.jobs().status(&id).cloned()
}

async fn last_ends(app: &mut Driven, jobs: usize) -> gogo_gui_model::JobStatus {
    app.until("the job to end", |d| {
        d.model.jobs().ids().count() == jobs && last_job(d).is_some_and(|j| j.state.is_terminal())
    })
    .await;
    last_job(app).expect("the job")
}

fn cancel_job(app: &mut Driven) {
    let id = app.model.jobs().ids().next().expect("the job").clone();
    let invocation = Invocation::new(actions::action("job.cancel").expect("an action"))
        .arg("job", Value::str(id.as_str()));
    let event = app.event();
    app.model.invoke(&invocation, event);
    app.model.pump();
}

fn add_all(app: &mut Driven) {
    app.invoke("dlc.add", &[("dlc", Value::str("all"))]);
}

/// Waits until `game` says so: the source is read again after a job.
async fn dlc_state_is(app: &mut Driven, state: &str, abandonable: bool) {
    let key = SourceKey::new("game", &[ID]).expect("a source");
    app.model.watch(&key);
    app.until("the game's DLC state", |d| {
        d.model.value(&key).is_some_and(|game| {
            field(game, "dlc_state") == &Value::str(state)
                && field(game, "dlc_abandonable") == &Value::Bool(abandonable)
        })
    })
    .await;
}

#[test]
fn an_add_asks_on_its_card_and_a_removal_asks_for_the_title() {
    if !isolated("an_add_asks_on_its_card_and_a_removal_asks_for_the_title") {
        return;
    }
    depot_game(false);
    run(async {
        let mut app = Driven::new().await;
        add_all(&mut app);
        let said = cancel_card(&mut app).await;
        for part in [
            "Add Extra Pack, Second Pack to Made Up?",
            "No snapshot is taken first",
            "Download, at most",
            "Its files are put into the game",
            "download cache",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(installed().is_empty());
        assert!(app.model.jobs().ids().next().is_none());

        add_all(&mut app);
        app.confirm().await;
        let job = last_ends(&mut app, 1).await;
        assert_eq!((job.kind, job.state), (JobKind::DlcAdd, JobState::Done));
        assert_eq!(installed(), [EPISODE, SECOND]);

        add_all(&mut app);
        let said = app.error().await;
        assert!(said.contains("Nothing to add"), "{said}");
        // One row names its own DLC.
        let one = Value::str(EPISODE.to_string());
        app.invoke("dlc.add", &[("dlc", one.clone())]);
        let said = app.error().await;
        assert!(said.contains("already installed"), "{said}");

        app.invoke("dlc.remove", &[("dlc", one)]);
        let said = app.confirm().await;
        for part in ["Saves made with", "may not load", "are deleted"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        type_title(&mut app).await;
        let job = last_ends(&mut app, 2).await;
        assert_eq!((job.kind, job.state), (JobKind::DlcRemove, JobState::Done));
        assert_eq!(installed(), [SECOND]);
    });
}

#[test]
fn a_stopped_download_is_finished_or_abandoned() {
    if !isolated("a_stopped_download_is_finished_or_abandoned") {
        return;
    }
    depot_game(false);
    std::fs::write(marker("slow"), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        add_all(&mut app);
        app.confirm().await;
        app.until("the download", |_| marker("downloading").is_file())
            .await;
        assert!(first_job(&app).expect("the job").stoppable);
        // Its download says its bytes (#960); one look gives no rate yet.
        app.until("the bytes", |d| {
            first_job(d).is_some_and(|j| (j.bytes, j.total) == (Some(5), Some(20)))
        })
        .await;
        assert_eq!(first_job(&app).expect("the job").rate, None);
        // While it runs, no other DLC change and no update of the game.
        for action in ["dlc.abandon", "dlc.finish", "game.update"] {
            app.invoke(action, &[]);
            let said = app.error().await;
            assert!(said.contains("busy"), "{action}: {said}");
        }
        cancel_job(&mut app);
        app.until("stopped", |d| job_is(d, JobState::Cancelled))
            .await;
        assert!(installed().is_empty());
        dlc_state_is(&mut app, "add_stopped", true).await;
        add_all(&mut app);
        let said = app.error().await;
        assert!(said.contains("DLC tab"), "{said}");

        app.invoke("dlc.finish", &[]);
        let said = cancel_card(&mut app).await;
        assert!(said.contains("Finish adding to Made Up?"), "{said}");
        assert!(said.contains("Continues a change"), "{said}");

        app.invoke("dlc.abandon", &[]);
        let said = confirm_and_hold(&mut app).await;
        assert!(said.contains("partly downloaded"), "{said}");
        let job = last_ends(&mut app, 2).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        assert!(!job.stoppable || job.state.is_terminal());
        assert!(!game_file("dlc-download.json").exists());
        dlc_state_is(&mut app, "none", false).await;
        app.invoke("dlc.abandon", &[]);
        let said = app.error().await;
        assert!(said.contains("Nothing to abandon"), "{said}");
    });
}

#[test]
fn files_being_laid_are_not_stopped() {
    if !isolated("files_being_laid_are_not_stopped") {
        return;
    }
    depot_game(false);
    std::fs::write(marker("laying"), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        add_all(&mut app);
        app.confirm().await;
        app.until("the lay", |d| first_job(d).is_some_and(|j| !j.stoppable))
            .await;
        cancel_job(&mut app);
        assert!(job_is(&app, JobState::Running));
        std::fs::remove_file(marker("laying")).expect("the marker");
        app.until("done", |d| job_is(d, JobState::Done)).await;
        assert_eq!(installed(), [EPISODE, SECOND]);
    });
}

#[test]
fn failures_are_said_in_the_apps_words() {
    if !isolated("failures_are_said_in_the_apps_words") {
        return;
    }
    depot_game(false);
    std::fs::write(marker("offline"), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        add_all(&mut app);
        let said = app.error().await;
        assert!(said.contains("could not be reached"), "{said}");
        assert!(!said.contains("secret"), "{said}");
        std::fs::remove_file(marker("offline")).expect("the marker");

        std::fs::write(marker("fail"), b"").expect("a marker");
        add_all(&mut app);
        app.confirm().await;
        let job = last_ends(&mut app, 1).await;
        assert_eq!(job.state, JobState::Failed);
        let error = job.error.expect("said");
        assert_eq!(error.title, "The DLC was not added");
        assert!(!format!("{error:?}").contains("secret"), "{error:?}");
        app.error().await;

        app.invoke("dlc.finish", &[]);
        let said = app.error().await;
        assert!(said.contains("Nothing to finish"), "{said}");
        app.invoke("dlc.add", &[("dlc", Value::str("5"))]);
        let said = app.error().await;
        assert!(said.contains("isn't one of"), "{said}");
    });
}

#[test]
fn a_running_game_is_left_alone_at_the_card_and_at_the_job() {
    if !isolated("a_running_game_is_left_alone_at_the_card_and_at_the_job") {
        return;
    }
    depot_game(false);
    run(async {
        let mut app = Driven::new().await;
        add_all(&mut app);
        card(&mut app).await;
        let stat = std::fs::read_to_string("/proc/self/stat").expect("this process");
        let start = stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.split_whitespace().nth(19))
            .expect("its start time");
        let live = game_file(".launchers");
        std::fs::create_dir_all(&live).expect("a folder");
        std::fs::write(live.join(std::process::id().to_string()), start).expect("a record");
        // Confirming plans again, which sees it.
        app.confirm().await;
        let said = app.error().await;
        assert!(said.contains("running"), "{said}");
        assert!(app.model.jobs().ids().next().is_none());
        assert!(installed().is_empty());
    });
}

#[test]
fn an_installer_add_asks_the_language_and_stops_between_installers() {
    if !isolated("an_installer_add_asks_the_language_and_stops_between_installers") {
        return;
    }
    installer_game();
    std::fs::write(marker(&format!("installing-{EPISODE}")), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        add_all(&mut app);
        let asked = app.answer(|_| PromptAnswer::Choice(0)).await;
        let PromptSpec::Choice { options, .. } = asked else {
            panic!("{asked:?}");
        };
        assert_eq!(options, ["en"]);
        let said = app.confirm().await;
        for part in [
            "Download the DLC installers",
            "can't be stopped midway",
            "Proton is downloaded first",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        app.until("the first installer", |_| {
            marker(&format!("running-{EPISODE}")).is_file()
        })
        .await;
        // Another is still to start: it can be stopped.
        assert!(first_job(&app).expect("the job").stoppable);
        cancel_job(&mut app);
        let job = first_job(&app).expect("the job");
        assert_eq!((job.state, job.stoppable), (JobState::Running, false));
        std::fs::remove_file(marker(&format!("installing-{EPISODE}"))).expect("the marker");
        app.until("stopped", |d| job_is(d, JobState::Cancelled))
            .await;
        assert!(!marker(&format!("running-{SECOND}")).exists());
        assert!(game_file("dlc-journal.json").is_file());
        dlc_state_is(&mut app, "add_stopped", true).await;

        app.invoke("dlc.abandon", &[]);
        let said = confirm_and_hold(&mut app).await;
        for part in ["half installed", "snapshot"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        let job = last_ends(&mut app, 2).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        assert!(!game_file("dlc-journal.json").exists());
    });
}

#[test]
fn the_last_installer_is_not_stopped() {
    if !isolated("the_last_installer_is_not_stopped") {
        return;
    }
    installer_game();
    std::fs::write(marker(&format!("installing-{SECOND}")), b"").expect("a marker");
    run(async {
        let mut app = Driven::new().await;
        add_all(&mut app);
        app.answer(|_| PromptAnswer::Choice(0)).await;
        app.confirm().await;
        app.until("the last installer", |d| {
            marker(&format!("running-{SECOND}")).is_file()
                && first_job(d).is_some_and(|j| !j.stoppable)
        })
        .await;
        cancel_job(&mut app);
        assert!(job_is(&app, JobState::Running));
        std::fs::remove_file(marker(&format!("installing-{SECOND}"))).expect("the marker");
        app.until("done", |d| job_is(d, JobState::Done)).await;
        assert_eq!(installed(), [EPISODE, SECOND]);
    });
}

#[test]
fn finishing_a_stopped_removal_asks_for_the_title() {
    if !isolated("finishing_a_stopped_removal_asks_for_the_title") {
        return;
    }
    depot_game(true);
    // A removal that stopped while it laid its files.
    let journal = journal(&[EPISODE], true).replace("\"installer\"", "\"depot\"");
    std::fs::write(game_file("dlc-journal.json"), journal).expect("a journal");
    run(async {
        let mut app = Driven::new().await;
        dlc_state_is(&mut app, "remove_stopped", false).await;
        app.invoke("dlc.abandon", &[]);
        let said = app.error().await;
        assert!(said.contains("finish it instead"), "{said}");
        for action in ["game.update", "game.update_finish"] {
            app.invoke(action, &[]);
            let said = app.error().await;
            assert!(said.contains("DLC tab"), "{action}: {said}");
        }

        app.invoke("dlc.finish", &[]);
        let said = app.confirm().await;
        assert!(said.contains("Finish removing from Made Up?"), "{said}");
        type_title(&mut app).await;
        let job = last_ends(&mut app, 1).await;
        assert_eq!((job.kind, job.state), (JobKind::DlcRemove, JobState::Done));
        assert!(marker("recovered").is_file());
    });
}

#[test]
fn finishing_a_lay_or_clearing_a_leftover_record_needs_no_sign_in() {
    if !isolated("finishing_a_lay_or_clearing_a_leftover_record_needs_no_sign_in") {
        return;
    }
    // An add that stopped while it laid its files.
    depot_game(false);
    let journal = journal(&[EPISODE], false).replace("\"installer\"", "\"depot\"");
    std::fs::write(game_file("dlc-journal.json"), journal).expect("a journal");
    run(async {
        // Signed out, as an expired token with no network leaves it.
        let mut app = signed_out().await;
        dlc_state_is(&mut app, "add_stopped", false).await;
        app.invoke("dlc.finish", &[]);
        app.confirm().await;
        let job = last_ends(&mut app, 1).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        assert!(marker("recovered").is_file());

        // A record left after its change was committed: the DLC is there.
        let game = dc_game();
        record(&game, &[SECOND], true);
        let left = download_record(&game, &[SECOND]);
        std::fs::write(game_file("dlc-download.json"), left).expect("a record");
        app.invoke("dlc.finish", &[]);
        let said = app.confirm().await;
        assert!(said.contains("leftover record"), "{said}");
        let job = last_ends(&mut app, 2).await;
        assert_eq!(job.state, JobState::Done, "{:?}", job.error);
        assert!(!game_file("dlc-download.json").exists());
    });
}

#[test]
fn an_installer_removal_needs_no_sign_in() {
    if !isolated("an_installer_removal_needs_no_sign_in") {
        return;
    }
    installer_game_with(&[EPISODE, SECOND]);
    run(async {
        let mut app = signed_out().await;
        app.invoke("dlc.remove", &[("dlc", Value::str(EPISODE.to_string()))]);
        let said = app.confirm().await;
        for part in ["Only the record of", "may not load"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        type_title(&mut app).await;
        let job = last_ends(&mut app, 1).await;
        assert_eq!(
            (job.kind, job.state),
            (JobKind::DlcRemove, JobState::Done),
            "{:?}",
            job.error
        );
        assert_eq!(installed(), [SECOND]);
        // An add reads GOG.
        add_all(&mut app);
        let said = app.error().await;
        assert!(said.contains("Sign in"), "{said}");
    });
}

#[test]
fn a_stopped_installer_removal_is_finished_or_abandoned_signed_out() {
    if !isolated("a_stopped_installer_removal_is_finished_or_abandoned_signed_out") {
        return;
    }
    installer_game_with(&[EPISODE, SECOND]);
    std::fs::write(game_file("dlc-journal.json"), journal(&[EPISODE], true)).expect("a journal");
    run(async {
        let mut app = signed_out().await;
        dlc_state_is(&mut app, "remove_stopped", true).await;
        app.invoke("dlc.abandon", &[]);
        let said = cancel_strong(&mut app).await;
        assert!(said.contains("stays removed"), "{said}");

        app.invoke("dlc.finish", &[]);
        let said = app.confirm().await;
        assert!(said.contains("Finish removing from Made Up?"), "{said}");
        type_title(&mut app).await;
        let job = last_ends(&mut app, 1).await;
        assert_eq!(
            (job.kind, job.state),
            (JobKind::DlcRemove, JobState::Done),
            "{:?}",
            job.error
        );
        assert_eq!(installed(), [SECOND]);
        dlc_state_is(&mut app, "none", false).await;
    });
}

#[test]
fn a_stopped_installer_add_is_finished() {
    if !isolated("a_stopped_installer_add_is_finished") {
        return;
    }
    installer_game();
    std::fs::write(game_file("dlc-journal.json"), journal(&[EPISODE], false)).expect("a journal");
    run(async {
        // Finishing an add reads GOG.
        let mut app = signed_out().await;
        app.invoke("dlc.finish", &[]);
        let said = app.error().await;
        assert!(said.contains("Sign in"), "{said}");

        let mut app = Driven::new().await;
        app.invoke("dlc.finish", &[]);
        app.answer(|_| PromptAnswer::Choice(0)).await;
        let said = app.confirm().await;
        assert!(said.contains("Finish adding to Made Up?"), "{said}");
        let job = last_ends(&mut app, 1).await;
        assert_eq!(
            (job.kind, job.state),
            (JobKind::DlcAdd, JobState::Done),
            "{:?}",
            job.error
        );
        assert_eq!(installed(), [EPISODE]);
    });
}

#[test]
fn a_change_waits_behind_a_download_and_takes_the_rate_limit() {
    if !isolated("a_change_waits_behind_a_download_and_takes_the_rate_limit") {
        return;
    }
    depot_game(false);
    run(async {
        let mut app = Driven::new().await;
        let limit = Invocation::new(actions::action("queue.set_rate_limit").expect("an action"))
            .arg("rate", Value::Num(1_000_000.0));
        let event = app.event();
        app.model.invoke(&limit, event);
        // A download holds the game.
        let mut download = app
            .model
            .backend()
            .downloads()
            .lease(ID.parse().expect("a number"));
        download.turn().await;
        add_all(&mut app);
        app.confirm().await;
        app.until("the job", |d| first_job(d).is_some()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        app.model.pump();
        assert!(job_is(&app, JobState::Queued));
        assert!(!marker("downloading").exists());
        drop(download);
        app.until("done", |d| job_is(d, JobState::Done)).await;
        let said = std::fs::read_to_string(marker("limit")).expect("run");
        assert_eq!(said, "Some(1000000)");
    });
}

#[test]
fn a_queued_change_does_nothing_to_a_game_rebuilt_meanwhile() {
    if !isolated("a_queued_change_does_nothing_to_a_game_rebuilt_meanwhile") {
        return;
    }
    depot_game(false);
    run(async {
        let mut app = Driven::new().await;
        let mut download = app
            .model
            .backend()
            .downloads()
            .lease(ID.parse().expect("a number"));
        download.turn().await;
        add_all(&mut app);
        app.confirm().await;
        app.until("the job", |d| first_job(d).is_some()).await;
        // Another process updates the game while the job waits.
        let dir = game_file("");
        let mut now = content::load(&dir).expect("content.toml").expect("there");
        now.build_id = Some("another".to_string());
        content::write(&dir, &now).expect("written");
        drop(download);
        app.until("failed", |d| job_is(d, JobState::Failed)).await;
        assert!(!marker("downloading").exists(), "nothing was fetched");
        assert!(installed().is_empty());
    });
}

#[test]
fn the_dlc_rows_are_read_again_after_a_change_and_on_opening_the_page() {
    if !isolated("the_dlc_rows_are_read_again_after_a_change_and_on_opening_the_page") {
        return;
    }
    // The made-up GOG's own DLC of the game.
    const LISTED: u64 = 12;
    installer_game_with(&[LISTED]);
    run(async {
        let mut app = Driven::new().await;
        let key = SourceKey::new("game.dlc", &[ID]).expect("a source");
        app.model.watch(&key);
        app.until("installed", |d| {
            row_installed(d, &key, LISTED) == Some(true)
        })
        .await;
        app.invoke("dlc.remove", &[("dlc", Value::str(LISTED.to_string()))]);
        app.confirm().await;
        type_title(&mut app).await;
        app.until("not installed", |d| {
            row_installed(d, &key, LISTED) == Some(false)
        })
        .await;
        // Changed behind the app's back.
        let game = dc_game();
        record(&game, &[LISTED], true);
        gogo_gui_model::Backend::opened(app.model.backend_mut(), "game");
        app.until("installed again", |d| {
            row_installed(d, &key, LISTED) == Some(true)
        })
        .await;

        // GOG out of reach. Opening the page asks it nothing.
        app._server.reset().await;
        record(&game, &[LISTED], false);
        gogo_gui_model::Backend::opened(app.model.backend_mut(), "game");
        app.until("read here", |d| {
            row_installed(d, &key, LISTED) == Some(false)
        })
        .await;
        let asked = app._server.received_requests().await.expect("recorded");
        assert!(asked.is_empty(), "{} requests", asked.len());

        // A refresh asks and fails: the rows stay, with what is installed now.
        record(&game, &[LISTED], true);
        let refresh = Invocation::new(actions::action("library.refresh").expect("an action"));
        let event = app.event();
        app.model.invoke(&refresh, event);
        app.until("kept", |d| row_installed(d, &key, LISTED) == Some(true))
            .await;
        let asked = app._server.received_requests().await.expect("recorded");
        assert!(!asked.is_empty(), "the refresh asks again");
        assert!(app.model.modal().is_none());

        // What stayed was not read afresh: the next time the page is opened GOG is asked
        // again, rather than that list being taken as current until the next refresh.
        app._server.reset().await;
        gogo_gui_model::Backend::opened(app.model.backend_mut(), "game");
        let started = std::time::Instant::now();
        while app
            ._server
            .received_requests()
            .await
            .expect("recorded")
            .is_empty()
        {
            app.model.pump();
            assert!(
                started.elapsed() < std::time::Duration::from_secs(20),
                "never asked again"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    });
}

fn dc_game() -> Game {
    gogo::linuxapp::dlc::load_game(ID, None).expect("the game")
}

#[test]
fn a_dlc_plan_made_while_the_records_cannot_be_read_says_so() {
    if !isolated("a_dlc_plan_made_while_the_records_cannot_be_read_says_so") {
        return;
    }
    use std::os::unix::fs::PermissionsExt as _;
    depot_game(false);
    let path = gogo::state::State::path();
    run(async {
        let mut app = Driven::new().await;
        // The first plan makes the download context, with records that read.
        add_all(&mut app);
        card(&mut app).await;
        app.model.dismiss();
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folder");
        std::fs::write(&path, "{}").expect("a records file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("a mode");
        if std::fs::read(&path).is_ok() {
            eprintln!("SKIPPED: this user reads a mode 000 file (root)");
            return;
        }
        add_all(&mut app);
        let said = app.error().await;
        assert!(said.contains("could not be read"), "{said}");
    });
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("a mode");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "{}");
}
