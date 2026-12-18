//! The sources of one game over the real reader, on a made-up home. Each test runs its
//! body in a child process whose `HOME`, `GOGO_HOME` and XDG dirs are that home, so the
//! user's config and games are never read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gogo::linuxapp::{envargs, galaxy_switch};
use gogo::macapp::compat::GalaxyMode;
use gogo_contract::{Value, shapes};
use gogo_gui_model::Model;

use super::CoreBackend;
use super::local::ThisMachine;
use super::tests::{SignedIn, assert_shape, field, gog, rig_on, scratch, value};

const MARKER: &str = "GOGO_GUI_ISOLATED";
pub(super) const ID: &str = "10";
/// Secrets planted in settings: none may reach a value.
const CANARIES: [&str; 3] = ["CANARY-wrapper", "CANARY-flag", "CANARY-env"];

/// `true` in the child, which runs the test; the parent waits for it and returns.
pub(super) fn isolated(test: &str) -> bool {
    isolated_with(test, false)
}

/// [`isolated`]; `comet` gives the child a made-up Comet of its own.
fn isolated_with(test: &str, comet: bool) -> bool {
    isolated_in("core::local_tests", test, comet)
}

/// [`isolated_with`] for a test of another module.
pub(super) fn isolated_in(module: &str, test: &str, comet: bool) -> bool {
    if std::env::var_os(MARKER).is_some() {
        return true;
    }
    let scratch = scratch();
    let home = scratch.path().canonicalize().expect("a scratch home");
    // A runtime dir, as a session has one: the app uses it only if nobody else can enter.
    // And gogo's home, private whatever the umask: its folders are walked and vetted.
    for dir in ["run", "gogo"] {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(home.join(dir))
            .expect("a private folder");
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("this binary"));
    child
        .args([&format!("{module}::{test}"), "--exact", "--nocapture"])
        .env(MARKER, "1")
        // A limit set for the developer's runs would refuse the tests' own.
        .env_remove("GOGO_LIMIT")
        .env("HOME", &home)
        .env("GOGO_HOME", home.join("gogo"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env_remove("GOGO_CONFIG")
        .env_remove("GOGO_COMPAT_DIR")
        .env_remove("GOGO_COMET");
    if comet {
        use std::os::unix::fs::PermissionsExt as _;
        let file = home.join("comet");
        std::fs::write(&file, "#!/bin/sh\n").expect("a made-up Comet");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("a mode");
        child.env("GOGO_COMET", file);
    }
    let status = child.output().expect("the child runs");
    let out = String::from_utf8_lossy(&status.stdout);
    assert!(
        status.status.success() && out.contains("1 passed"),
        "{out}\n{}",
        String::from_utf8_lossy(&status.stderr)
    );
    false
}

pub(super) fn root() -> PathBuf {
    PathBuf::from(std::env::var_os("GOGO_HOME").expect("set for the child"))
}

/// A built Linux game, as far as the readers look.
pub(super) fn build_game() {
    let dir = root().join("games").join(ID);
    std::fs::create_dir_all(dir.join("game")).expect("the game dir");
    std::fs::write(
        dir.join("gogo-launch.toml"),
        format!(
            "schema = {}\ngogid = \"{ID}\"\ntitle = \"Made Up\"\nruntime = \"ge-proton\"\n\
             renderer = \"wined3d\"\nexe = 'C:\\GOG\\Game\\game.exe'\n\
             workdir = 'C:\\GOG\\Game'\n[gogo]\npath = \"/usr/bin/gogo\"\nstate = \"/nowhere\"\n",
            gogo::macapp::launch::SCHEMA
        ),
    )
    .expect("gogo-launch.toml");
}

/// Every file and folder under the home, with the files' bytes.
pub(super) fn tree(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for entry in std::fs::read_dir(&dir).expect("a folder") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                out.insert(path.clone(), None);
                todo.push(path);
            } else {
                out.insert(path.clone(), Some(std::fs::read(&path).unwrap_or_default()));
            }
        }
    }
    out
}

/// No planted secret and no folder of this machine.
#[track_caller]
fn clean(source: &str, value: &Value) {
    let text = format!("{value:?}");
    let home = std::env::var("HOME").expect("set for the child");
    for bad in CANARIES.into_iter().chain([home.as_str(), "/somewhere"]) {
        assert!(!text.contains(bad), "{source} shows {bad}: {text}");
    }
}

pub(super) fn model(server: &wiremock::MockServer) -> Model<CoreBackend> {
    let this = ThisMachine {
        download_dir: root().join("downloads"),
    };
    rig_on(server, Arc::new(SignedIn(true)), Arc::new(this)).model
}

fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::List(items) => items
            .iter()
            .map(|v| match v {
                Value::Str(s) => s.as_str(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_runner_is_read_from_the_games_settings_and_nothing_is_written() {
    if !isolated_with(
        "the_runner_is_read_from_the_games_settings_and_nothing_is_written",
        true,
    ) {
        return;
    }
    build_game();
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    galaxy_switch::set_galaxy(ID, Some(GalaxyMode::Comet)).expect("galaxy");
    envargs::set_wrapper(
        ID,
        Some(words(&[
            "env",
            "API_TOKEN=CANARY-wrapper",
            "/somewhere/hud",
        ])),
    )
    .expect("a wrapper");
    envargs::set_args(
        ID,
        Some(words(&[
            "-windowed",
            "--password",
            "CANARY-flag",
            "--mods=/somewhere/mods",
            "game --password CANARY-flag",
            "/somewhere/else/run=1",
        ])),
    )
    .expect("args");
    let before = tree(&root());

    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    let runner = rt.block_on(async {
        let server = gog().await;
        value(&mut model(&server), "game.runner", &[ID]).await
    });

    assert_shape("game.runner", &runner);
    clean("game.runner", &runner);
    // Nothing picked one, so it is what Proton does by itself.
    assert_eq!(field(&runner, "renderer"), &Value::str("proton-default"));
    assert!(strings(field(&runner, "renderer_options")).contains(&"proton-default"));
    assert!(strings(field(&runner, "renderer_options")).contains(&"dxvk"));
    let runtime = field(&runner, "runtime");
    assert_eq!(field(runtime, "id"), &Value::str("ge-proton"));
    assert!(strings(field(&runner, "runtime_options")).contains(&"ge-proton"));
    assert_eq!(field(field(&runner, "display"), "mode"), &Value::str("x11"));
    let galaxy = field(&runner, "galaxy");
    assert_eq!(field(galaxy, "setting"), &Value::str("on"));
    assert_eq!(field(galaxy, "on"), &Value::Bool(true));
    assert_eq!(
        strings(field(&runner, "wrapper")),
        ["env", "API_TOKEN=<hidden>", "custom path"]
    );
    assert_eq!(
        strings(field(&runner, "args")),
        [
            "-windowed",
            "--password",
            "<hidden>",
            "--mods=custom path",
            "<hidden>",
            "custom path=1"
        ]
    );
    assert_eq!(tree(&root()), before, "a read writes nothing");
}

#[test]
fn without_comet_a_launch_runs_none_and_the_switch_says_so() {
    if !isolated("without_comet_a_launch_runs_none_and_the_switch_says_so") {
        return;
    }
    build_game();
    galaxy_switch::set_galaxy(ID, Some(GalaxyMode::Comet)).expect("galaxy");
    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    let runner = rt.block_on(async {
        let server = gog().await;
        value(&mut model(&server), "game.runner", &[ID]).await
    });
    let galaxy = field(&runner, "galaxy");
    assert_eq!(field(galaxy, "setting"), &Value::str("on"));
    assert_eq!(field(galaxy, "state"), &Value::str("not_installed"));
    assert_eq!(field(galaxy, "on"), &Value::Bool(false));
}

#[test]
fn a_bad_settings_file_is_one_error_however_often_the_page_is_read() {
    if !isolated("a_bad_settings_file_is_one_error_however_often_the_page_is_read") {
        return;
    }
    build_game();
    std::fs::create_dir_all(root().join("compat")).expect("a folder");
    std::fs::write(root().join("compat/10.toml"), "not toml [").expect("a bad file");
    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    rt.block_on(async {
        let server = gog().await;
        let mut model = model(&server);
        let engine_sources = ["game.runner", "game.env", "game.compat"];
        for source in engine_sources {
            value(&mut model, source, &[ID]).await;
        }
        model.pump();
        assert!(model.modal().is_some());
        model.dismiss();
        model.pump();
        assert!(model.modal().is_none(), "one screen for the game");
    });
}

#[test]
fn env_and_compat_hide_secrets_and_say_where_values_come_from() {
    if !isolated("env_and_compat_hide_secrets_and_say_where_values_come_from") {
        return;
    }
    build_game();
    let pairs = |p: &[(&str, &str)]| {
        p.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<Vec<_>>()
    };
    envargs::set_env(
        ID,
        &pairs(&[
            ("MADE_UP_TOKEN", "CANARY-env"),
            ("MADE_UP_DIR", "/somewhere/else"),
            ("DXVK_HUD", "fps"),
        ]),
    )
    .expect("env");
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    envargs::set_wrapper(ID, Some(words(&["env", "API_KEY=CANARY-wrapper"]))).expect("a wrapper");
    envargs::set_args(
        ID,
        Some(words(&[
            "game --password CANARY-flag",
            "/somewhere/else/run=1",
            "WINEDEBUG=-all cd /somewhere/g",
        ])),
    )
    .expect("args");
    let before = tree(&root());

    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    let (env, compat) = rt.block_on(async {
        let server = gog().await;
        let mut model = model(&server);
        let env = value(&mut model, "game.env", &[ID]).await;
        (env, value(&mut model, "game.compat", &[ID]).await)
    });

    assert_shape("game.env", &env);
    assert_shape("game.compat", &compat);
    clean("game.env", &env);
    clean("game.compat", &compat);
    let Value::List(rows) = &env else {
        panic!("{env:?}")
    };
    let row = |name: &str| {
        rows.iter()
            .find(|r| field(r, "name") == &Value::str(name))
            .unwrap_or_else(|| panic!("{name}: {rows:?}"))
    };
    assert_eq!(field(row("MADE_UP_TOKEN"), "value"), &Value::Masked);
    assert_eq!(
        field(row("MADE_UP_DIR"), "value"),
        &Value::str("custom path")
    );
    assert_eq!(field(row("DXVK_HUD"), "value"), &Value::str("fps"));
    assert_eq!(field(row("DXVK_HUD"), "source"), &Value::str("override"));
    assert_eq!(field(row("DXVK_HUD"), "locked"), &Value::Bool(false));
    // `own` is what the user's layer sets, and nothing else's rows.
    let set = ["MADE_UP_TOKEN", "MADE_UP_DIR", "DXVK_HUD"];
    for item in rows {
        let Value::Map(m) = item else {
            panic!("{item:?}")
        };
        let name = m.get("name").map(Value::display).unwrap_or_default();
        let own = Value::Bool(set.contains(&name.as_str()));
        assert_eq!(m.get("own"), Some(&own), "{name}");
        assert_eq!(m.get("stray"), Some(&Value::Bool(false)), "{name}");
        assert_eq!(m.get("stored"), Some(&Value::str("")), "{name}");
    }
    let items = format!("{:?}", field(&compat, "items"));
    assert!(items.contains("env.MADE_UP_TOKEN"), "{items}");
    assert!(items.contains("L4 user override"), "{items}");
    assert!(items.contains("env API_KEY=<hidden>"), "{items}");
    assert!(items.contains("<hidden> custom path=1 <hidden>"), "{items}");
    assert_ne!(field(&compat, "checked_at"), &Value::Null);
    assert_eq!(tree(&root()), before, "a read writes nothing");
}

/// Two snapshots, one of them gone, and a rollback left unfinished.
fn snapshot_records() {
    let record = |n: u32, kind: &str| {
        format!(
            "id = {n}\ncreated = 2001-02-0{n}T03:04:05Z\nkind = \"{kind}\"\n\
             label = \"before the boss\"\nstate = \"done\"\nbackend = \"btrfs\"\n\
             game_dir = \"/somewhere/games/10\"\noverride = \"absent\"\n\
             [content]\nversion = \"1.5\"\ndlcs = [12]\n\
             [space]\nchecked = 2001-02-03T00:00:00Z\nexclusive_bytes = 7\nexact = false\n"
        )
    };
    let dir = root().join("snapshots").join(ID);
    std::fs::create_dir_all(&dir).expect("the records");
    for (name, text) in [
        ("settings.toml", "auto = true\nnext = 3\n".to_string()),
        ("1.toml", record(1, "manual")),
        (
            "2.toml",
            record(2, "auto").replace("state = \"done\"", "state = \"done\"\ntrigger = \"update\""),
        ),
        ("rollback.json", "{}".to_string()),
    ] {
        std::fs::write(dir.join(name), text).expect("a record");
    }
    std::fs::create_dir_all(root().join("games/.gogo-snapshots/10/1")).expect("snapshot 1");
}

#[test]
fn snapshots_and_exes_are_listed_and_nothing_is_settled() {
    if !isolated("snapshots_and_exes_are_listed_and_nothing_is_settled") {
        return;
    }
    build_game();
    snapshot_records();
    std::fs::write(
        root().join("games/10/game/goggame-10.info"),
        r#"{"gameId":"10","rootGameId":"10","name":"Made Up","playTasks":[
            {"name":"Made Up","path":"game.exe","type":"FileTask","category":"game","isPrimary":true},
            {"path":"tools/editor.exe","type":"FileTask","category":"tool"}]}"#,
    )
    .expect("an info file");
    let before = tree(&root());

    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    let (snapshots, exes) = rt.block_on(async {
        let server = gog().await;
        let mut model = model(&server);
        let snapshots = value(&mut model, "game.snapshots", &[ID]).await;
        (snapshots, value(&mut model, "game.exes", &[ID]).await)
    });

    assert_shape("game.snapshots", &snapshots);
    assert_shape("game.exes", &exes);
    clean("game.snapshots", &snapshots);
    clean("game.exes", &exes);
    assert_eq!(field(&snapshots, "auto"), &Value::Bool(true));
    let Value::List(items) = field(&snapshots, "items") else {
        panic!("{snapshots:?}")
    };
    // The second has a record and no snapshot, so it offers nothing.
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(field(&items[0], "kind"), &Value::str("manual"));
    assert_eq!(field(&items[0], "build"), &Value::str("1.5"));
    assert_eq!(field(&items[0], "dlc_count"), &Value::Num(1.0));
    assert_eq!(field(&items[0], "exclusive"), &Value::Num(7.0));
    assert_eq!(field(&items[0], "estimate"), &Value::Bool(true));
    let Value::List(rows) = &exes else {
        panic!("{exes:?}")
    };
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(field(&rows[0], "primary"), &Value::Bool(true));
    assert_eq!(field(&rows[1], "name"), &Value::str("editor.exe"));
    assert_eq!(tree(&root()), before, "a read writes nothing");
}

#[test]
fn saves_are_read_from_this_machine_alone() {
    if !isolated("saves_are_read_from_this_machine_alone") {
        return;
    }
    build_game();
    std::fs::write(
        root().join("games/10/game/goggame-10.info"),
        r#"{"gameId":"10","rootGameId":"10","clientId":"123456","name":"Made Up"}"#,
    )
    .expect("an info file");
    let write = |path: PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a folder");
        std::fs::write(path, text).expect("a file");
    };
    write(
        root().join("cloud-saves/10.toml"),
        "schema = 1\nclient_id = \"123456\"\nlast_sync = 2001-02-03T04:05:06Z\n",
    );
    let cached = gogo::cloud::remote_config::cache_path("123456").expect("a path");
    let before_config = tree(&root());

    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    let read = || {
        rt.block_on(async {
            let server = gog().await;
            let saves = value(&mut model(&server), "game.saves", &[ID]).await;
            let asked = server.received_requests().await.expect("recorded");
            assert!(asked.is_empty(), "{asked:?}");
            saves
        })
    };
    // No configuration cached yet: not known either way.
    let saves = read();
    assert_shape("game.saves", &saves);
    assert_eq!(field(&saves, "state"), &Value::str("unchecked"));
    assert_eq!(field(&saves, "last_sync"), &Value::Num(981_173_106.0));
    assert_eq!(field(&saves, "checked_at"), &Value::Null);
    assert_eq!(tree(&root()), before_config, "a read writes nothing");

    write(
        cached,
        r#"{"content":{"Windows":{"cloudStorage":{"enabled":false}}}}"#,
    );
    assert_eq!(field(&read(), "state"), &Value::str("disabled"));
}

