//! The queue and the shell's transfer summary on every built-in skin (issue #960): a job
//! that counts no bytes and measures no rate shows neither, not "0 B" and "0 B/s", and a
//! job that has them still shows them.

mod common;

use std::collections::BTreeMap;

use common::page_in;
use gogo_gui_testkit::FixtureScope;
use gogo_skin::ir::Kind;
use gogo_skin::{Bound, Mode, Value};

fn record(fields: &[(&str, Value)]) -> Value {
    Value::Map(
        fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect::<BTreeMap<_, _>>(),
    )
}

/// A running job of `kind` with these figures.
fn job(kind: &str, bytes: Value, total: Value, rate: Value, eta: Value) -> Value {
    record(&[
        ("id", Value::str("j1")),
        ("kind", Value::str(kind)),
        ("game", Value::Null),
        ("state", Value::str("running")),
        ("steps", Value::List(Vec::new())),
        ("bytes", bytes),
        ("total", total),
        ("rate", rate),
        ("eta", eta),
        ("fraction", Value::Num(0.3)),
        ("files", Value::List(Vec::new())),
        ("error", Value::Null),
        ("stoppable", Value::Bool(true)),
    ])
}

/// The queue route with `job` alone, running, and the summary it gives.
fn scope(job: Value, rate: Value) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route("queue", None);
    scope.set_var("queue", Value::List(vec![job.clone()]));
    scope.set_var(
        "queue.summary",
        record(&[
            ("active", Value::Num(1.0)),
            ("queued", Value::Num(0.0)),
            ("unfinished", Value::Num(1.0)),
            ("rate", rate),
            ("rate_limit", Value::Null),
            ("current", job),
        ]),
    );
    scope
}

/// Every text drawn.
fn texts(bound: &Bound) -> Vec<String> {
    let tree = &bound.tree;
    tree.iter()
        .filter_map(|id| tree.get(id))
        .filter_map(|n| match &n.kind {
            Kind::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

const SKINS: [gogo_skins::BuiltinSkin; 3] = [
    gogo_skins::DEFAULT,
    gogo_skins::INSTRUMENT,
    gogo_skins::SLAB,
];

#[test]
fn a_job_with_no_byte_figures_shows_no_zeros() {
    let quiet = job("move", Value::Null, Value::Null, Value::Null, Value::Null);
    let scope = scope(quiet, Value::Null);
    for skin in SKINS {
        for mode in [Mode::Dark, Mode::Light] {
            let at = format!("{} {mode:?}", skin.name);
            let said = texts(&page_in(skin, mode, &scope, &[]));
            assert!(said.iter().any(|t| t.contains("30%")), "{at}: {said:?}");
            // The rate-limit presets and the limit itself are the only rates.
            let presets = ["1 MB/s", "10 MB/s", "50 MB/s"];
            let made_up = |t: &&String| {
                let rate = t.contains("B/s")
                    && !presets.contains(&t.as_str())
                    && !t.contains("rate limit")
                    && !t.starts_with("Rate limit");
                rate || t.split('·').any(|part| part.trim() == "0 B")
            };
            let zeros: Vec<_> = said.iter().filter(made_up).collect();
            assert!(zeros.is_empty(), "{at}: {zeros:?} in {said:?}");
        }
    }
}

#[test]
fn a_job_with_byte_figures_still_shows_them() {
    let counted = job(
        "download",
        Value::Num(1_000_000_000.0),
        Value::Num(2_000_000_000.0),
        Value::Num(10_000_000.0),
        Value::Num(100.0),
    );
    let scope = scope(counted, Value::Num(10_000_000.0));
    for skin in SKINS {
        let said = texts(&page_in(skin, Mode::Dark, &scope, &[]));
        let at = skin.name;
        assert!(said.iter().any(|t| t.contains("1.0 GB")), "{at}: {said:?}");
        assert!(
            said.iter().any(|t| t.contains("of 2.0 GB")),
            "{at}: {said:?}"
        );
        // The job's rate in its row, and the queue's in the header or the shell.
        let rates = said.iter().filter(|t| t.contains("MB/s")).count();
        assert!(rates >= 2, "{at}: {said:?}");
    }
}
