use gogo_contract::Value;
use gogo_gui_model::{Modal, PromptAnswer};

use crate::core::actions::tests::Driven;
use crate::core::local_tests::{build_game, isolated_in, root, tree};
use crate::core::play::{Ended, command, made, started_mark};
use crate::core::tests::{EXITS, LAUNCHED, STARTED};

fn isolated(test: &str) -> bool {
    isolated_in("core::play::tests", test, false)
}

fn game(path: &str) -> std::path::PathBuf {
    root().join("games/10").join(path)
}

fn write(path: &str, text: &str) {
    let path = game(path);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("a folder");
    std::fs::write(path, text).expect("a file");
}

/// A built game with a launcher and two play tasks. The launcher is never run.
fn set_up() {
    build_game();
    write("launch.sh", "#!/bin/sh\nexit 99\n");
    write("launch.conf", "");
    write(
        "game/goggame-10.info",
        r#"{"gameId":"10","rootGameId":"10","name":"Made Up","playTasks":[
            {"name":"Made Up","path":"game.exe","type":"FileTask","category":"game","isPrimary":true},
            {"name":"Editor","path":"editor.exe","type":"FileTask","category":"tool"}]}"#,
    );
    write("game/game.exe", "");
    write("game/editor.exe", "");
}

/// When this process started, as a launcher's record says it.
fn started_at() -> String {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("a stat");
    let (_, rest) = stat.rsplit_once(") ").expect("the fields");
    rest.split_whitespace()
        .nth(19)
        .expect("a start time")
        .to_string()
}

fn launched() -> usize {
    LAUNCHED.lock().expect("launched").len()
}

fn run(body: impl Future<Output = ()>) {
    tokio::runtime::Runtime::new()
        .expect("a runtime")
        .block_on(body);
}

#[test]
fn play_starts_the_launcher_once_until_it_has_registered() {
    if !isolated("play_starts_the_launcher_once_until_it_has_registered") {
        return;
    }
    set_up();
    run(async {
        let mut d = Driven::new().await;
        let before = tree(&root());
        d.invoke("game.play", &[]);
        d.until("a launch", |_| launched() == 1).await;
        assert_eq!(
            LAUNCHED.lock().expect("launched")[0],
            (game("launch.sh"), Vec::new())
        );
        assert_eq!(tree(&root()), before, "the app writes nothing itself");

        d.invoke("game.play", &[]);
        let said = d.error().await;
        assert!(said.starts_with("The game is already starting"), "{said}");
        assert_eq!(launched(), 1);

        // A record left by a launcher that had this pid before says nothing.
        let pid = std::process::id();
        write(&format!(".launchers/{pid}"), "1");
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        d.invoke("game.play", &[]);
        let said = d.error().await;
        assert!(said.starts_with("The game is already starting"), "{said}");

        // Once it has registered (and, here, gone again) it can be started anew.
        write(&format!(".launchers/{pid}"), &started_at());
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        std::fs::remove_dir_all(game(".launchers")).expect("removed");
        d.invoke("game.play", &[]);
        d.until("a second launch", |_| launched() == 2).await;
        // A game that started and then ends with an error code is not said: many do
        // on a normal quit, and the launcher has its own dialog for one that ends early.
        write(&format!(".launchers/{pid}"), &started_at());
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        *EXITS.lock().expect("exits") = Some(Ended::Failed);
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        d.model.pump();
        assert!(d.model.modal().is_none(), "{:?}", d.model.modal());
    });
}