#[test]
fn a_game_that_is_not_built_has_the_neutral_runner_and_no_error() {
    if !isolated("a_game_that_is_not_built_has_the_neutral_runner_and_no_error") {
        return;
    }
    let rt = tokio::runtime::Runtime::new().expect("a runtime");
    rt.block_on(async {
        let server = gog().await;
        let mut model = model(&server);
        for source in ["game.runner", "game.snapshots", "game.exes", "game.saves"] {
            let got = value(&mut model, source, &[ID]).await;
            assert_eq!(got, super::values::nothing(source), "{source}");
        }
        model.pump();
        assert!(model.modal().is_none());
    });
}

#[test]
fn placeholders_claim_nothing() {
    let runner = super::values::nothing("game.runner");
    let galaxy = field(&runner, "galaxy");
    assert_eq!(field(galaxy, "setting"), &Value::str("default"));
    assert_eq!(field(galaxy, "state"), &Value::str("not_installed"));
    assert_eq!(field(galaxy, "on"), &Value::Bool(false));
    assert_eq!(field(field(&runner, "display"), "mode"), &Value::str("x11"));
    for source in ["game.saves", "game.doctor", "game.compat"] {
        let value = super::values::nothing(source);
        assert_eq!(field(&value, "checked_at"), &Value::Null, "{source}");
        assert!(shapes::source_shape(source).is_some());
    }
}
