//! What every built-in skin says around the actions that remove something: names that
//! start with the words on the button, each snapshot's kind in words, and the queue's note
//! on cancelling only while there is a job to cancel.

use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::ir::Kind;
use gogo_skin::{ArgValue, Binding, DefaultSkin, Mode, PopupContent, SkinPackage, UiState, Value};

fn skins() -> impl Iterator<Item = SkinPackage> {
    gogo_skins::builtin().iter().map(|s| built_in(*s))
}

/// Every text drawn and every accessible name of `route`, its menus' entries included.
fn words(pkg: &SkinPackage, route: &str, scope: &FixtureScope, tab: Option<&str>) -> Vec<String> {
    let mut ui = UiState::defaults(&pkg.manifest);
    if let Some(tab) = tab {
        ui.set(&pkg.manifest, "tab", Value::str(tab))
            .unwrap_or_else(|e| panic!("tab={tab}: {e}"));
    }
    let binding = Binding {
        scope,
        ui: &ui,
        mode: Mode::Dark,
        default: Some(DefaultSkin { skin: pkg, ui: &ui }),
    };
    let bound = pkg
        .bind_with_fallback(route, &binding)
        .unwrap_or_else(|e| panic!("{}: {route}: {e}", pkg.manifest.name));
    assert!(bound.fallbacks.is_empty(), "{:?}", bound.fallbacks);
    let mut out = Vec::new();
    for node in bound.tree.iter().filter_map(|id| bound.tree.get(id)) {
        if let Kind::Text { text, .. } = &node.kind {
            out.push(text.to_string());
        }
        if let Some(name) = &node.a11y.name {
            out.push(name.to_string());
        }
    }
    for popup in &bound.popups {
        if let PopupContent::Menu(entries) = &popup.content {
            out.extend(entries.iter().map(|e| e.name.clone()));
        }
    }
    out
}

#[test]
fn removing_is_named_by_the_words_on_the_button() {
    let scope = FixtureScope::new().on("apps", None);
    for pkg in skins() {
        let w = words(&pkg, "apps", &scope, None);
        for name in [
            "Remove game Example Quest",
            "Remove game, keep settings: Example Quest",
            "Move to default folder: Example Quest",
            "Remove orphaned games…",
            "Remove orphaned, keep settings…",
            "Orphaned: games whose menu entry is gone.",
        ] {
            assert!(
                w.iter().any(|w| w == name),
                "{}: no `{name}` in {w:#?}",
                pkg.manifest.name
            );
        }
    }
}

#[test]
fn each_remove_button_keeps_or_drops_the_settings() {
    let scope = FixtureScope::new().on("apps", None);
    for pkg in skins() {
        let ui = UiState::defaults(&pkg.manifest);
        let binding = Binding {
            scope: &scope,
            ui: &ui,
            mode: Mode::Dark,
            default: None,
        };
        let bound = pkg
            .bind_with_fallback("apps", &binding)
            .unwrap_or_else(|e| panic!("{}: apps: {e}", pkg.manifest.name));
        for (button, keep) in [
            ("Remove game Example Quest", "false"),
            ("Remove game, keep settings: Example Quest", "true"),
        ] {
            let call = bound
                .tree
                .iter()
                .filter_map(|id| bound.tree.get(id))
                .find(|n| n.a11y.name.as_deref() == Some(button))
                .and_then(|n| n.action)
                .and_then(|a| bound.actions.get(a))
                .unwrap_or_else(|| panic!("{}: no `{button}`", pkg.manifest.name));
            assert_eq!(call.spec.name, "game.remove");
            // A literal is still its word here; the app types it as the parameter.
            let kept = call.args.iter().find(|a| a.param.name == "keep_override");
            assert!(
                matches!(kept.map(|a| &a.value), Some(ArgValue::Value(v)) if *v == Value::str(keep)),
                "{}: {button}",
                pkg.manifest.name
            );
        }
    }
}

#[test]
fn snapshots_say_their_kind() {
    let scope = FixtureScope::new().on("game", Some(GAME_ID));
    for pkg in skins() {
        let name = &pkg.manifest.name;
        for tab in ["snapshots", "overview"] {
            let w = words(&pkg, "game", &scope, Some(tab));
            // The overview lists the newest two.
            let kinds: &[&str] = if tab == "overview" {
                &["Manual", "Auto"]
            } else {
                &["Manual", "Auto", "Initial"]
            };
            for kind in kinds {
                assert!(w.iter().any(|w| w == kind), "{name} {tab}: no `{kind}`");
            }
            assert!(
                !w.iter().any(|w| w.ends_with(" · Manual")),
                "{name} {tab}: the kind is still in the date line"
            );
        }
    }
}

#[test]
fn the_note_on_cancelling_needs_a_job_to_cancel() {
    for (state, stoppable, noted) in [
        ("queued", true, true),
        ("running", true, true),
        ("paused", true, true),
        ("running", false, false),
        ("failed", true, false),
        ("cancelled", true, false),
        ("done", true, false),
    ] {
        let mut scope = FixtureScope::new().on("queue", None);
        let Some(Value::List(mut jobs)) = gogo_skin::expr::Scope::var(&scope, "queue").cloned()
        else {
            panic!("the fixture has a queue");
        };
        for job in &mut jobs {
            let Value::Map(job) = job else {
                panic!("a job is a record");
            };
            job.insert("state".to_owned(), Value::str(state));
            job.insert("stoppable".to_owned(), Value::Bool(stoppable));
        }
        scope.set_var("queue", Value::List(jobs));
        for pkg in skins() {
            let w = words(&pkg, "queue", &scope, None);
            assert_eq!(
                w.iter()
                    .any(|w| w == "Cancelling keeps what was downloaded."),
                noted,
                "{}: {state}, stoppable {stoppable}",
                pkg.manifest.name
            );
        }
    }
}
