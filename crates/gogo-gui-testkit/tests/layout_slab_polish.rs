//! The Slab skin's layout (issue #897): one scale of headings, the Sign-in and About cards
//! centred, cards with their keys at the bottom, each status said once, an installed app's
//! row of actions, and the Updates page with one update.

use gogo_gui_testkit::scenes::{LibraryFrame, settled_page};
use gogo_gui_testkit::{FixtureScope, GAME_ID, built_in};
use gogo_skin::expr::Scope as _;
use gogo_skin::{ArgValue, Binding, Bound, Mode, PopupContent, SkinPackage, UiState, Value};
use gogo_ui_ir::{Kind, NodeId, Role};
use gogo_ui_layout::Viewport;

/// A window as the app asks for it, and the smallest, where the skin is compact.
const SIZES: [(f32, f32); 2] = [(1280.0, 800.0), (640.0, 400.0)];

fn on(route: &str) -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route(route, (route == "game").then_some(GAME_ID));
    scope
}

fn frame(scope: &FixtureScope, (w, h): (f32, f32)) -> LibraryFrame {
    settled_page(gogo_skins::SLAB, Mode::Light, scope, Viewport::new(w, h))
        .unwrap_or_else(|e| panic!("{e}"))
}

fn slab() -> SkinPackage {
    built_in(gogo_skins::SLAB)
}

fn bind(scope: &FixtureScope, route: &str) -> Bound {
    let pkg = slab();
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope,
        ui: &ui,
        mode: Mode::Light,
        default: None,
    };
    pkg.bind(route, &binding)
        .unwrap_or_else(|e| panic!("{route}: {e:?}"))
}

/// Every text of the tree, upper case as it is drawn, with its node.
fn texts(f: &LibraryFrame) -> Vec<(NodeId, String, f32)> {
    f.tree
        .iter()
        .filter_map(|id| match &f.tree.get(id)?.kind {
            Kind::Text { text, style } => Some((id, text.to_ascii_lowercase(), style.size)),
            _ => None,
        })
        .collect()
}

fn size_of(f: &LibraryFrame, word: &str) -> f32 {
    texts(f)
        .iter()
        .filter(|(id, ..)| within(f, *id, "main"))
        .find(|(_, t, _)| t == &word.to_ascii_lowercase())
        .unwrap_or_else(|| panic!("no `{word}`"))
        .2
}

fn within(f: &LibraryFrame, id: NodeId, name: &str) -> bool {
    let top = f.tree.by_name(name).unwrap_or_else(|| panic!("no {name}"));
    std::iter::successors(Some(id), |&i| f.tree.parent(i)).any(|i| i == top)
}

fn has(f: &LibraryFrame, word: &str) -> bool {
    texts(f)
        .iter()
        .any(|(_, t, _)| t.contains(&word.to_ascii_lowercase()))
}

#[test]
fn the_sign_in_title_is_on_the_page_title_scale_and_its_card_is_centred() {
    for size in SIZES {
        let library = size_of(&frame(&on("library"), size), "Library");
        for (signed_in, title, card) in [
            (true, "Signed in", "signed-in"),
            (false, "Sign in", "signed-out"),
        ] {
            let mut scope = on("sign-in");
            scope.set_field("account", "signed_in", Value::Bool(signed_in));
            let f = frame(&scope, size);
            assert_eq!(size_of(&f, title), library, "{size:?}: {title}");
            let (outlet, card) = (
                f.laid
                    .rect(f.tree.by_name("main").expect("main"))
                    .expect("main rect"),
                f.laid
                    .rect(f.tree.by_name(card).expect("the card"))
                    .expect("card rect"),
            );
            let (left, right) = (card.x0 - outlet.x0, outlet.x1 - card.x1);
            // The page's scroll bar takes a few px on one side.
            assert!(
                (left - right).abs() <= 12.0,
                "{size:?}: {title}: {left} vs {right}"
            );
            assert!(left > 12.0, "{size:?}: {title}: the card fills the width");
        }
    }
}

#[test]
fn about_is_centred_and_has_no_skin_format_line() {
    let f = frame(&on("about"), SIZES[0]);
    assert!(has(&f, "Version"), "the card is there");
    assert!(!has(&f, "Skin format"));
    let (outlet, card) = (
        f.laid
            .rect(f.tree.by_name("main").expect("main"))
            .expect("main rect"),
        f.laid
            .rect(f.tree.by_name("versions").expect("card"))
            .expect("card rect"),
    );
    assert!(((card.x0 - outlet.x0) - (outlet.x1 - card.x1)).abs() <= 12.0);
    // The card's version line is a heading, not an item name.
    let version = texts(&f)
        .into_iter()
        .find(|(_, t, _)| t.starts_with("version"))
        .expect("version");
    assert!(version.2 >= 24.0, "{}", version.2);
}

