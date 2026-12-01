//! The machine and settings actions (design 26 §4.9) over a made-up home. Nothing is
//! opened: [`NoBrowser`] records what it was asked.

use std::sync::Arc;

use gogo_contract::{Value, actions};
use gogo_gui_model::{InputEvent, Invocation};
use wiremock::MockServer;

use super::tests::{OPENED, Rig, SignedIn, field, rig, value};

fn call(rig: &mut Rig, name: &str, args: &[(&'static str, &str)], event: u64) {
    let mut invocation = Invocation::new(actions::action(name).expect("an action"));
    for &(name, value) in args {
        invocation = invocation.arg(name, Value::str(value));
    }
    rig.model.invoke(&invocation, InputEvent(event));
    rig.model.pump();
}

fn screen(rig: &Rig) -> String {
    format!("{:?}", rig.model.modal())
}

async fn rate(rig: &mut Rig) -> Value {
    rig.model.pump();
    field(
        &value(&mut rig.model, "queue.summary", &[]).await,
        "rate_limit",
    )
    .clone()
}

async fn limit(rig: &mut Rig) -> (Value, Value) {
    let Value::List(rows) = value(&mut rig.model, "settings", &[]).await else {
        panic!("not a list");
    };
    let row = rows
        .iter()
        .find(|r| field(r, "key") == &Value::str("download.limit"))
        .expect("the limit");
    (field(row, "value").clone(), field(row, "source").clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_download_limit_is_written_and_applied() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    std::fs::write(&file, "# mine\n").expect("a settings file");
    let set = |v: &'static str| [("key", "download.limit"), ("value", v)];

    call(&mut rig, "settings.set", &set("1000000"), 1);
    assert_eq!(rig.model.modal().map(|m| format!("{m:?}")), None);
    let text = std::fs::read_to_string(&file).expect("kept");
    assert!(
        text.contains("# mine") && text.contains("limit = 1000000"),
        "{text}"
    );
    assert_eq!(rate(&mut rig).await, Value::Num(1_000_000.0));
    assert_eq!(
        limit(&mut rig).await,
        (Value::Num(1_000_000.0), Value::str("file"))
    );

    call(&mut rig, "settings.set", &set("0"), 2);
    assert_eq!(rate(&mut rig).await, Value::Null);

    // Below the floor: nothing is written, and the file's text is not shown.
    call(&mut rig, "settings.set", &set("5"), 3);
    assert!(screen(&rig).contains("The setting was not saved"));
    assert!(
        std::fs::read_to_string(&file)
            .expect("kept")
            .contains("limit = 0")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_settings_file_is_left_as_it_is() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    std::fs::write(&file, "[auth]\nclient_secret = CANARY\n").expect("a broken file");
    call(
        &mut rig,
        "settings.set",
        &[("key", "download.limit"), ("value", "0")],
        1,
    );
    let screen = screen(&rig);
    assert!(
        screen.contains("The settings file has a mistake"),
        "{screen}"
    );
    assert!(!screen.contains("CANARY"));
    assert!(
        std::fs::read_to_string(&file)
            .expect("kept")
            .contains("CANARY")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn another_keys_mistake_is_not_blamed_on_the_limit() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    std::fs::write(&file, "[download]\nworkers = 99\n").expect("out of range");
    call(
        &mut rig,
        "settings.set",
        &[("key", "download.limit"), ("value", "0")],
        1,
    );
    let said = screen(&rig);
    assert!(said.contains("The settings file has a mistake"), "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_file_is_made_and_opened() {
    let server = MockServer::start().await;
    let mut rig = rig(&server, Arc::new(SignedIn(false)));
    let file = rig.dir.path().join("config.toml");
    call(&mut rig, "settings.open_file", &[], 1);
    assert!(
        std::fs::read_to_string(&file)
            .expect("made")
            .starts_with('#')
    );
    assert!(OPENED.lock().expect("opened").contains(&file));
}