#[test]
fn a_play_that_fails_before_the_game_starts_is_said() {
    if !isolated("a_play_that_fails_before_the_game_starts_is_said") {
        return;
    }
    set_up();
    *EXITS.lock().expect("exits") = Some(Ended::Failed);
    run(async {
        let mut d = Driven::new().await;
        d.invoke("game.play", &[]);
        let said = d.error().await;
        assert!(said.starts_with("The game did not start"), "{said}");
        assert!(said.contains("The game's logs say why."), "{said}");
        assert!(!said.contains('/'), "no path: {said}");
        assert_eq!(launched(), 1);

        // It is no longer starting, so it can be started again; a launcher someone
        // closed before the game started is no error.
        *EXITS.lock().expect("exits") = Some(Ended::Signalled);
        d.invoke("game.play", &[]);
        d.until("a second launch", |_| launched() == 2).await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        d.model.pump();
        assert!(d.model.modal().is_none(), "{:?}", d.model.modal());

        // Nor is one whose end could not be read.
        *EXITS.lock().expect("exits") = Some(Ended::Unknown);
        d.invoke("game.play", &[]);
        d.until("a third launch", |_| launched() == 3).await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        d.model.pump();
        assert!(d.model.modal().is_none(), "{:?}", d.model.modal());
    });
}

/// A launcher that says whether the game ran (#974): an error exit is said exactly
/// when the file the app named was not made, registered or not.
#[test]
fn a_launcher_that_says_the_game_ran_decides_what_is_said() {
    if !isolated("a_launcher_that_says_the_game_ran_decides_what_is_said") {
        return;
    }
    set_up();
    write(
        "launch.sh",
        "#!/usr/bin/env bash\nLAUNCHER_VERSION=19\nexit 99\n",
    );
    run(async {
        let mut d = Driven::new().await;
        let pid = std::process::id();
        let mark = || STARTED.lock().expect("started").clone();
        let wait = |ms| tokio::time::sleep(std::time::Duration::from_millis(ms));

        // It registers, then fails with no mark: the game never ran. Said, though a
        // launcher that registered was not before.
        d.invoke("game.play", &[]);
        d.until("a launch", |_| launched() == 1).await;
        let first = mark().expect("the app names a file");
        assert!(
            first.starts_with(root().with_file_name("run/gogo-gui")),
            "{first:?}"
        );
        write(&format!(".launchers/{pid}"), &started_at());
        wait(600).await;
        *EXITS.lock().expect("exits") = Some(Ended::Failed);
        let said = d.error().await;
        assert!(said.starts_with("The game did not start"), "{said}");
        assert!(!said.contains('/'), "no path: {said}");
        std::fs::remove_dir_all(game(".launchers")).expect("removed");

        // The same with the mark made: the game ran, and its error code is its own.
        *EXITS.lock().expect("exits") = None;
        d.invoke("game.play", &[]);
        d.until("a second launch", |_| launched() == 2).await;
        let second = mark().expect("a file");
        assert_ne!(first, second, "each launch has its own");
        std::fs::write(&second, "").expect("a mark");
        write(&format!(".launchers/{pid}"), &started_at());
        wait(600).await;
        *EXITS.lock().expect("exits") = Some(Ended::Failed);
        wait(1500).await;
        d.model.pump();
        assert!(d.model.modal().is_none(), "{:?}", d.model.modal());
        assert!(!second.exists(), "the app removes it");
        std::fs::remove_dir_all(game(".launchers")).expect("removed");

        // A launcher that failed before it registered, with no mark, is said as well.
        d.invoke("game.play", &[]);
        let said = d.error().await;
        assert!(said.starts_with("The game did not start"), "{said}");
        assert_eq!(launched(), 3);

        // A one-off is not asked for a mark: any error is said.
        d.invoke("exe.run", &[("n", Value::Num(2.0))]);
        let said = d.error().await;
        assert!(said.starts_with("The program ended"), "{said}");
        assert_eq!(*STARTED.lock().expect("started"), None);
    });
}