#[test]
fn renderers_is_a_heading_under_the_page_title_with_room_above_it() {
    let f = frame(&on("runtimes"), SIZES[0]);
    let title = size_of(&f, "Runtimes");
    let h2 = size_of(&f, "Renderers");
    assert!(h2 < title && h2 > 13.0, "{h2} vs {title}");
    let (id, ..) = texts(&f)
        .into_iter()
        .find(|(_, t, _)| t == "renderers")
        .expect("Renderers");
    let at = f.laid.rect(id).expect("its rect");
    // The nearest block above it ends well above the heading.
    let above = f
        .tree
        .iter()
        .filter_map(|i| f.laid.rect(i))
        .filter(|r| r.y1 <= at.y0 + 1.0 && r.height() > 40.0 && r.width() > 300.0)
        .map(|r| r.y1)
        .fold(f64::MIN, f64::max);
    assert!(at.y0 - above >= 12.0, "{} px", at.y0 - above);
}

#[test]
fn the_buttons_of_a_row_of_cards_end_on_one_line_at_the_bottom() {
    for size in SIZES {
        let f = frame(&on("library"), size);
        // Each card's cell, and how far above the cell's bottom its last button ends.
        let cards: Vec<(f64, f64)> = f
            .tree
            .iter()
            .filter(|&id| f.tree.get(id).is_some_and(|n| n.item.is_some()))
            .filter_map(|cell| {
                let c = f.laid.rect(cell)?;
                let lowest = f
                    .tree
                    .iter()
                    .filter(|&id| {
                        f.tree.get(id).is_some_and(|n| n.a11y.role == Role::Button)
                            && std::iter::successors(f.tree.parent(id), |&i| f.tree.parent(i))
                                .any(|i| i == cell)
                    })
                    .filter_map(|id| f.laid.rect(id))
                    .inspect(|r| assert!(r.x1 <= c.x1, "{size:?}: a key runs past its card"))
                    .map(|r| r.y1)
                    .reduce(f64::max)?;
                (c.height() > 0.0).then_some((c.y0, c.y1 - lowest))
            })
            .collect();
        assert!(cards.len() >= 3, "{size:?}: {} cards", cards.len());
        let (least, most) = cards
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), &(_, d)| (a.min(d), b.max(d)));
        assert!(least >= 0.0, "{size:?}: a key outside its card");
        assert!(most - least < 1.0, "{size:?}: {cards:?}");
    }
}

#[test]
fn a_downloading_card_offers_view_queue_and_its_readout_is_the_percent_only() {
    let f = frame(&on("library"), SIZES[0]);
    let names: Vec<String> = f
        .tree
        .iter()
        .filter_map(|id| f.tree.get(id)?.a11y.name.clone())
        .map(|n| n.to_string())
        .collect();
    assert!(
        names.iter().any(|n| n.starts_with("View queue for ")),
        "{names:?}"
    );
    // The key's name holds its visible text.
    assert!(
        names
            .iter()
            .all(|n| !n.starts_with("View queue") || n.to_lowercase().contains("view queue"))
    );
    assert!(!has(&f, "% done"));
}

