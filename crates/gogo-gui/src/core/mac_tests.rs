//! The sources of a Mac-built game over the real reader, on a made-up home. No bundle is
//! ever started.

use std::sync::Arc;

use gogo_contract::Value;

use super::local::ThisMachine;
use super::play::mac_tests::{game, set_up, write};
use super::tests::{SignedIn, assert_shape, field, gog, isolated_in, rig_on, root};

fn isolated(test: &str) -> bool {
    isolated_in("core::mac_tests", test, false)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_doctor_checks_a_mac_game_without_changing_it() {
    if !isolated("the_doctor_checks_a_mac_game_without_changing_it") {
        return;
    }
    set_up("");
    // Kept, though nothing runs in it: the app only ever reports what is left.
    write(game("prefix/drive_c/file"), "x");
    write(
        root().join("compat/10.toml"),
        "[env]\nMY_TOKEN = \"CANARY-env\n",
    );
    let files = || {
        let out = std::process::Command::new("find")
            .arg(root().join("games"))
            .arg("-ls")
            .output()
            .expect("find");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let before = files();
    let this = ThisMachine {
        download_dir: root().join("downloads"),
    };
    let rig = rig_on(&gog().await, Arc::new(SignedIn(false)), Arc::new(this));
    assert_eq!(
        rig.engine.game_doctor(10).await,
        super::values::nothing("game.doctor")
    );

    assert!(rig.engine.start_checking());
    rig.engine.run_doctor(None, || {}).await.expect("a run");

    assert_eq!(files(), before);
    let doctor = rig.engine.game_doctor(10).await;
    assert_shape("game.doctor", &doctor);
    let Value::List(checks) = field(&doctor, "checks") else {
        panic!("{doctor:?}");
    };
    let check = |name: &str| {
        let found = checks
            .iter()
            .find(|c| field(c, "name") == &Value::str(name))
            .unwrap_or_else(|| panic!("no {name} in {doctor:?}"));
        assert_eq!(field(found, "fix"), &Value::Null);
        (field(found, "result").clone(), field(found, "message"))
    };
    assert_eq!(
        check("bundle"),
        (Value::str("ok"), &Value::str("Made Up.app (Made Up)"))
    );
    // Its runtime isn't in the made-up store, and it was never signed.
    assert_eq!(check("runtime").0, Value::str("fail"));
    assert_eq!(check("codesign").0, Value::str("fail"));
    let text = format!("{doctor:?}");
    let home = std::env::var("HOME").expect("set for the child");
    for bad in ["CANARY", home.as_str()] {
        assert!(!text.contains(bad), "{bad}: {text}");
    }
}

/// `game.saves` of the made-up game, read by an app that may ask nobody.
async fn saves() -> (Value, bool) {
    let server = gog().await;
    let this = ThisMachine {
        download_dir: root().join("downloads"),
    };
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::new(this));
    let saves = super::tests::value(&mut rig.model, "game.saves", &["10"]).await;
    let asked = server.received_requests().await.expect("recorded");
    assert!(asked.is_empty(), "{asked:?}");
    assert_shape("game.saves", &saves);
    rig.model.pump();
    (saves, rig.model.modal().is_some())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mac_games_saves_are_read_from_this_machine_alone() {
    if !isolated("a_mac_games_saves_are_read_from_this_machine_alone") {
        return;
    }
    set_up("");
    assert_eq!(saves().await, (super::values::nothing("game.saves"), false));

    let info = game("prefix/drive_c/GOG/Game/goggame-10.info");
    write(info.clone(), r#"{"gameId":"10","clientId":"123456"}"#);
    let record = root().join("cloud-saves/10.toml");
    write(
        record.clone(),
        "schema = 1\nclient_id = \"123456\"\nlast_sync = 2001-02-03T04:05:06Z\n",
    );
    let synced = Value::Num(981_173_106.0);
    let (found, _) = saves().await;
    assert_eq!(field(&found, "state"), &Value::str("unchecked"));
    assert_eq!(field(&found, "last_sync"), &synced);
    assert_eq!(field(&found, "checked_at"), &Value::Null);

    let cached = gogo::cloud::remote_config::cache_path("123456").expect("a path");
    write(
        cached,
        r#"{"content":{"Windows":{"cloudStorage":{"enabled":false}}}}"#,
    );
    let (found, _) = saves().await;
    assert_eq!(field(&found, "state"), &Value::str("disabled"));

    // Another edition: its cloud configuration isn't known, and the record isn't its own.
    write(info, r#"{"gameId":"10","clientId":"777"}"#);
    assert_eq!(saves().await, (super::values::nothing("game.saves"), false));

    // A pipe is not waited for: the record can't be read, and the app says so.
    std::fs::remove_file(&record).expect("removed");
    let made = std::process::Command::new("mkfifo").arg(&record).status();
    assert!(made.expect("mkfifo").success());
    let read = tokio::time::timeout(std::time::Duration::from_secs(20), saves()).await;
    assert_eq!(
        read.expect("an answer"),
        (super::values::nothing("game.saves"), true)
    );
}