/// An older launcher, or no private runtime dir, is not asked for a mark and keeps the
/// rule of registration.
#[test]
fn a_launcher_without_the_mark_is_judged_by_registration() {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let root = std::path::Path::new("/made/up");
    assert_eq!(started_mark(root, None, 1, None), None);
    let dir = tempfile::tempdir().expect("a dir");
    let above = dir.path().canonicalize().expect("a path");
    let above = Some(above.as_path());
    let run = dir.path().join("run");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&run)
        .expect("a runtime dir");
    let script = |text: &str| std::fs::write(dir.path().join("launch.sh"), text).expect("a file");
    let runtime = || Some(run.clone().into_os_string());
    for old in ["exit 0\n", "LAUNCHER_VERSION=18\n", "LAUNCHER_VERSION=x\n"] {
        script(old);
        assert_eq!(started_mark(dir.path(), runtime(), 1, above), None, "{old}");
    }
    script("LAUNCHER_VERSION=19\n");
    // Not absolute.
    assert_eq!(started_mark(dir.path(), Some("run".into()), 1, above), None);
    let mark = started_mark(dir.path(), runtime(), 7, above).expect("a mark");
    let sub = mark.parent().expect("a dir");
    assert!(sub.is_dir());
    assert_eq!(
        sub.metadata().expect("a mode").permissions().mode() & 0o077,
        0
    );
    assert!(!mark.exists());

    // A runtime dir others can enter (a shared /tmp) gets no mark, nor does one whose
    // dir of ours is a link someone planted.
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o777)).expect("a mode");
    assert_eq!(started_mark(dir.path(), runtime(), 7, above), None);
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).expect("a mode");
    std::fs::remove_dir_all(run.join("gogo-gui")).expect("removed");
    std::os::unix::fs::symlink(dir.path(), run.join("gogo-gui")).expect("a link");
    assert_eq!(started_mark(dir.path(), runtime(), 7, above), None);

    // A runtime dir whose parent others can rename in gets none either, and does once
    // the parent is closed.
    let shared = dir.path().join("shared");
    std::fs::DirBuilder::new()
        .mode(0o775)
        .create(&shared)
        .expect("a parent");
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o775)).expect("a mode");
    let nested = shared.join("run");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&nested)
        .expect("a runtime dir");
    let nested_runtime = Some(nested.clone().into_os_string());
    assert_eq!(
        started_mark(dir.path(), nested_runtime.clone(), 7, above),
        None
    );
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).expect("a mode");
    assert!(started_mark(dir.path(), nested_runtime, 7, above).is_some());
}

/// A link planted at the mark is no mark, and the app's removing it leaves what it
/// points at alone.
#[test]
fn a_link_at_the_mark_is_not_a_mark() {
    let dir = tempfile::tempdir().expect("a dir");
    let target = dir.path().join("target");
    std::fs::write(&target, "x").expect("a file");
    let link = dir.path().join("mark");
    std::os::unix::fs::symlink(&target, &link).expect("a link");
    assert!(!made(&link));
    std::fs::write(&link, "").expect("through the link");
    assert!(!made(&link), "still a link");
    assert!(made(&target));
}

#[test]
fn another_program_runs_once_through_the_launcher_and_a_failure_is_said() {
    if !isolated("another_program_runs_once_through_the_launcher_and_a_failure_is_said") {
        return;
    }
    set_up();
    *EXITS.lock().expect("exits") = Some(Ended::Failed);
    run(async {
        let mut d = Driven::new().await;
        d.invoke("exe.run", &[("n", Value::Num(2.0))]);
        d.until("an error", |d| {
            matches!(d.model.modal(), Some(Modal::Error { .. }))
        })
        .await;
        let said = d.error().await;
        assert!(
            said.starts_with("The program ended with an error"),
            "{said}"
        );
        let (program, args) = LAUNCHED.lock().expect("launched")[0].clone();
        assert_eq!(program, game("launch.sh"));
        assert_eq!(args[0], "--gogo-one-off");
        assert!(
            args[1].to_string_lossy().ends_with("editor.exe"),
            "{args:?}"
        );

        // A play task there is none of, and `game.play` naming one.
        d.invoke("exe.run", &[("n", Value::Num(7.0))]);
        let said = d.error().await;
        assert!(said.starts_with("That program can't be run"), "{said}");
        assert_eq!(launched(), 1);
        // A run someone closed is no error.
        *EXITS.lock().expect("exits") = Some(Ended::Signalled);
        d.invoke("exe.run", &[("n", Value::Num(2.0))]);
        d.until("a launch", |_| launched() == 2).await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        d.model.pump();
        assert!(d.model.modal().is_none(), "{:?}", d.model.modal());
        *EXITS.lock().expect("exits") = Some(Ended::Well);
        d.invoke("game.play", &[("exe", Value::Num(2.0))]);
        d.until("a launch", |_| launched() == 3).await;
        assert_eq!(LAUNCHED.lock().expect("launched")[2].1[0], "--gogo-one-off");
    });
}