#[test]
fn each_status_is_said_once() {
    let f = frame(&on("library"), SIZES[0]);
    // The side block of the download: its name, the bar and the key; the header says the
    // percent, the rate and the time left.
    let block = f
        .tree
        .by_name("downloading")
        .expect("the downloading block");
    let said: Vec<String> = texts(&f)
        .into_iter()
        .filter(|(id, ..)| {
            std::iter::successors(Some(*id), |&i| f.tree.parent(i)).any(|i| i == block)
        })
        .map(|(_, t, _)| t)
        .collect();
    assert!(said.len() >= 2, "{said:?}");
    assert!(
        said.iter()
            .all(|t| !t.contains('%') && !t.contains("/s") && !t.contains("left")),
        "{said:?}"
    );
    // The summary line: counts only; the Disk and Updates cards say the rest.
    let stats = f.tree.by_name("stats").expect("the summary line");
    let Some(Kind::Text { text, .. }) = f.tree.get(stats).map(|n| &n.kind) else {
        panic!("not text")
    };
    assert!(text.contains("installed"), "{text}");
    assert!(
        !text.contains("on disk") && !text.contains("updates"),
        "{text}"
    );
    assert!(has(&f, "updates waiting") && has(&f, "disk"));
    // The queue page and the footer drop the counts the nav badge and the list say.
    let q = frame(&on("queue"), SIZES[0]);
    assert!(has(&q, "Rate limit"), "the page is there");
    assert!(
        !texts(&q)
            .iter()
            .any(|(_, t, _)| t.ends_with(" active") || t.ends_with(" queued")),
        "a count chip"
    );
    let keys = f.tree.by_name("keys").expect("the key bar");
    assert!(
        texts(&f)
            .iter()
            .filter(
                |(id, ..)| std::iter::successors(Some(*id), |&i| f.tree.parent(i))
                    .any(|i| i == keys)
            )
            .any(|(_, t, _)| t.starts_with("rate limit")),
        "the footer says the rate limit"
    );
    assert!(!has(&f, " queued"));
}

/// The names, actions and arguments of the buttons whose name starts with `start`.
fn buttons(bound: &Bound, start: &str) -> Vec<(String, &'static str, Vec<String>)> {
    bound
        .tree
        .iter()
        .filter_map(|id| bound.tree.get(id))
        .filter(|n| n.a11y.role == Role::Button)
        .filter_map(|n| {
            let name = n.a11y.name.clone()?.to_string();
            let call = bound.actions.get(n.action?)?;
            let args = call
                .args
                .iter()
                .map(|a| match &a.value {
                    ArgValue::Value(v) => v.display(),
                    other => panic!("{other:?}"),
                })
                .collect();
            name.starts_with(start)
                .then_some((name, call.spec.name, args))
        })
        .collect()
}

/// Whether the page has the inline plan card for `updates.apply_all`.
fn plans_apply_all(b: &Bound) -> bool {
    b.plans.iter().any(|p| {
        p.action
            .and_then(|a| b.actions.get(a))
            .is_some_and(|c| c.spec.name == "updates.apply_all")
    })
}

fn updates(n: usize) -> FixtureScope {
    let mut scope = on("updates");
    let Some(Value::List(hints)) = scope.var("updates").cloned() else {
        panic!("no updates")
    };
    let one = hints.first().cloned().expect("an update in the fixture");
    scope.set_var("updates", Value::List(vec![one; n]));
    scope
}

/// With one update the page has no "Update all"; the row's own "Update" is the app's
/// `game.update`, which opens the plan and asks (S5, S7; `safety.rs` covers that flow).
#[test]
fn one_update_has_only_the_rows_own_update_and_two_have_update_all_too() {
    let one = bind(&updates(1), "updates");
    assert!(buttons(&one, "Update all").is_empty());
    let row = buttons(&one, "Update ");
    assert_eq!(row.len(), 1, "{row:?}");
    assert_eq!(row[0].1, "game.update");
    assert_eq!(row[0].2, [GAME_ID]);
    // The inline plan card stays on the page: it appears only once the app has a plan.
    assert!(plans_apply_all(&one));

    let two = bind(&updates(2), "updates");
    let all = buttons(&two, "Update all");
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].1, "updates.apply_all");
    assert!(plans_apply_all(&two));
    // "All builds" names where it goes and its name holds its visible text.
    let builds = buttons(&two, "All builds");
    assert_eq!(builds.len(), 2, "{builds:?}");
    assert!(builds.iter().all(|b| b.1 == "nav.go"));
    // The last column has a header.
    let f = frame(&updates(1), SIZES[0]);
    assert!(has(&f, "Actions"));
}

/// A copy of the record `value` with `field` set.
fn with(value: &Value, field: &str, to: Value) -> Value {
    let Value::Map(m) = value else {
        panic!("not a record")
    };
    let mut m = m.clone();
    m.insert(field.to_owned(), to);
    Value::Map(m)
}

fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    match value {
        Value::Map(m) => &m[name],
        other => panic!("not a record: {other:?}"),
    }
}

fn items(scope: &FixtureScope, name: &str) -> Vec<Value> {
    match scope.var(name) {
        Some(Value::List(l)) => l.clone(),
        other => panic!("{name} is {other:?}"),
    }
}

