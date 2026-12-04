use gogo_contract::Value;
use gogo_gui_model::{Modal, PromptAnswer};

use crate::core::actions::tests::Driven;
use crate::core::local_tests::{build_game, isolated_in, root, tree};
use crate::core::play::{Ended, command};
use crate::core::tests::{EXITS, LAUNCHED};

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
        ["GOGO_GUI_RENDERER", "GOGO_GUI_X", "LD_LIBRARY_PATH"]
    );
}
