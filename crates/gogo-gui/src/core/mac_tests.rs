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

#[tokio::test(flavor = "multi_thread")]
async fn a_mac_games_saves_are_read_from_this_machine_alone() {
    if !isolated("a_mac_games_saves_are_read_from_this_machine_alone") {
        return;
    }
    set_up("");
    assert_eq!(
        read("game.saves").await,
        (super::values::nothing("game.saves"), false)
    );

    let info = game("prefix/drive_c/GOG/Game/goggame-10.info");
    write(info.clone(), r#"{"gameId":"10","clientId":"123456"}"#);
    let record = root().join("cloud-saves/10.toml");
    write(
        record.clone(),
        "schema = 1\nclient_id = \"123456\"\nlast_sync = 2001-02-03T04:05:06Z\n",
    );
    let synced = Value::Num(981_173_106.0);
    let (found, _) = read("game.saves").await;
    assert_eq!(field(&found, "state"), &Value::str("unchecked"));
    assert_eq!(field(&found, "last_sync"), &synced);
    assert_eq!(field(&found, "checked_at"), &Value::Null);

    let cached = gogo::cloud::remote_config::cache_path("123456").expect("a path");
    write(
        cached,
        r#"{"content":{"Windows":{"cloudStorage":{"enabled":false}}}}"#,
    );
    let (found, _) = read("game.saves").await;
    assert_eq!(field(&found, "state"), &Value::str("disabled"));

    // Another edition: its cloud configuration isn't known, and the record isn't its own.
    write(info, r#"{"gameId":"10","clientId":"777"}"#);
    assert_eq!(
        read("game.saves").await,
        (super::values::nothing("game.saves"), false)
    );

    // A pipe is not waited for: the record can't be read, and the app says so.
    std::fs::remove_file(&record).expect("removed");
    let made = std::process::Command::new("mkfifo").arg(&record).status();
    assert!(made.expect("mkfifo").success());
    let read = tokio::time::timeout(std::time::Duration::from_secs(20), read("game.saves")).await;
    assert_eq!(
        read.expect("an answer"),
        (super::values::nothing("game.saves"), true)
    );
}

/// `source` of the made-up game as the app shows it, and whether it said that the game
/// can't be read. Nobody is asked anything.
async fn read(source: &'static str) -> (Value, bool) {
    let server = gog().await;
    let this = ThisMachine {
        download_dir: root().join("downloads"),
    };
    let mut rig = rig_on(&server, Arc::new(SignedIn(false)), Arc::new(this));
    let value = super::tests::value(&mut rig.model, source, &["10"]).await;
    let asked = server.received_requests().await.expect("recorded");
    assert!(asked.is_empty(), "{asked:?}");
    assert_shape(source, &value);
    rig.model.pump();
    (value, rig.model.modal().is_some())
}

/// `value` with `fields` in the place of its own.
fn with(value: Value, fields: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    let Value::Map(mut map) = value else {
        panic!("{value:?}")
    };
    map.extend(fields.into_iter().map(|(k, v)| (k.to_string(), v)));
    Value::Map(map)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_mac_game_runs_with_is_read_without_its_choices() {
    if !isolated("what_a_mac_game_runs_with_is_read_without_its_choices") {
        return;
    }
    set_up("");
    let home = std::env::var("HOME").expect("set for the child");
    let conf = |runtime: &str| {
        format!(
            "RUNTIME='{runtime}'\nRENDERER='dxmt/v0.80'\n\
             ARGS=('-windowed' '--token' 'CANARY' '/elsewhere/a/b' '{home}/x')\n"
        )
    };
    write(game("launch.conf"), &conf("winecx/24.0.7_7+dxmt-v0.80"));
    let words = |w: &[&str]| super::values::list(w.iter().map(|w| Value::str(*w)));
    let runtime = |id: &str, version: &str| {
        super::values::map([("id", Value::str(id)), ("version", Value::str(version))])
    };
    let want = with(
        super::values::nothing("game.runner"),
        [
            ("platform", Value::str("mac")),
            ("renderer", Value::str("dxmt")),
            ("renderer_options", words(&["dxmt"])),
            ("runtime", runtime("winecx", "24.0.7_7")),
            ("runtime_options", words(&["winecx"])),
            (
                "args",
                words(&["-windowed", "--token", "<hidden>", "custom path", "~/x"]),
            ),
        ],
    );
    assert_eq!(read("game.runner").await, (want.clone(), false));

    write(game("launch.conf"), &conf("path:/elsewhere/a/b"));
    let custom = [
        ("runtime", runtime("custom path", "")),
        ("runtime_options", words(&["custom path"])),
    ];
    let custom = with(want, custom);
    assert_eq!(read("game.runner").await, (custom.clone(), false));
    // The bare version, which a portable app has of a Wine outside the store.
    write(game("launch.conf"), &conf("wine-10.0"));
    let versioned = with(custom, [("runtime", runtime("custom path", "wine-10.0"))]);
    assert_eq!(read("game.runner").await, (versioned, false));
    // One of gogo's own, whose version isn't said.
    write(game("launch.conf"), &conf("winecx"));
    let (own, _) = read("game.runner").await;
    assert_eq!(field(&own, "runtime"), &runtime("winecx", ""));

    // It says so, once, and shows nothing it can't know.
    write(game("launch.conf"), "CANARY");
    let nothing = super::values::nothing("game.runner");
    assert_eq!(read("game.runner").await, (nothing, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mac_games_settings_name_their_layer_and_hide_secrets() {
    if !isolated("a_mac_games_settings_name_their_layer_and_hide_secrets") {
        return;
    }
    set_up("");
    let user = root().join("compat/10.toml");
    let text = "runtime = \"path:/elsewhere/Some Disk/b\"\nargs = [\"--password=CANARY\"]\n\
                [env]\nMY_TOKEN = \"CANARY\"\nPLAIN = \"1\"\n";
    write(user.clone(), text);
    let (compat, said) = read("game.compat").await;
    assert!(!said);
    let Value::List(items) = field(&compat, "items") else {
        panic!("{compat:?}")
    };
    let text = |v: &Value| v.as_str().expect("a text").to_string();
    let items: Vec<_> = items
        .iter()
        .map(|i| ["key", "value", "source"].map(|f| text(field(i, f))))
        .collect();
    let l4 = "L4 user override";
    assert_eq!(
        items,
        [
            ["renderer", "wined3d", "built into the app"],
            ["runtime", "custom path", l4],
            ["env.MY_TOKEN", "<hidden>", l4],
            ["env.PLAIN", "1", l4],
            ["args", "--password=<hidden>", l4],
        ]
    );
    assert_eq!(field(&compat, "protonfix"), &Value::Null);

    write(user, "[env]\nMY_TOKEN = \"CANARY\n");
    let nothing = super::values::nothing("game.compat");
    assert_eq!(read("game.compat").await, (nothing, true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mac_games_variables_are_the_launchers_and_only_to_read() {
    if !isolated("a_mac_games_variables_are_the_launchers_and_only_to_read") {
        return;
    }
    set_up("");
    let home = std::env::var("HOME").expect("set for the child");
    let conf = |env: &str| {
        write(
            game("launch.conf"),
            &format!("PREFIX='{home}/p'\nFRAMEWORKS='/elsewhere/fw'\nENV=({env})\n"),
        );
    };
    conf("'MY_TOKEN=CANARY' 'MY_TO\u{200b}KEN=CANARY' 'my.name=1' 'WINEPREFIX=/elsewhere/a b'");
    write(
        root().join("compat/10.toml"),
        "[env]\nMY_TOKEN = \"CANARY\"\nWINEPREFIX = \"/elsewhere/a b\"\n",
    );
    let row = |name: &str, value: Option<&str>, source: &str, beats: &[&str]| {
        super::values::map([
            ("name", Value::str(name)),
            ("value", value.map_or(Value::Masked, Value::str)),
            ("source", Value::str(source)),
            (
                "beats",
                super::values::list(beats.iter().map(|b| Value::str(*b))),
            ),
            ("locked", Value::Bool(true)),
            ("own", Value::Bool(false)),
            (
                "stray",
                Value::Bool(name.contains('.') || name.contains('\\')),
            ),
            ("stored", Value::str("")),
        ])
    };
    let dylibs = |value| row("DYLD_FALLBACK_LIBRARY_PATH", Some(value), "launcher", &[]);
    let want = [
        dylibs("custom path"),
        row("MY_TOKEN", None, "override", &[]),
        row("MY_TO\\u{200b}KEN", None, "launcher", &[]),
        row("WINEPREFIX", Some("custom path"), "override", &["launcher"]),
        row("my\\u{2e}name", Some("1"), "launcher", &[]),
    ];
    assert_eq!(read("game.env").await, (super::values::list(want), false));
    conf("");
    let want = [
        dylibs("custom path"),
        row("WINEPREFIX", Some("~/p"), "launcher", &[]),
    ];
    assert_eq!(read("game.env").await, (super::values::list(want), false));

    write(game("launch.conf"), "ENV=('CANARY')\n");
    let nothing = super::values::nothing("game.env");
    assert_eq!(read("game.env").await, (nothing.clone(), true));
    // A game that isn't built here has none, and that is no error.
    std::fs::remove_dir_all(root().join("games")).expect("removed");
    assert_eq!(read("game.env").await, (nothing, false));
}