/// The `apps` route with one installed game, in `status`, and the queue's jobs for it:
/// each a kind and a state.
fn app(status: &str, jobs: &[(&str, &str)]) -> FixtureScope {
    let mut scope = on("apps");
    let entry = items(&scope, "apps")[0].clone();
    let game = with(field(&entry, "game"), "status", Value::str(status));
    let job = items(&scope, "queue")[0].clone();
    let jobs = jobs
        .iter()
        .map(|&(kind, state)| {
            let job = with(&job, "game", game.clone());
            let job = with(&job, "kind", Value::str(kind));
            with(&job, "state", Value::str(state))
        })
        .collect();
    scope.set_var("apps", Value::List(vec![with(&entry, "game", game)]));
    scope.set_var("queue", Value::List(jobs));
    scope
}

/// The entries of the More menu, found by what it holds, not by its place.
fn more_menu(b: &Bound) -> Vec<String> {
    b.popups
        .iter()
        .find_map(|p| match &p.content {
            PopupContent::Menu(entries)
                if entries.iter().any(|e| e.name.starts_with("Open folder")) =>
            {
                Some(entries.iter().map(|e| e.name.clone()).collect())
            }
            _ => None,
        })
        .expect("the More menu")
}

#[test]
fn an_installed_apps_row_has_a_menu_and_its_removes_beside() {
    let idle = app("ready", &[]);
    // Really idle: no job of any kind for the game.
    assert!(items(&idle, "queue").is_empty());
    let b = bind(&idle, "apps");
    let names: Vec<String> = b
        .tree
        .iter()
        .filter_map(|id| b.tree.get(id))
        .filter(|n| matches!(n.a11y.role, Role::Button | Role::MenuButton))
        .filter_map(|n| n.a11y.name.clone())
        .map(|n| n.to_string())
        .filter(|n| !n.contains("orphaned"))
        .collect();
    assert!(
        names.iter().any(|n| n.starts_with("More actions for ")),
        "{names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("Verify") || n.starts_with("Run setup")),
        "{names:?}"
    );
    let entries = more_menu(&b);
    for word in [
        "Open folder",
        "Verify",
        "Run setup",
        "Move",
        "Move to default",
    ] {
        assert!(
            entries.iter().any(|e| e.starts_with(word)),
            "{word}: {entries:?}"
        );
    }
    // Both removes are the app's `game.remove`, one dropping the settings and one keeping them.
    let removes = buttons(&b, "Remove game");
    assert_eq!(removes.len(), 2, "{removes:?}");
    assert!(removes.iter().all(|r| r.1 == "game.remove"), "{removes:?}");
    assert_eq!(removes[0].2, [GAME_ID, "false"]);
    assert_eq!(removes[1].2, [GAME_ID, "true"]);
    assert!(has(&frame(&idle, SIZES[0]), "Launcher:"));
}

#[test]
fn a_job_under_way_leaves_only_the_folder_in_the_menu() {
    for (status, jobs) in [
        ("downloading", vec![("download", "running")]),
        // The game's own status says it too, with nothing in the queue.
        ("downloading", vec![]),
        ("ready", vec![("verify", "queued")]),
        ("ready", vec![("move", "paused")]),
    ] {
        let b = bind(&app(status, &jobs), "apps");
        let entries = more_menu(&b);
        assert_eq!(entries.len(), 1, "{status} {jobs:?}: {entries:?}");
        assert!(entries[0].starts_with("Open folder"), "{entries:?}");
        // The removes stay: they have their own confirm flow.
        assert_eq!(buttons(&b, "Remove game").len(), 2);
    }
}

#[test]
fn a_small_windows_summary_adds_the_size_the_missing_cards_would_say() {
    let wide = frame(&on("library"), SIZES[0]);
    assert!(has(&wide, "disk"), "the card is there");
    let wide_line = texts(&wide)
        .into_iter()
        .find(|(_, t, _)| t.starts_with("12 games"))
        .expect("the line");
    assert!(!wide_line.1.contains("on disk"), "{}", wide_line.1);
    let small = frame(&on("library"), SIZES[1]);
    assert!(
        !has(&small, "updates waiting"),
        "no cards in a small window"
    );
    let line = small
        .tree
        .by_name("stats-compact")
        .expect("the compact summary");
    let Some(Kind::Text { text, .. }) = small.tree.get(line).map(|n| &n.kind) else {
        panic!("not text")
    };
    assert!(text.to_lowercase().contains("on disk"), "{text}");
}
