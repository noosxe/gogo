//! Label in name (WCAG 2.5.3, issue #1050): in every built-in skin the accessible name of a
//! button, tab or menu entry contains the text it shows, ignoring case, so a voice-control
//! user who says what they see finds the control.

mod common;

use common::with_update_state;
use gogo_contract::routes::ROUTES;
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::ir::Kind;
use gogo_skin::{Binding, Bound, Mode, PopupContent, SkinPackage, UiState, Value};
use gogo_ui_ir::{NodeId, Role};

/// Whether `name` holds `shown`, ignoring case and runs of white space.
fn holds(name: &str, shown: &str) -> bool {
    let flat = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    // A leading `>` (a prompt) is a drawing; a trailing ellipsis says "more follows" (`Search…`); it is not part of the words.
    let words = flat(
        shown
            .trim_start_matches(['>', ' '])
            .trim_end_matches(['…', '.', ' ']),
    );
    words.is_empty() || flat(name).contains(&words)
}

/// The first text a node shows, in tree order.
fn shown(b: &Bound, id: NodeId) -> Option<String> {
    let mut stack = vec![id];
    while let Some(n) = stack.pop() {
        if let Some(Kind::Text { text, .. }) = b.tree.get(n).map(|n| &n.kind)
            && !text.trim().is_empty()
        {
            return Some(text.to_string());
        }
        stack.extend(b.tree.children(n).iter().rev());
    }
    None
}

/// What was looked at on one page: controls with a name and text, and the ones that
/// don't match, as `name` vs `shown`.
#[derive(Default)]
struct Seen {
    buttons: usize,
    tabs: usize,
    entries: usize,
    /// Checked controls inside the page's own outlet, not the shell around it.
    in_main: usize,
    bad: Vec<String>,
}

fn look(b: &Bound, what: &str, seen: &mut Seen) {
    let main = b.tree.by_name("main").expect("the shell's outlet");
    for id in b.tree.iter() {
        let Some(node) = b.tree.get(id) else { continue };
        let role = node.a11y.role;
        if !matches!(role, Role::Button | Role::Tab | Role::MenuButton) {
            continue;
        }
        let (Some(name), Some(text)) = (node.a11y.name.as_ref(), shown(b, id)) else {
            continue;
        };
        if std::iter::successors(Some(id), |&i| b.tree.parent(i)).any(|i| i == main) {
            seen.in_main += 1;
        }
        if role == Role::Tab {
            seen.tabs += 1;
        } else {
            seen.buttons += 1;
        }
        if !holds(name, &text) {
            seen.bad
                .push(format!("{what}: `{name}` does not hold `{text}`"));
        }
    }
    for popup in &b.popups {
        if let PopupContent::Menu(entries) = &popup.content {
            for e in entries {
                seen.entries += 1;
                if !holds(&e.name, &e.label) {
                    seen.bad.push(format!(
                        "{what}: item `{}` does not hold `{}`",
                        e.name, e.label
                    ));
                }
            }
        }
    }
}

fn bind_shell(pkg: &SkinPackage, mode: Mode, scope: &FixtureScope, tab: Option<&str>) -> Bound {
    let mut ui = UiState::defaults(&pkg.manifest);
    if let Some(tab) = tab {
        ui.set(&pkg.manifest, "tab", Value::str(tab))
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let binding = Binding {
        scope,
        ui: &ui,
        mode,
        default: None,
    };
    pkg.bind("shell", &binding)
        .unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn the_check_tells_a_mismatch_from_a_match() {
    assert!(holds("Open folder of Example Quest", "Open folder"));
    assert!(holds("Cloud saves", "Saves"));
    assert!(!holds("Open the folder of Example Quest", "Open folder"));
    assert!(!holds("Download without a rate limit", "Unlimited"));
}

/// `look` itself flags a control whose name was changed to something else, and only that.
#[test]
fn the_look_flags_a_control_whose_name_lost_its_text() {
    let pkg = built_in(gogo_skins::SLAB);
    let scope = FixtureScope::new().on("queue", None);
    let mut b = bind_shell(&pkg, Mode::Light, &scope, None);
    let mut clean = Seen::default();
    look(&b, "queue", &mut clean);
    assert!(clean.bad.is_empty(), "{:?}", clean.bad);
    let unlimited = b
        .tree
        .iter()
        .find(|&id| {
            b.tree.get(id).is_some_and(|n| {
                n.a11y.role == Role::Button
                    && n.a11y.name.as_deref() == Some("Unlimited download rate")
            })
        })
        .expect("the Unlimited key");
    b.tree.node_mut(unlimited).expect("a node").a11y.name =
        Some("Download without a rate limit".to_owned());
    let mut seen = Seen::default();
    look(&b, "queue", &mut seen);
    assert_eq!(seen.bad.len(), 1, "{:?}", seen.bad);
}

#[test]
fn every_built_in_skins_controls_name_the_text_they_show() {
    let mut bad = Vec::new();
    for listed in gogo_skins::builtin() {
        let pkg = built_in(*listed);
        for mode in pkg.manifest.modes.clone() {
            let mut seen = Seen::default();
            for route in ROUTES.iter().map(|r| r.name).filter(|r| *r != "shell") {
                // The game page's sections are its tabs; the others have one view.
                let sections = ROUTES
                    .iter()
                    .find(|r| r.name == route)
                    .map_or(&[][..], |r| r.sections);
                let tabs: Vec<Option<&str>> = if route == "game" {
                    std::iter::once(None)
                        .chain(sections.iter().copied().map(Some))
                        .collect()
                } else {
                    vec![None]
                };
                let mut in_route = 0;
                for tab in &tabs {
                    let base = FixtureScope::new().on(route, (route == "game").then_some(GAME_ID));
                    // The cards and rows of a stopped update have keys of their own (#1037).
                    let mut scopes = vec![("", base.clone())];
                    for state in ["download_stopped", "half_laid"] {
                        scopes.push((state, with_update_state(&base, state)));
                    }
                    for (state, scope) in scopes {
                        let b = bind_shell(&pkg, mode, &scope, *tab);
                        let what = format!("{} {mode:?} {route} {tab:?} {state}", listed.name);
                        let before = seen.in_main;
                        look(&b, &what, &mut seen);
                        in_route += seen.in_main - before;
                    }
                }
                // Not vacuous per page: each route has a control of its own to check.
                assert!(
                    in_route > 0,
                    "{} {mode:?} {route}: nothing checked",
                    listed.name
                );
            }
            // Not vacuous: the pages hold each kind of control.
            assert!(
                seen.buttons > 20,
                "{} {mode:?}: {} buttons",
                listed.name,
                seen.buttons
            );
            assert!(seen.tabs > 0, "{} {mode:?}: no tabs", listed.name);
            assert!(
                seen.entries > 0,
                "{} {mode:?}: no menu entries",
                listed.name
            );
            bad.extend(seen.bad);
        }
    }
    bad.sort();
    bad.dedup();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