#[test]
fn nothing_is_started_while_it_must_not_be() {
    if !isolated("nothing_is_started_while_it_must_not_be") {
        return;
    }
    build_game();
    run(async {
        let mut d = Driven::new().await;
        let refused = |said: String, wanted: &str| {
            assert!(said.starts_with(wanted), "{said}");
            assert!(!said.contains('/'), "no path: {said}");
            assert_eq!(launched(), 0);
        };
        d.invoke("game.play", &[]);
        refused(d.error().await, "The game is not set up");

        set_up();
        let mut d = Driven::new().await;
        write("dlc-journal.json", "{}");
        d.invoke("game.play", &[]);
        refused(d.error().await, "A DLC change stopped part way");
        std::fs::remove_file(game("dlc-journal.json")).expect("removed");

        // This test's own process stands in for a running launcher.
        write(&format!(".launchers/{}", std::process::id()), &started_at());
        for (action, args) in [
            ("game.play", vec![]),
            ("exe.run", vec![("n", Value::Num(2.0))]),
        ] {
            d.invoke(action, &args);
            refused(d.error().await, "The game is running");
        }
    });
}

#[test]
fn play_and_the_games_jobs_keep_out_of_each_others_way() {
    if !isolated("play_and_the_games_jobs_keep_out_of_each_others_way") {
        return;
    }
    set_up();
    run(async {
        let mut d = Driven::new().await;
        // A snapshot waits in the queue, behind whatever holds the game.
        let mut held = d.model.backend().downloads().lease(10);
        held.turn().await;
        d.invoke("snapshot.create", &[]);
        d.answer(|_| PromptAnswer::Text("mine".to_string())).await;
        d.confirm().await;
        d.until("the job", |d| d.model.jobs().ids().count() == 1)
            .await;
        d.invoke("game.play", &[]);
        let said = d.error().await;
        assert!(said.starts_with("The game is busy"), "{said}");
        assert_eq!(launched(), 0);
        let job = d.model.jobs().ids().next().expect("a job").clone();
        d.model.cancel_job(&job);
        drop(held);

        // And while the game is starting, nothing of it is changed.
        d.invoke("game.play", &[]);
        d.until("a launch", |_| launched() == 1).await;
        for (action, args) in [
            ("snapshot.create", vec![]),
            ("game.setup", vec![]),
            (
                "runner.set_renderer",
                vec![("renderer", Value::str("dxvk"))],
            ),
        ] {
            d.invoke(action, &args);
            let said = d.error().await;
            assert!(said.starts_with("The game is starting"), "{action}: {said}");
        }
    });
}

#[test]
fn the_launcher_gets_the_session_and_not_the_apps_own_settings() {
    let vars = ["PATH", "GOGO_HOME", "GOGO_GUI_RENDERER", "GOGO_GUI_X"];
    let built = command(
        std::path::Path::new("/made/up/launch.sh"),
        &[],
        vars.iter().map(Into::into),
    );
    let removed: Vec<String> = built
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        removed,
        [
            "GOGO_GUI_RENDERER",
            "GOGO_GUI_X",
            "GOGO_LAUNCHER_STARTED",
            "LD_LIBRARY_PATH"
        ]
    );
}
