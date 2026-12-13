//! The fixture's states: each gives the data it names, and the fake can hold its sources
//! back or fail them as the engine would.

use gogo_contract::Value;
use gogo_gui_model::fake::FakeBackend;
use gogo_gui_model::fixture::{Fixture, FixtureState, GAME_ID, LONG_GAMES, STATES};
use gogo_gui_model::{ErrorView, Modal, Model, Retry, SourceKey};

fn key(name: &str, args: &[&str]) -> SourceKey {
    SourceKey::new(name, args).unwrap()
}

fn items<'a>(f: &'a Fixture, name: &str) -> &'a [Value] {
    match f.var(name) {
        Some(Value::List(items)) => items,
        other => panic!("{name}: {other:?}"),
    }
}

fn field<'a>(v: Option<&'a Value>, name: &str) -> &'a Value {
    match v {
        Some(Value::Map(m)) => m.get(name).unwrap_or(&Value::Null),
        other => panic!("{name}: {other:?}"),
    }
}

fn route(f: &Fixture) -> &Value {
    field(f.var("route"), "current")
}

#[test]
fn every_state_has_a_name_and_opens_on_its_route() {
    for state in STATES {
        assert_eq!(FixtureState::named(state.name()), Some(state));
        let f = state.fixture(None);
        assert_eq!(route(&f), &Value::str(state.route()), "{state:?}");
        assert_eq!(f.param("id"), None, "{state:?}");
    }
    assert_eq!(FixtureState::named("busy"), None);
    assert_eq!(FixtureState::SignedOut.route(), "sign-in");
}

#[test]
fn empty_has_no_games_jobs_updates_or_saves() {
    let f = FixtureState::Empty.fixture(Some(40));
    for name in ["library", "queue", "updates", "apps", "doctor.all"] {
        assert!(items(&f, name).is_empty(), "{name}");
    }
    for name in ["runtimes", "renderers"] {
        assert!(!items(&f, name).is_empty(), "{name}: the catalog stays");
        for entry in items(&f, name) {
            assert_eq!(
                field(Some(entry), "used_by"),
                &Value::List(Vec::new()),
                "{name}"
            );
        }
    }
    assert_eq!(field(f.var("library.stats"), "count"), &Value::Num(0.0));
    assert_eq!(field(f.var("queue.summary"), "current"), &Value::Null);
    assert_eq!(
        field(f.var("queue.summary"), "unfinished"),
        &Value::Num(0.0)
    );
    for id in [GAME_ID, "9", "11"] {
        let saves = f.call("game.saves", id);
        assert_eq!(field(saves, "files"), &Value::List(Vec::new()), "{id}");
        assert_eq!(field(saves, "state"), &Value::str("in_sync"), "{id}");
    }
    assert_eq!(field(f.var("account"), "signed_in"), &Value::Bool(true));
}

#[test]
fn signed_out_is_empty_and_nobody_is_signed_in() {
    let f = FixtureState::SignedOut.fixture(None);
    assert!(items(&f, "library").is_empty());
    assert_eq!(field(f.var("account"), "signed_in"), &Value::Bool(false));
    assert_eq!(field(f.var("account"), "username"), &Value::Null);
}

#[test]
fn long_has_long_texts_many_rows_and_the_failed_job_in_view() {
    let f = FixtureState::Long.fixture(None);
    let library = items(&f, "library");
    assert_eq!(library.len(), LONG_GAMES);
    for game in library {
        let Value::Str(title) = field(Some(game), "title") else {
            panic!("a title");
        };
        assert!(title.chars().count() >= 60, "{title}");
    }
    let Value::Str(name) = field(f.var("account"), "username") else {
        panic!("a user name");
    };
    assert!(name.chars().count() >= 60);

    let queue = items(&f, "queue");
    assert_eq!(queue.len(), 20);
    assert_eq!(field(f.var("queue.summary"), "queued"), &Value::Num(18.0));
    assert_eq!(
        field(f.var("queue.summary"), "unfinished"),
        &Value::Num(19.0)
    );
    assert_eq!(field(queue.get(1), "state"), &Value::str("failed"));
    let Value::Str(message) = field(Some(field(queue.get(1), "error")), "message") else {
        panic!("the failed job says why");
    };
    assert!(message.chars().count() >= 60);
    let mut ids: Vec<_> = queue.iter().map(|j| field(Some(j), "id")).collect();
    ids.dedup();
    assert_eq!(ids.len(), queue.len(), "every job has its own id");

    assert_eq!(
        items(&FixtureState::Long.fixture(Some(7)), "library").len(),
        7
    );
}

#[test]
fn held_sources_never_arrive() {
    let mut backend = FakeBackend::with_fixture();
    backend.hold_sources = true;
    let mut model = Model::new(backend, || {});
    let account = key("account", &[]);
    model.watch(&account);
    model.pump();
    assert_eq!(model.value(&account), None);
    assert_eq!(model.backend().subscriptions.len(), 1, "it was asked");
}

#[test]
fn a_failing_source_says_so_and_still_gets_its_value() {
    let mut backend = FakeBackend::with_fixture();
    backend.fixture = Some(FixtureState::Error.fixture(None));
    let error = ErrorView::new("Network", "The library could not be read", "…", "", "4")
        .with_retry(Retry::new("library.refresh"));
    backend.source_errors.insert("library", error.clone());
    let mut model = Model::new(backend, || {});
    let library = key("library", &[]);
    let account = key("account", &[]);
    model.watch(&account);
    model.pump();
    assert!(model.modal().is_none(), "only the failing source says so");

    model.watch(&library);
    model.pump();
    assert_eq!(model.value(&library), Some(&Value::List(Vec::new())));
    match model.modal() {
        Some(Modal::Error { error: shown, .. }) => {
            assert_eq!(*shown, error);
            let retry = shown.retry.as_ref().expect("a retry");
            assert_eq!(retry.action, "library.refresh");
        }
        other => panic!("{other:?}"),
    }
    // Errors that differ only in their retry are not the same error.
    let without = ErrorView {
        retry: None,
        ..error.clone()
    };
    assert_ne!(without, error);
}

#[test]
fn the_error_state_says_the_library_could_not_be_read() {
    let stats = |state: FixtureState| {
        let f = state.fixture(None);
        match f.var("library.stats") {
            Some(Value::Map(m)) => m.get("error").cloned(),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        stats(FixtureState::Error),
        Some(Value::str("The library could not be read"))
    );
    assert_eq!(stats(FixtureState::Empty), Some(Value::Null));
}
